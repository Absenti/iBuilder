//! # ibuilder-sftp
//!
//! A NAS reached over SFTP, for « Réglages › Sources › NAS (SFTP) ». What the reference app does with SSH.NET (`GameAppNas.cs`: one server, host key pinned,
//! games listed one level down, a `.part` file renamed when whole), in Rust, with `russh` and `russh-sftp` (Apache-2.0, pure Rust, the `ring` backend: no
//! system SSH library, so the crate builds for `aarch64-apple-ios` and its simulator).
//!
//! What it contacts: the one `host:port` it is given, and nothing else. No discovery, no name lookup but the system's for that host.
//!
//! The host key is **pinned before anything secret is sent**:
//!
//! * [`host_key`] connects, reads the server's key during the key exchange and disconnects *without authenticating*: the app shows the fingerprint and the
//!   user decides to trust it.
//! * Every other call takes the pinned fingerprint (`SHA256:<base64>`, as `ssh-keygen -lf` prints it) and refuses a server that shows another key *before*
//!   the password or the key is used ([`Error::HostKeyChanged`] carries both fingerprints).
//!
//! The password, the private key and its passphrase are wiped from memory when dropped, are never part of a `Debug` text, and appear in no error.
//!
//! Every function blocks (a current-thread runtime lives for the call): run them on a worker thread. A cancel flag is polled between chunks of a download.

#![forbid(unsafe_code)]

mod transfer;
pub use transfer::{Connection, RemoteReader, never_leaves, upload};

use std::fmt;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use russh::client::{self, Handle};
use russh::keys::{HashAlg, PrivateKeyWithHashAlg, PublicKeyOrCertificate, decode_secret_key};
use russh_sftp::client::SftpSession;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use zeroize::Zeroizing;

/// Folders a NAS keeps for itself, never listed (the same list as the Files folder source).
pub const SKIP_NAMES: [&str; 9] = [
    "@eaDir",
    "#recycle",
    "#snapshot",
    "@Recycle",
    "@Recently-Snapshot",
    "@__thumb",
    ".@__thumb",
    "Exports",
    "SaveBackups",
];
/// At most this many subfolders are read (by name, both levels together), as for a Files folder.
pub const MAX_SUBFOLDERS: usize = 400;
/// How many levels of subfolders are read under the chosen folder, as for a Files folder.
pub const MAX_DEPTH: usize = 2;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const STEP_TIMEOUT: Duration = Duration::from_secs(30);

/// What goes wrong, in words that carry no secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Timeout(&'static str),
    /// The server shows another key than the pinned one: nothing was sent to it.
    HostKeyChanged {
        seen: String,
        pinned: String,
    },
    /// The server's host key is a certificate (not supported) or of a kind this client does not know.
    HostKeyUnsupported,
    /// A wrong password or key, or a server that accepts neither.
    AuthFailed,
    /// The private key could not be read (wrong passphrase, unsupported format).
    BadKey(String),
    Ssh(String),
    Sftp(String),
    Io(String),
    Cancelled,
    /// The server refuses to write there (a read-only share, a folder the user may not change).
    Permission(String),
    /// Not enough room on the server: what the file still needs, and what the server says it has (when it says).
    NoSpace {
        need: u64,
        free: Option<u64>,
    },
    /// A cover read ([`Connection::reader`]) was asked for more bytes than its budget.
    Budget(u64),
    /// A bad argument (empty host, a path that is not valid UTF-8...).
    Bad(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Timeout(what) => write!(f, "délai dépassé ({what})"),
            Error::HostKeyChanged { seen, pinned } => write!(
                f,
                "le serveur montre une autre clé que celle enregistrée ({seen}, enregistrée : {pinned}) : rien n'a été envoyé. Si la NAS a été réinstallée, oublie sa clé dans les réglages de la source et reconnecte-toi."
            ),
            Error::HostKeyUnsupported => f.write_str(
                "la clé du serveur est d'un type non pris en charge (certificat d'hôte)",
            ),
            Error::AuthFailed => f.write_str("identifiants refusés par le serveur"),
            Error::BadKey(m) => write!(f, "clé privée illisible : {m}"),
            Error::Ssh(m) => write!(f, "SSH : {m}"),
            Error::Sftp(m) => write!(f, "SFTP : {m}"),
            Error::Io(m) => write!(f, "fichier : {m}"),
            Error::Cancelled => f.write_str("annulé"),
            Error::Permission(p) => write!(
                f,
                "écriture refusée par le serveur ({p}) : le dossier est-il en lecture seule, ou ton compte n'a-t-il pas le droit d'y écrire ?"
            ),
            Error::NoSpace {
                need,
                free: Some(free),
            } => write!(
                f,
                "pas assez de place sur la NAS : il faut encore {need} octets, {free} libres"
            ),
            Error::NoSpace { need, free: None } => write!(
                f,
                "la NAS a refusé l'écriture (disque plein ou quota atteint ?) : il fallait encore {need} octets"
            ),
            Error::Budget(b) => write!(f, "plus de {b} octets à lire : abandonné"),
            Error::Bad(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

/// How the user proves who they are. Wiped when dropped; `Debug` prints no secret.
pub enum Auth {
    Password(Zeroizing<String>),
    /// An OpenSSH / PEM / PuTTY private key as text, and its passphrase when it has one.
    Key {
        pem: Zeroizing<String>,
        passphrase: Option<Zeroizing<String>>,
    },
}

impl Auth {
    pub fn password(p: &str) -> Auth {
        Auth::Password(Zeroizing::new(p.to_string()))
    }
    pub fn key(pem: &str, passphrase: Option<&str>) -> Auth {
        Auth::Key {
            pem: Zeroizing::new(pem.to_string()),
            passphrase: passphrase
                .filter(|p| !p.is_empty())
                .map(|p| Zeroizing::new(p.to_string())),
        }
    }
}

impl fmt::Debug for Auth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Auth::Password(_) => f.write_str("Auth::Password(..)"),
            Auth::Key { .. } => f.write_str("Auth::Key(..)"),
        }
    }
}

