//! # ibuilder-sftp
//!
//! A NAS reached over SFTP, for « Réglages › Sources › NAS (SFTP) », with `russh` and `russh-sftp` (pure Rust, the `ring` backend: the crate builds for iOS).
//! It contacts the one `host:port` it is given, and nothing else.
//!
//! The host key is **pinned before anything secret is sent**:
//!
//! * [`host_key`] reads the server's key during the key exchange and disconnects *without authenticating*: the user decides to trust its fingerprint.
//! * Every other call takes the pinned fingerprint (`SHA256:<base64>`, as `ssh-keygen -lf` prints it) and refuses a server that shows another key *before* the
//!   password or the key is used ([`Error::HostKeyChanged`]).
//!
//! The password, the private key and its passphrase are wiped from memory when dropped, are never part of a `Debug` text, and appear in no error.
//!
//! Every function blocks (a current-thread runtime lives for the call): run them on a worker thread. A cancel flag stops a download or a listing at any step,
//! the connection included.

#![forbid(unsafe_code)]

mod transfer;
pub use transfer::{Connection, RemoteReader, never_leaves, part_name, upload};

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
    /// The remote file does not exist (`SSH_FX_NO_SUCH_FILE`): retrying will not help.
    NotFound(String),
    /// The local disk is full or over quota while writing a downloaded file.
    LocalNoSpace(String),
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
            Error::NotFound(m) => write!(f, "fichier introuvable sur la NAS : {m}"),
            Error::LocalNoSpace(m) => write!(f, "disque local plein : {m}"),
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

/// Runs `fut` on a runtime of its own. What it leaves behind is not waited for: dropping a runtime waits for a name lookup under way, which no cancel ends.
pub(crate) fn run<T>(fut: impl std::future::Future<Output = Result<T>>) -> Result<T> {
    let rt = runtime()?;
    let out = rt.block_on(fut);
    rt.shutdown_background();
    out
}

fn ssh_err(e: russh::Error) -> Error {
    Error::Ssh(e.to_string())
}