/// Where and as whom. `pinned` is the fingerprint the user trusted (`SHA256:...`).
pub struct Login<'a> {
    pub host: &'a str,
    pub port: u16,
    pub user: &'a str,
    pub auth: &'a Auth,
    pub pinned: &'a str,
}

impl fmt::Debug for Login<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Login({}@{}:{})", self.user, self.host, self.port)
    }
}

/// The server's key: `SHA256:<base64 without padding>` and the algorithm (`ssh-ed25519`...).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostKey {
    pub fingerprint: String,
    pub algorithm: String,
}

/// A file found on the server. `rel` is the path under the listed folder (`name` or `sub/name`), `path` the full remote path to download it from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub rel: String,
    pub path: String,
    pub size: u64,
}

// ---- the connection --------------------------------------------------------------------------------------------------------------------------------

struct Pin {
    pinned: Option<String>,
    seen: Arc<Mutex<Option<HostKey>>>,
    /// `host_key`: take whatever key is shown (it is only read, nothing is sent)
    read_only: bool,
}

impl client::Handler for Pin {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        key: &PublicKeyOrCertificate,
    ) -> std::result::Result<bool, Self::Error> {
        let PublicKeyOrCertificate::PublicKey { key, .. } = key else {
            return Ok(false);
        };
        let hk = HostKey {
            fingerprint: key.fingerprint(HashAlg::Sha256).to_string(),
            algorithm: key.algorithm().to_string(),
        };
        let ok = self.read_only || self.pinned.as_deref() == Some(hk.fingerprint.as_str());
        if let Ok(mut s) = self.seen.lock() {
            *s = Some(hk);
        }
        Ok(ok)
    }
}

fn runtime() -> Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| Error::Io(e.to_string()))
}

fn ssh_err(e: russh::Error) -> Error {
    Error::Ssh(e.to_string())
}

fn config() -> Arc<client::Config> {
    Arc::new(client::Config {
        inactivity_timeout: Some(Duration::from_secs(120)),
        keepalive_interval: Some(Duration::from_secs(20)),
        keepalive_max: 3,
        ..Default::default()
    })
}

fn check_target(host: &str, port: u16) -> Result<()> {
    if host.trim().is_empty() || port == 0 {
        return Err(Error::Bad("hôte ou port manquant".into()));
    }
    Ok(())
}

async fn open(
    host: &str,
    port: u16,
    pinned: Option<&str>,
    read_only: bool,
) -> Result<(Handle<Pin>, Option<HostKey>)> {
    check_target(host, port)?;
    let seen = Arc::new(Mutex::new(None));
    let handler = Pin {
        pinned: pinned.map(str::to_string),
        seen: seen.clone(),
        read_only,
    };
    let attempt = tokio::time::timeout(
        CONNECT_TIMEOUT,
        client::connect(config(), (host.trim(), port), handler),
    )
    .await;
    let shown = seen.lock().ok().and_then(|s| s.clone());
    match attempt {
        Err(_) => Err(Error::Timeout("connexion")),
        Ok(Ok(h)) => Ok((h, shown)),
        Ok(Err(e)) => match (&shown, pinned) {
            (Some(s), Some(p)) if !read_only && s.fingerprint != p => Err(Error::HostKeyChanged {
                seen: s.fingerprint.clone(),
                pinned: p.to_string(),
            }),
            (None, _) if matches!(e, russh::Error::UnknownKey) => Err(Error::HostKeyUnsupported),
            _ => Err(ssh_err(e)),
        },
    }
}

async fn authenticate(h: &mut Handle<Pin>, user: &str, auth: &Auth) -> Result<()> {
    let result = match auth {
        Auth::Password(p) => h
            .authenticate_password(user, p.as_str())
            .await
            .map_err(ssh_err)?,
        Auth::Key { pem, passphrase } => {
            let key = decode_secret_key(pem.as_str(), passphrase.as_ref().map(|p| p.as_str()))
                .map_err(|e| Error::BadKey(e.to_string()))?;
            let hash = h
                .best_supported_rsa_hash()
                .await
                .map_err(ssh_err)?
                .flatten();
            h.authenticate_publickey(user, PrivateKeyWithHashAlg::new(Arc::new(key), hash))
                .await
                .map_err(ssh_err)?
        }
    };
    if result.success() {
        Ok(())
    } else {
        Err(Error::AuthFailed)
    }
}

/// The key exchange only, then disconnect: the server's key, for the user to trust. No credential is involved.
pub fn host_key(host: &str, port: u16) -> Result<HostKey> {
    runtime()?.block_on(async {
        let (h, shown) = open(host, port, None, true).await?;
        let _ = h
            .disconnect(russh::Disconnect::ByApplication, "", "en")
            .await;
        shown.ok_or(Error::HostKeyUnsupported)
    })
}

async fn session(login: &Login<'_>) -> Result<(Handle<Pin>, SftpSession)> {
    session_with(login, russh_sftp::client::Config::default()).await
}

async fn session_with(
    login: &Login<'_>,
    cfg: russh_sftp::client::Config,
) -> Result<(Handle<Pin>, SftpSession)> {
    if login.pinned.is_empty() {
        return Err(Error::Bad(
            "la clé du serveur n'est pas enregistrée : vérifie le serveur d'abord".into(),
        ));
    }
    let (mut h, _) = open(login.host, login.port, Some(login.pinned), false).await?;
    tokio::time::timeout(STEP_TIMEOUT, authenticate(&mut h, login.user, login.auth))
        .await
        .map_err(|_| Error::Timeout("authentification"))??;
    let channel = tokio::time::timeout(STEP_TIMEOUT, h.channel_open_session())
        .await
        .map_err(|_| Error::Timeout("canal SSH"))?
        .map_err(ssh_err)?;
    tokio::time::timeout(STEP_TIMEOUT, channel.request_subsystem(true, "sftp"))
        .await
        .map_err(|_| Error::Timeout("sous-système SFTP"))?
        .map_err(ssh_err)?;
    let sftp = tokio::time::timeout(
        STEP_TIMEOUT,
        SftpSession::new_with_config(channel.into_stream(), cfg),
    )
    .await
    .map_err(|_| Error::Timeout("session SFTP"))?
    .map_err(|e| Error::Sftp(e.to_string()))?;
    Ok((h, sftp))
}

fn sftp_err(e: russh_sftp::client::error::Error) -> Error {
    Error::Sftp(e.to_string())
}

/// A write or a rename that failed, named by what the server said: a permission refusal, else a plain SFTP error.
fn write_err(what: &str, text: &str) -> Error {
    if text.to_ascii_lowercase().contains("permission denied") {
        Error::Permission(what.to_string())
    } else {
        Error::Sftp(format!("{what} : {text}"))
    }
}

// ---- listing ---------------------------------------------------------------------------------------------------------------------------------------

fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() || dir.ends_with('/') {
        format!("{dir}{name}")
    } else {
        format!("{dir}/{name}")
    }
}