fn config() -> Arc<client::Config> {
    Arc::new(client::Config {
        window_size: 16 * 1024 * 1024,
        nodelay: true,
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
    cancel: &AtomicBool,
) -> Result<(Handle<Pin>, Option<HostKey>)> {
    check_target(host, port)?;
    let seen = Arc::new(Mutex::new(None));
    let handler = Pin {
        pinned: pinned.map(str::to_string),
        seen: seen.clone(),
        read_only,
    };
    let attempt = run_cancellable(
        CONNECT_TIMEOUT,
        cancel,
        client::connect(config(), (host.trim(), port), handler),
    )
    .await;
    let shown = seen.lock().ok().and_then(|s| s.clone());
    match attempt {
        Err(CancelOrTimeout::Cancelled) => Err(Error::Cancelled),
        Err(CancelOrTimeout::TimedOut) => Err(Error::Timeout("connexion")),
        Ok(Ok(h)) => Ok((h, shown)),
        Ok(Err(e)) => match (&shown, pinned) {
            (Some(s), Some(p)) if !read_only && s.fingerprint != p => Err(Error::HostKeyChanged {
                seen: s.fingerprint.clone(),
                pinned: p.to_string(),
            }),
            (None, _) if matches!(e, russh::Error::UnknownKey) => Err(Error::HostKeyUnsupported),
            _ if matches!(&e, russh::Error::IO(io) if io.kind() == std::io::ErrorKind::ConnectionRefused) => {
                Err(Error::Ssh(format!(
                    "connexion refusée sur le port {port} : vérifie ce port, et que le SFTP (SSH) de la NAS est activé"
                )))
            }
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

pub(crate) enum CancelOrTimeout {
    Cancelled,
    TimedOut,
}

/// Runs `fut` with deadline `dur` while polling `cancel` every 250 ms (so a stalled NAS does not
/// block cancellation for 30–120 s). Does not require tokio's `macros` feature.
pub(crate) async fn run_cancellable<T, F: std::future::Future<Output = T>>(
    dur: Duration,
    cancel: &AtomicBool,
    fut: F,
) -> std::result::Result<T, CancelOrTimeout> {
    let deadline = tokio::time::Instant::now() + dur;
    let mut fut = std::pin::pin!(fut);
    let mut tick = std::pin::pin!(tokio::time::sleep(Duration::from_millis(250)));
    std::future::poll_fn(|cx| {
        if cancel.load(Ordering::Relaxed) {
            return std::task::Poll::Ready(Err(CancelOrTimeout::Cancelled));
        }
        if let std::task::Poll::Ready(val) = fut.as_mut().poll(cx) {
            return std::task::Poll::Ready(Ok(val));
        }
        if tokio::time::Instant::now() >= deadline {
            return std::task::Poll::Ready(Err(CancelOrTimeout::TimedOut));
        }
        // re-arm until the timer is really pending: a re-armed tick already due (the deadline reached in between) would register no wake-up, and a
        // stalled `fut` would then never be polled again (no cancel, no timeout)
        while tick.as_mut().poll(cx).is_ready() {
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return std::task::Poll::Ready(Err(CancelOrTimeout::TimedOut));
            }
            if cancel.load(Ordering::Relaxed) {
                return std::task::Poll::Ready(Err(CancelOrTimeout::Cancelled));
            }
            tick.as_mut()
                .reset((now + Duration::from_millis(250)).min(deadline));
        }
        std::task::Poll::Pending
    })
    .await
}

/// For the calls nothing stops.
pub(crate) static NEVER: AtomicBool = AtomicBool::new(false);

/// One request of a session: at most [`STEP_TIMEOUT`], and `cancel` is heard while the server has not answered.
async fn step<T, F: std::future::Future<Output = T>>(
    what: &'static str,
    cancel: &AtomicBool,
    fut: F,
) -> Result<T> {
    run_cancellable(STEP_TIMEOUT, cancel, fut)
        .await
        .map_err(|e| match e {
            CancelOrTimeout::Cancelled => Error::Cancelled,
            CancelOrTimeout::TimedOut => Error::Timeout(what),
        })
}

pub(crate) async fn close_handle(h: &Handle<Pin>) {
    let _ = tokio::time::timeout(
        Duration::from_secs(2),
        h.disconnect(russh::Disconnect::ByApplication, "", "en"),
    )
    .await;
}

pub(crate) async fn close_session(h: &Handle<Pin>, sftp: &SftpSession) {
    let _ = tokio::time::timeout(Duration::from_secs(2), sftp.close()).await;
    close_handle(h).await;
}

/// The key exchange only, then disconnect: the server's key, for the user to trust. No credential is involved.
pub fn host_key(host: &str, port: u16) -> Result<HostKey> {
    run(async {
        let (h, shown) = open(host, port, None, true, &NEVER).await?;
        close_handle(&h).await;
        shown.ok_or(Error::HostKeyUnsupported)
    })
}

async fn session(login: &Login<'_>, cancel: &AtomicBool) -> Result<(Handle<Pin>, SftpSession)> {
    session_with(
        login,
        patient(russh_sftp::client::Config::default()),
        cancel,
    )
    .await
}

/// A NAS whose disks sleep answers its first request once they turn, 10 to 20 s later: past the 10 s the library waits by default a listing or a save's upload failed.
fn patient(mut cfg: russh_sftp::client::Config) -> russh_sftp::client::Config {
    cfg.request_timeout_secs = 120;
    cfg
}

async fn session_with(
    login: &Login<'_>,
    cfg: russh_sftp::client::Config,
    cancel: &AtomicBool,
) -> Result<(Handle<Pin>, SftpSession)> {
    if login.pinned.is_empty() {
        return Err(Error::Bad(
            "la clé du serveur n'est pas enregistrée : vérifie le serveur d'abord".into(),
        ));
    }
    let (mut h, _) = open(login.host, login.port, Some(login.pinned), false, cancel).await?;
    step(
        "authentification",
        cancel,
        authenticate(&mut h, login.user, login.auth),
    )
    .await??;
    let channel = step("canal SSH", cancel, h.channel_open_session())
        .await?
        .map_err(ssh_err)?;
    step(
        "sous-système SFTP",
        cancel,
        channel.request_subsystem(true, "sftp"),
    )
    .await?
    .map_err(ssh_err)?;
    let sftp = step(
        "session SFTP",
        cancel,
        SftpSession::new_with_config(channel.into_stream(), cfg),
    )
    .await?
    .map_err(|e| Error::Sftp(e.to_string()))?;
    Ok((h, sftp))
}

fn sftp_err(e: russh_sftp::client::error::Error) -> Error {
    use russh_sftp::protocol::StatusCode;
    if matches!(
        &e,
        russh_sftp::client::error::Error::Status(s) if s.status_code == StatusCode::NoSuchFile
    ) {
        return Error::NotFound(e.to_string());
    }
    Error::Sftp(e.to_string())
}

fn is_no_space(e: &std::io::Error) -> bool {
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    const EDQUOT: i32 = 69;
    #[cfg(target_os = "linux")]
    const EDQUOT: i32 = 122;
    #[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "linux")))]
    const EDQUOT: i32 = -1;
    e.kind() == std::io::ErrorKind::StorageFull
        || matches!(e.raw_os_error(), Some(28) | Some(EDQUOT))
}

fn write_io_err(e: std::io::Error) -> Error {
    if is_no_space(&e) {
        Error::LocalNoSpace(e.to_string())
    } else {
        Error::Io(format!("écriture impossible : {e}"))
    }
}

fn is_permission_denied_text(text: &str) -> bool {
    text.to_ascii_lowercase().contains("permission denied")
}

/// The server's answer about this one subfolder (no permission, or it is gone), not a failure of the session.
fn skips_subfolder(e: &russh_sftp::client::error::Error) -> bool {
    use russh_sftp::protocol::StatusCode;
    match e {
        russh_sftp::client::error::Error::Status(s) => matches!(
            s.status_code,
            StatusCode::PermissionDenied | StatusCode::NoSuchFile
        ),
        _ => is_permission_denied_text(&e.to_string()),
    }
}

/// The same for one link: the server also answers `Failure` for a link it cannot follow (a loop, a mount gone behind it), and such a link must not take the whole NAS away.
fn skips_link(e: &russh_sftp::client::error::Error) -> bool {
    use russh_sftp::protocol::StatusCode;
    skips_subfolder(e)
        || matches!(e, russh_sftp::client::error::Error::Status(s) if s.status_code == StatusCode::Failure)
}

/// Classifies a per-entry SFTP call during directory listing: `Ok(Some(v))` on success,
/// `Ok(None)` when the single entry should be skipped (broken symlink, vanished, or forbidden),
/// and `Err(e)` when the listing must abort (cancel, timeout, disconnect, or other SFTP error).
fn list_entry_result<T>(
    res: Result<std::result::Result<T, russh_sftp::client::error::Error>>,
) -> Result<Option<T>> {
    match res {
        Ok(Ok(v)) => Ok(Some(v)),
        Ok(Err(e)) if skips_subfolder(&e) => Ok(None),
        Ok(Err(e)) => Err(sftp_err(e)),
        Err(e) => Err(e),
    }
}

/// A write or a rename that failed, named by what the server said: a permission refusal, else a plain SFTP error.
fn write_err(what: &str, text: &str) -> Error {
    if is_permission_denied_text(text) {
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
    list_until(login, folder, &NEVER)
}

/// [`list`] that stops with [`Error::Cancelled`] once `cancel` is set, the connection included.
pub fn list_until(
    login: &Login<'_>,
    folder: &str,
    cancel: &AtomicBool,
) -> Result<(Vec<Entry>, String, Option<String>)> {
    run(async {
        let (h, sftp) = session(login, cancel).await?;
        let root = step(
            "dossier",
            cancel,
            sftp.canonicalize(if folder.trim().is_empty() {
                "."
            } else {
                folder.trim()
            }),
        )
        .await?
        .map_err(sftp_err)?;
        let mut out = Vec::new();
        let top = step("liste", cancel, sftp.read_dir(root.as_str()))
            .await?
            .map_err(sftp_err)?;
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
                out.push(Entry {
                    rel: name,
                    path,
                    size: md.len(),
                });
            } else if ft.is_symlink() {
                // a link is followed for what it is: a file is listed, a folder is not entered.
                // Broken or forbidden links are skipped; cancel, timeout, or a lost session abort the listing.
                let target = match step("liste", cancel, sftp.metadata(path.as_str())).await {
                    Ok(Err(e)) if skips_link(&e) => continue,
                    other => list_entry_result(other),
                };
                match target {
                    Ok(Some(t)) if t.file_type().is_file() => {
                        out.push(Entry {
                            rel: name,
                            path,
                            size: t.len(),
                        });
                    }
                    Ok(_) => {}
                    Err(e) => {
                        close_session(&h, &sftp).await;
                        return Err(e);
                    }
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
                let rd = match list_entry_result(
                    step("liste", cancel, sftp.read_dir(dir.as_str())).await,
                ) {
                    Ok(Some(rd)) => rd,
                    // A subfolder this account may not read, or removed since its parent was read, is
                    // skipped; any other error (disconnect, I/O, timeout) aborts the listing so a
                    // truncated list never replaces the saved one.
                    Ok(None) => continue,
                    Err(e) => {
                        close_session(&h, &sftp).await;
                        return Err(e);
                    }
                };
                for e in rd {
                    let name = e.file_name();
                    if name.starts_with('.') {
                        continue;
                    }
                    let ft = e.file_type();
                    if ft.is_file() {
                        out.push(Entry {
                            rel: format!("{sub}/{name}"),
                            path: join(&dir, &name),
                            size: e.metadata().len(),
                        });
                    } else if ft.is_dir()
                        && depth < MAX_DEPTH
                        && !SKIP_NAMES.contains(&name.as_str())
                    {
                        next.push(format!("{sub}/{name}"));
                    } else if ft.is_symlink() {
                        // Match the top-level listing: follow symlinks to files in subfolders too,
                        // without entering symlinked directories.
                        let path = join(&dir, &name);
                        let target = match step("liste", cancel, sftp.metadata(path.as_str())).await
                        {
                            Ok(Err(e)) if skips_link(&e) => continue,
                            other => list_entry_result(other),
                        };
                        match target {
                            Ok(Some(t)) if t.file_type().is_file() => {
                                out.push(Entry {
                                    rel: format!("{sub}/{name}"),
                                    path,
                                    size: t.len(),
                                });
                            }
                            Ok(_) => {}
                            Err(e) => {
                                close_session(&h, &sftp).await;
                                return Err(e);
                            }
                        }
                    }
                }
            }
            level = next;
        }
        let note = cut.then(|| format!("Seuls les {MAX_SUBFOLDERS} premiers sous-dossiers (par nom) ont été lus : choisis un dossier plus étroit."));
        out.sort_by(|a, b| a.rel.cmp(&b.rel));
        close_session(&h, &sftp).await;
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
    run(async {
        let (h, sftp) = session(login, &NEVER).await?;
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
                if let Ok(Ok(t)) =
                    tokio::time::timeout(STEP_TIMEOUT, sftp.metadata(path.as_str())).await
                    && t.file_type().is_dir()
                {
                    dirs.push(name);
                }
            }
        }
        dirs.sort();
        close_session(&h, &sftp).await;
        Ok((dirs, root))
    })
}

// ---- download --------------------------------------------------------------------------------------------------------------------------------------

/// SFTP read requests kept in flight during a download (`russh-sftp`'s `File` pipelines them and gives the replies in order, so the part on disk is always a
/// prefix of the remote file). 16 x 256 KiB = 4 MiB in flight covers a bandwidth-delay product of 400 Mbit/s at 80 ms.
const READ_WINDOW: usize = 16;
/// Largest SFTP packet asked for (256 KiB is what OpenSSH's `sftp-server` accepts; more would only be cut short).
const READ_PACKET: u32 = 256 * 1024;
/// How much of the end of a part is compared with the server's bytes before a resume trusts it.
const RESUME_CHECK: u64 = 64 * 1024;

fn io_err(e: impl fmt::Display) -> Error {
    Error::Io(e.to_string())
}

/// `true` when the first and the last up-to-[`RESUME_CHECK`] bytes before `have` are the same on disk and on the server (a file replaced since the part was
/// started nearly always differs in one of them). A remote file that turns out shorter than `have` does not match. Leaves both positions undefined.
async fn tail_matches(
    local: &mut std::fs::File,
    remote: &mut russh_sftp::client::fs::File,
    have: u64,
    cancel: &AtomicBool,
) -> Result<bool> {
    let k = have.min(RESUME_CHECK);
    let mut mine = vec![0u8; k as usize];
    let mut theirs = vec![0u8; k as usize];
    let starts = if have > k { vec![0, have - k] } else { vec![0] };
    for start in starts {
        local.seek(SeekFrom::Start(start)).map_err(io_err)?;
        local.read_exact(&mut mine).map_err(io_err)?;
        remote.seek(SeekFrom::Start(start)).await.map_err(io_err)?;
        match step("lecture", cancel, remote.read_exact(&mut theirs)).await? {
            Ok(_) if mine == theirs => {}
            Ok(_) => return Ok(false),
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(false),
            Err(e) => return Err(io_err(e)),
        }
    }
    Ok(true)
}

/// The library asks for as much as the server's first reply held, for the whole transfer: one short reply at the start (a disk just awake, a cache being filled) would leave the download at a
/// fraction of the line's speed until it is started again. When replies are shorter than this, a larger one is asked for again from time to time.
const SMALL_REPLY: usize = 128 * 1024;
/// After how many bytes the first time; four times as many each time after (a server that never gives more is asked a few times only).
const REPROBE: u64 = 8 << 20;

/// What a download did, for the journal: whether the time went to the network or to the disk, and how the server answered.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DownloadStats {
    /// where it started in the file (more than 0: a resume)
    pub from: u64,
    pub bytes: u64,
    /// until the first byte could be asked for: connection, login, opening
    pub connect_ms: u64,
    /// waiting for the server's replies
    pub wait_ms: u64,
    /// writing to the part
    pub write_ms: u64,
    /// the first reply, the smallest (the file's end left out) and the largest
    pub first: u64,
    pub min: u64,
    pub max: u64,
    pub replies: u64,
    /// how many times a larger reply was asked for again
    pub reprobes: u32,
}

impl fmt::Display for DownloadStats {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "from={} bytes={} connect_ms={} wait_ms={} write_ms={} replies={} first={} min={} max={} reprobes={}",
            self.from,
            self.bytes,
            self.connect_ms,
            self.wait_ms,
            self.write_ms,
            self.replies,
            self.first,
            self.min,
            self.max,
            self.reprobes
        )
    }
}

/// [`download_with_stats`] without the numbers.
pub fn download(
    login: &Login<'_>,
    remote: &str,
    part: &Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<u64> {
    download_with_stats(
        login,
        remote,
        part,
        cancel,
        progress,
        &mut DownloadStats::default(),
    )
}

/// Downloads `remote` into `part` (a `.part` file the caller renames when this returns): a `part` left by a cut connection is continued where it stops when
/// it is not larger than the remote file **and** its first and last 64 KiB equal the server's bytes at the same place (else it starts again from 0). `progress(done,
/// total)` is called about four times a second; `cancel` is heard from the connection on and leaves the part (always a valid prefix) for a later resume. Returns
/// the size of the finished file.
pub fn download_with_stats(
    login: &Login<'_>,
    remote: &str,
    part: &Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64, u64),
    stats: &mut DownloadStats,
) -> Result<u64> {
    let begun = Instant::now();
    run(async {
        let cfg = russh_sftp::client::Config {
            max_packet_len: READ_PACKET,
            max_concurrent_reads: READ_WINDOW,
            ..Default::default()
        };
        let (h, sftp) = session_with(login, patient(cfg), cancel).await?;
        let total = step("métadonnées", cancel, sftp.metadata(remote))
            .await?
            .map_err(sftp_err)?
            .len();
        let have = std::fs::metadata(part).map(|m| m.len()).unwrap_or(0);
        let mut out = std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(part)
            .map_err(io_err)?;
        let mut file = step("ouverture", cancel, sftp.open(remote))
            .await?
            .map_err(sftp_err)?;
        let mut done = if have > 0
            && have <= total
            && tail_matches(&mut out, &mut file, have, cancel).await?
        {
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
        *stats = DownloadStats {
            from: done,
            connect_ms: begun.elapsed().as_millis() as u64,
            ..Default::default()
        };
        let (mut wait, mut write) = (Duration::ZERO, Duration::ZERO);
        let (mut probed_at, mut probe_after) = (done, REPROBE);
        progress(done, total);
        while done < total {
            if cancel.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
            let asked = Instant::now();
            let got = run_cancellable(STEP_TIMEOUT, cancel, file.read(&mut buf)).await;
            wait += asked.elapsed();
            stats.wait_ms = wait.as_millis() as u64;
            let n = match got {
                Ok(Ok(n)) => n,
                Ok(Err(e)) => return Err(Error::Io(e.to_string())),
                Err(CancelOrTimeout::Cancelled) => return Err(Error::Cancelled),
                Err(CancelOrTimeout::TimedOut) => return Err(Error::Timeout("lecture")),
            };
            if n == 0 {
                break;
            }
            let wrote = Instant::now();
            out.write_all(&buf[..n]).map_err(write_io_err)?;
            write += wrote.elapsed();
            done += n as u64;
            stats.write_ms = write.as_millis() as u64;
            stats.bytes += n as u64;
            stats.replies += 1;
            if stats.replies == 1 {
                stats.first = n as u64;
            }
            stats.max = stats.max.max(n as u64);
            if done < total {
                stats.min = if stats.min == 0 {
                    n as u64
                } else {
                    stats.min.min(n as u64)
                };
                if n < SMALL_REPLY && done - probed_at >= probe_after {
                    // a seek forgets the size the replies are asked for in, and the few small ones under way
                    file.seek(SeekFrom::Start(done)).await.map_err(io_err)?;
                    (probed_at, probe_after) = (done, probe_after.saturating_mul(4));
                    stats.reprobes += 1;
                }
            }
            if last.elapsed() >= Duration::from_millis(250) {
                last = Instant::now();
                progress(done, total);
            }
        }
        out.flush().map_err(write_io_err)?;
        progress(done, total);
        drop(file);
        close_session(&h, &sftp).await;
        if done != total {
            return Err(Error::Io(format!(
                "transfert incomplet ({done} sur {total} octets) : la reprise est possible"
            )));
        }
        Ok(done)
    })
}

#[cfg(test)]
mod cancellable_tests {
    use super::*;

    fn rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    #[test]
    fn run_cancellable_times_out_on_a_stalled_future() {
        let cancel = AtomicBool::new(false);
        let r = rt().block_on(run_cancellable(
            Duration::from_millis(600),
            &cancel,
            std::future::pending::<()>(),
        ));
        assert!(matches!(r, Err(CancelOrTimeout::TimedOut)));
    }

    #[test]
    fn run_cancellable_hears_a_cancel_on_a_stalled_future() {
        let cancel = std::sync::Arc::new(AtomicBool::new(false));
        let c = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            c.store(true, Ordering::Relaxed);
        });
        let r = rt().block_on(run_cancellable(
            Duration::from_secs(30),
            &cancel,
            std::future::pending::<()>(),
        ));
        assert!(matches!(r, Err(CancelOrTimeout::Cancelled)));
    }

    /// Pause, or a cancelled refresh, while the NAS accepts the connection and says nothing (asleep, or a port that is not SSH).
    #[test]
    fn a_cancel_is_heard_while_the_server_has_not_answered() {
        let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let auth = Auth::password("x");
        let login = Login {
            host: "127.0.0.1",
            port: silent.local_addr().unwrap().port(),
            user: "nas",
            auth: &auth,
            pinned: "SHA256:x",
        };
        let part = std::env::temp_dir().join(format!("ibx-never-{}.part", std::process::id()));
        let cancelled_after = |what: &dyn Fn(&AtomicBool) -> Option<Error>| {
            let cancel = AtomicBool::new(false);
            let t = Instant::now();
            std::thread::scope(|s| {
                s.spawn(|| {
                    std::thread::sleep(Duration::from_millis(300));
                    cancel.store(true, Ordering::Relaxed);
                });
                assert_eq!(what(&cancel), Some(Error::Cancelled));
            });
            assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
        };
        cancelled_after(&|c| download(&login, "a.nsp", &part, c, &mut |_, _| {}).err());
        assert!(!part.exists(), "nothing is written before the login");
        cancelled_after(&|c| list_until(&login, "", c).err());
    }

    #[test]
    fn a_vanished_or_forbidden_subfolder_is_skipped_a_lost_session_is_not() {
        use russh_sftp::client::error::Error as E;
        use russh_sftp::protocol::{Status, StatusCode};
        let status = |status_code| {
            E::Status(Status {
                id: 1,
                status_code,
                error_message: String::new(),
                language_tag: String::new(),
            })
        };
        assert!(skips_subfolder(&status(StatusCode::PermissionDenied)));
        assert!(skips_subfolder(&status(StatusCode::NoSuchFile)));
        assert!(!skips_subfolder(&status(StatusCode::Failure)));
        assert!(!skips_subfolder(&status(StatusCode::ConnectionLost)));
        assert!(!skips_subfolder(&E::Timeout));
        assert!(!skips_subfolder(&E::IO("reset".into())));
    }

    #[test]
    fn permission_denied_classification_is_case_insensitive_and_specific() {
        assert!(is_permission_denied_text("Status: Permission denied"));
        assert!(is_permission_denied_text("permission denied"));
        assert!(!is_permission_denied_text("Connection reset by peer"));
        assert!(!is_permission_denied_text("UnexpectedEof"));
    }

    #[test]
    fn list_entry_result_skips_broken_entries_and_propagates_cancel_timeout_and_fatal() {
        use russh_sftp::client::error::Error as E;
        use russh_sftp::protocol::{Status, StatusCode};
        let status = |status_code| {
            E::Status(Status {
                id: 1,
                status_code,
                error_message: String::new(),
                language_tag: String::new(),
            })
        };
        assert_eq!(list_entry_result::<u32>(Ok(Ok(7))), Ok(Some(7)));
        assert_eq!(
            list_entry_result::<u32>(Ok(Err(status(StatusCode::NoSuchFile)))),
            Ok(None)
        );
        assert_eq!(
            list_entry_result::<u32>(Ok(Err(status(StatusCode::PermissionDenied)))),
            Ok(None)
        );
        assert_eq!(
            list_entry_result::<u32>(Err(Error::Cancelled)),
            Err(Error::Cancelled)
        );
        assert_eq!(
            list_entry_result::<u32>(Err(Error::Timeout("liste"))),
            Err(Error::Timeout("liste"))
        );
        assert!(matches!(
            list_entry_result::<u32>(Ok(Err(status(StatusCode::ConnectionLost)))),
            Err(Error::Sftp(_))
        ));
        assert!(matches!(
            list_entry_result::<u32>(Ok(Err(E::IO("reset".into())))),
            Err(Error::Sftp(_))
        ));
        assert!(matches!(
            list_entry_result::<u32>(Ok(Err(E::Timeout))),
            Err(Error::Sftp(_))
        ));
    }

    #[test]
    fn run_detaches_in_flight_blocking_task_without_stalling_on_drop() {
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let t = Instant::now();
        let res: Result<()> = run(async move {
            drop(tokio::task::spawn_blocking(move || {
                let _ = started_tx.send(());
                std::thread::sleep(Duration::from_secs(10));
            }));
            let _ = started_rx.recv();
            Err(Error::Timeout("connexion"))
        });
        assert_eq!(res, Err(Error::Timeout("connexion")));
        assert!(t.elapsed() < Duration::from_secs(2), "{:?}", t.elapsed());
    }

    #[test]
    fn list_until_symlink_propagates_cancel_and_fatal_errors_but_skips_broken_links() {
        use russh::keys::{Algorithm, PrivateKey};
        use russh::server::{self, Auth as SAuth, Msg, Server as _, Session};
        use russh::{Channel, ChannelId};
        use russh_sftp::protocol::{
            Attrs, File, FileAttributes, Handle as SftpHandle, Name, Status, StatusCode, Version,
        };
        use std::collections::HashMap;
        use std::net::SocketAddr;

        #[derive(Clone, Copy)]
        enum Mode {
            Broken,
            DeadMount,
            File,
            Disconnect,
            Stall,
        }

        #[derive(Clone)]
        struct Srv(Mode);

        struct Sess {
            mode: Mode,
            channels: HashMap<ChannelId, Channel<Msg>>,
        }

        struct MockSftp {
            mode: Mode,
            read_once: bool,
        }

        impl server::Server for Srv {
            type Handler = Sess;
            fn new_client(&mut self, _: Option<SocketAddr>) -> Sess {
                Sess {
                    mode: self.0,
                    channels: HashMap::new(),
                }
            }
        }

        impl server::Handler for Sess {
            type Error = russh::Error;

            async fn auth_password(
                &mut self,
                _: &str,
                _: &str,
            ) -> std::result::Result<SAuth, Self::Error> {
                Ok(SAuth::Accept)
            }

            async fn channel_open_session(
                &mut self,
                channel: Channel<Msg>,
                reply: russh::server::ChannelOpenHandle,
                _: &mut Session,
            ) -> std::result::Result<(), Self::Error> {
                self.channels.insert(channel.id(), channel);
                reply.accept().await;
                Ok(())
            }

            async fn subsystem_request(
                &mut self,
                id: ChannelId,
                name: &str,
                session: &mut Session,
            ) -> std::result::Result<(), Self::Error> {
                if name == "sftp" {
                    let ch = self.channels.remove(&id).unwrap();
                    session.channel_success(id)?;
                    let h = MockSftp {
                        mode: self.mode,
                        read_once: false,
                    };
                    tokio::spawn(async move { russh_sftp::server::run(ch.into_stream(), h).await });
                } else {
                    session.channel_failure(id)?;
                }
                Ok(())
            }
        }

        impl russh_sftp::server::Handler for MockSftp {
            type Error = StatusCode;

            fn unimplemented(&self) -> Self::Error {
                StatusCode::OpUnsupported
            }

            async fn init(
                &mut self,
                _: u32,
                _: HashMap<String, String>,
            ) -> std::result::Result<Version, Self::Error> {
                Ok(Version::new())
            }

            async fn realpath(
                &mut self,
                id: u32,
                _: String,
            ) -> std::result::Result<Name, Self::Error> {
                Ok(Name {
                    id,
                    files: vec![File::dummy("/")],
                })
            }

            async fn opendir(
                &mut self,
                id: u32,
                _: String,
            ) -> std::result::Result<SftpHandle, Self::Error> {
                Ok(SftpHandle {
                    id,
                    handle: "d".into(),
                })
            }

            async fn readdir(
                &mut self,
                id: u32,
                _: russh_sftp::protocol::SftpHandle,
            ) -> std::result::Result<Name, Self::Error> {
                if self.read_once {
                    return Err(StatusCode::Eof);
                }
                self.read_once = true;
                let attrs = FileAttributes {
                    permissions: Some(0o120777),
                    ..Default::default()
                };
                Ok(Name {
                    id,
                    files: vec![File::new("link.nsp", attrs)],
                })
            }

            async fn close(
                &mut self,
                id: u32,
                _: russh_sftp::protocol::SftpHandle,
            ) -> std::result::Result<Status, Self::Error> {
                Ok(Status {
                    id,
                    status_code: StatusCode::Ok,
                    error_message: String::new(),
                    language_tag: String::new(),
                })
            }

            async fn stat(
                &mut self,
                id: u32,
                _: String,
            ) -> std::result::Result<Attrs, Self::Error> {
                match self.mode {
                    Mode::Broken => Err(StatusCode::NoSuchFile),
                    Mode::DeadMount => Err(StatusCode::Failure),
                    Mode::Disconnect => Err(StatusCode::ConnectionLost),
                    Mode::Stall => std::future::pending().await,
                    Mode::File => {
                        let mut attrs = FileAttributes {
                            size: Some(123),
                            ..Default::default()
                        };
                        attrs.set_regular(true);
                        Ok(Attrs { id, attrs })
                    }
                }
            }
        }

        let spawn = |mode: Mode| {
            let key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();
            let fp = key.public_key().fingerprint(HashAlg::Sha256).to_string();
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let rt = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                    .unwrap();
                rt.block_on(async move {
                    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                    tx.send(listener.local_addr().unwrap().port()).unwrap();
                    let cfg = server::Config {
                        keys: vec![key],
                        auth_rejection_time: Duration::from_millis(5),
                        auth_rejection_time_initial: Some(Duration::from_millis(0)),
                        ..Default::default()
                    };
                    let mut srv = Srv(mode);
                    let _ = srv.run_on_socket(Arc::new(cfg), &listener).await;
                });
            });
            (rx.recv().unwrap(), fp)
        };

        let auth = Auth::password("x");

        // Broken symlink: skipped cleanly.
        let (port, fp) = spawn(Mode::Broken);
        let login = Login {
            host: "127.0.0.1",
            port,
            user: "nas",
            auth: &auth,
            pinned: &fp,
        };
        let (entries, _, _) = list_until(&login, "", &NEVER).unwrap();
        assert!(entries.is_empty());

        // A link the server can only answer `Failure` for (a loop, a mount gone behind it): that link is skipped, the NAS is still listed.
        let (port, fp) = spawn(Mode::DeadMount);
        let login = Login {
            host: "127.0.0.1",
            port,
            user: "nas",
            auth: &auth,
            pinned: &fp,
        };
        let (entries, _, _) = list_until(&login, "", &NEVER).unwrap();
        assert!(entries.is_empty());

        // Valid symlink to regular file: listed with target size.
        let (port, fp) = spawn(Mode::File);
        let login = Login {
            host: "127.0.0.1",
            port,
            user: "nas",
            auth: &auth,
            pinned: &fp,
        };
        let (entries, _, _) = list_until(&login, "", &NEVER).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].rel, "link.nsp");
        assert_eq!(entries[0].size, 123);

        // Fatal session disconnect on symlink stat: propagated as Error::Sftp (not swallowed).
        let (port, fp) = spawn(Mode::Disconnect);
        let login = Login {
            host: "127.0.0.1",
            port,
            user: "nas",
            auth: &auth,
            pinned: &fp,
        };
        assert!(matches!(
            list_until(&login, "", &NEVER),
            Err(Error::Sftp(_))
        ));

        // Cancel during stalled symlink stat: propagated as Error::Cancelled promptly.
        let (port, fp) = spawn(Mode::Stall);
        let login = Login {
            host: "127.0.0.1",
            port,
            user: "nas",
            auth: &auth,
            pinned: &fp,
        };
        let cancel = AtomicBool::new(false);
        let t = Instant::now();
        std::thread::scope(|s| {
            s.spawn(|| {
                std::thread::sleep(Duration::from_millis(300));
                cancel.store(true, Ordering::Relaxed);
            });
            assert_eq!(list_until(&login, "", &cancel), Err(Error::Cancelled));
        });
        assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
    }

    #[test]
    fn no_such_file_and_local_enospc_are_not_generic_io_errors() {
        use russh_sftp::client::error::Error as E;
        use russh_sftp::protocol::{Status, StatusCode};
        let status = |status_code| {
            E::Status(Status {
                id: 1,
                status_code,
                error_message: String::new(),
                language_tag: String::new(),
            })
        };
        assert!(matches!(
            sftp_err(status(StatusCode::NoSuchFile)),
            Error::NotFound(_)
        ));
        assert!(matches!(
            sftp_err(status(StatusCode::ConnectionLost)),
            Error::Sftp(_)
        ));
        assert!(matches!(
            write_io_err(std::io::Error::from_raw_os_error(28)),
            Error::LocalNoSpace(_)
        ));
        assert!(matches!(
            write_io_err(std::io::Error::from(std::io::ErrorKind::StorageFull)),
            Error::LocalNoSpace(_)
        ));
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        assert!(matches!(
            write_io_err(std::io::Error::from_raw_os_error(69)),
            Error::LocalNoSpace(_)
        ));
        assert!(matches!(
            write_io_err(std::io::Error::from(std::io::ErrorKind::BrokenPipe)),
            Error::Io(_)
        ));
    }
}