/// The regular files of `folder` (the login folder when empty) and of its subfolders down to [`MAX_DEPTH`] levels (at most [`MAX_SUBFOLDERS`] subfolders
/// in all, by name, the first level first; NAS system folders left out, folder links not entered). Entries only: nothing is opened. Returns the entries,
/// the folder as the server names it, and a note when subfolders were cut.
pub fn list(login: &Login<'_>, folder: &str) -> Result<(Vec<Entry>, String, Option<String>)> {
    runtime()?.block_on(async {
        let (h, sftp) = session(login).await?;
        let root = tokio::time::timeout(STEP_TIMEOUT, sftp.canonicalize(if folder.trim().is_empty() { "." } else { folder.trim() }))
            .await
            .map_err(|_| Error::Timeout("dossier"))?
            .map_err(sftp_err)?;
        let mut out = Vec::new();
        let top = tokio::time::timeout(STEP_TIMEOUT, sftp.read_dir(root.as_str())).await.map_err(|_| Error::Timeout("liste"))?.map_err(sftp_err)?;
        let mut level: Vec<String> = Vec::new();
        for e in top {
            let name = e.file_name();
            if name.starts_with('.') {
                continue;
            }
            let path = join(&root, &name);
            let md = e.metadata();
            let ft = e.file_type();
            if ft.is_dir() {
                if !SKIP_NAMES.contains(&name.as_str()) {
                    level.push(name);
                }
            } else if ft.is_file() {
                out.push(Entry { rel: name, path, size: md.len() });
            } else if ft.is_symlink() {
                // a link is followed for what it is: a file is listed, a folder is not entered
                if let Ok(t) = sftp.metadata(path.as_str()).await
                    && t.file_type().is_file()
                {
                    out.push(Entry { rel: name, path, size: t.len() });
                }
            }
        }
        // one level at a time, each sorted by name, until MAX_DEPTH or the folder budget runs out
        let mut budget = MAX_SUBFOLDERS;
        let mut cut = false;
        for depth in 1..=MAX_DEPTH {
            level.sort();
            if level.len() > budget {
                cut = true;
                level.truncate(budget);
            }
            budget -= level.len();
            let mut next: Vec<String> = Vec::new();
            for sub in std::mem::take(&mut level) {
                let dir = join(&root, &sub);
                let Ok(Ok(rd)) = tokio::time::timeout(STEP_TIMEOUT, sftp.read_dir(dir.as_str())).await else { continue };
                for e in rd {
                    let name = e.file_name();
                    if name.starts_with('.') {
                        continue;
                    }
                    let ft = e.file_type();
                    if ft.is_file() {
                        out.push(Entry { rel: format!("{sub}/{name}"), path: join(&dir, &name), size: e.metadata().len() });
                    } else if ft.is_dir() && depth < MAX_DEPTH && !SKIP_NAMES.contains(&name.as_str()) {
                        next.push(format!("{sub}/{name}"));
                    }
                }
            }
            level = next;
        }
        let note = cut.then(|| format!("Seuls les {MAX_SUBFOLDERS} premiers sous-dossiers (par nom) ont été lus : choisis un dossier plus étroit."));
        out.sort_by(|a, b| a.rel.cmp(&b.rel));
        let _ = sftp.close().await;
        let _ = h.disconnect(russh::Disconnect::ByApplication, "", "en").await;
        Ok((out, root, note))
    })
}

/// Connects, logs in and counts what the folder lists: « Tester la connexion ».
pub fn test(login: &Login<'_>, folder: &str) -> Result<(usize, String)> {
    let (entries, root, _) = list(login, folder)?;
    Ok((entries.len(), root))
}

/// Lists only non-hidden, non-system subdirectories of `folder` (used by the visual SFTP folder browser).
pub fn list_dirs(login: &Login<'_>, folder: &str) -> Result<(Vec<String>, String)> {
    runtime()?.block_on(async {
        let (h, sftp) = session(login).await?;
        let root = tokio::time::timeout(
            STEP_TIMEOUT,
            sftp.canonicalize(if folder.trim().is_empty() {
                "."
            } else {
                folder.trim()
            }),
        )
        .await
        .map_err(|_| Error::Timeout("dossier"))?
        .map_err(sftp_err)?;
        let top = tokio::time::timeout(STEP_TIMEOUT, sftp.read_dir(root.as_str()))
            .await
            .map_err(|_| Error::Timeout("liste"))?
            .map_err(sftp_err)?;
        let mut dirs = Vec::new();
        for e in top {
            let name = e.file_name();
            if name.starts_with('.') || SKIP_NAMES.contains(&name.as_str()) {
                continue;
            }
            let ft = e.file_type();
            if ft.is_dir() {
                dirs.push(name);
            } else if ft.is_symlink() {
                let path = join(&root, &name);
                if let Ok(t) = sftp.metadata(path.as_str()).await
                    && t.file_type().is_dir()
                {
                    dirs.push(name);
                }
            }
        }
        dirs.sort();
        let _ = sftp.close().await;
        let _ = h
            .disconnect(russh::Disconnect::ByApplication, "", "en")
            .await;
        Ok((dirs, root))
    })
}

// ---- download --------------------------------------------------------------------------------------------------------------------------------------

/// SFTP read requests kept in flight during a download. `russh-sftp`'s `File` already pipelines its reads (it sends this many `SSH_FXP_READ` before the first
/// reply is back, consumes the replies in order, and re-requests the gap after a reply shorter than asked), so what follows is written in order and the part
/// on disk is always a prefix of the remote file. 16 x 256 KiB = 4 MiB in flight covers a bandwidth-delay product of 400 Mbit/s at 80 ms.
const READ_WINDOW: usize = 16;
/// Largest SFTP packet asked for (256 KiB is what OpenSSH's `sftp-server` accepts; more would only be cut short).
const READ_PACKET: u32 = 256 * 1024;
/// How much of the end of a part is compared with the server's bytes before a resume trusts it.
const RESUME_CHECK: u64 = 64 * 1024;

fn io_err(e: impl fmt::Display) -> Error {
    Error::Io(e.to_string())
}

/// `true` when the last up-to-[`RESUME_CHECK`] bytes before `have` are the same on disk and on the server (a file replaced since the part was started
/// nearly always differs there). A remote file that turns out shorter than `have` does not match. Leaves both positions undefined.
async fn tail_matches(
    local: &mut std::fs::File,
    remote: &mut russh_sftp::client::fs::File,
    have: u64,
) -> Result<bool> {
    let k = have.min(RESUME_CHECK);
    let start = have - k;
    let mut mine = vec![0u8; k as usize];
    local.seek(SeekFrom::Start(start)).map_err(io_err)?;
    local.read_exact(&mut mine).map_err(io_err)?;
    remote.seek(SeekFrom::Start(start)).await.map_err(io_err)?;
    let mut theirs = vec![0u8; k as usize];
    match tokio::time::timeout(STEP_TIMEOUT, remote.read_exact(&mut theirs))
        .await
        .map_err(|_| Error::Timeout("lecture"))?
    {
        Ok(_) => Ok(mine == theirs),
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => Ok(false),
        Err(e) => Err(io_err(e)),
    }
}

/// Downloads `remote` into `part` (a `.part` file the caller renames when this returns): a `part` left by a cut connection is continued where it stops when
/// it is not larger than the remote file **and** its last 64 KiB equal the server's bytes at the same place (else it starts again from 0). `progress(done,
/// total)` is called about four times a second; `cancel` is looked at between chunks and leaves the part (always a valid prefix) for a later resume. Returns
/// the size of the finished file.
pub fn download(
    login: &Login<'_>,
    remote: &str,
    part: &Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<u64> {
    runtime()?.block_on(async {
        let cfg = russh_sftp::client::Config {
            max_packet_len: READ_PACKET,
            max_concurrent_reads: READ_WINDOW,
            request_timeout_secs: 120,
            ..Default::default()
        };
        let (h, sftp) = session_with(login, cfg).await?;
        let total = sftp.metadata(remote).await.map_err(sftp_err)?.len();
        let have = std::fs::metadata(part).map(|m| m.len()).unwrap_or(0);
        let mut out = std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(part)
            .map_err(io_err)?;
        let mut file = sftp.open(remote).await.map_err(sftp_err)?;
        let mut done =
            if have > 0 && have <= total && tail_matches(&mut out, &mut file, have).await? {
                have
            } else {
                0
            };
        if done == 0 {
            out.set_len(0).map_err(io_err)?;
        }
        out.seek(SeekFrom::Start(done)).map_err(io_err)?;
        file.seek(SeekFrom::Start(done)).await.map_err(io_err)?;
        let mut buf = vec![0u8; 1 << 20];
        let mut last = Instant::now();
        progress(done, total);
        while done < total {
            if cancel.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
            let n = tokio::time::timeout(STEP_TIMEOUT, file.read(&mut buf))
                .await
                .map_err(|_| Error::Timeout("lecture"))?
                .map_err(|e| Error::Io(e.to_string()))?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n])
                .map_err(|e| Error::Io(format!("écriture impossible : {e}")))?;
            done += n as u64;
            if last.elapsed() >= Duration::from_millis(250) {
                last = Instant::now();
                progress(done, total);
            }
        }
        out.flush().map_err(|e| Error::Io(e.to_string()))?;
        progress(done, total);
        drop(file);
        let _ = sftp.close().await;
        let _ = h
            .disconnect(russh::Disconnect::ByApplication, "", "en")
            .await;
        if done != total {
            return Err(Error::Io(format!(
                "transfert incomplet ({done} sur {total} octets) : la reprise est possible"
            )));
        }
        Ok(done)
    })
}
