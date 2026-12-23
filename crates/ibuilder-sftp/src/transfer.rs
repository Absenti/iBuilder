//! Upload (a file to the NAS: `<name>.part`, then renamed) and random reads (the head of a game file, for its cover, without downloading it).
//!
//! Both are what the rest of the crate is: blocking, one pinned host key, no credential before the key is checked.

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use russh::client::Handle;
use russh_sftp::client::SftpSession;
use russh_sftp::client::fs::File as RemoteFile;
use russh_sftp::protocol::{FileAttributes, OpenFlags};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

use super::{Error, Login, Pin, Result, STEP_TIMEOUT, runtime, session, write_err};

/// Bytes sent per write call (the library cuts them to the server's packet size and keeps several unacknowledged).
const CHUNK: usize = 512 * 1024;
/// After this many bytes the acknowledgements are awaited, so that what is behind that point is known to be there whole.
const CHECKPOINT: u64 = 8 * 1024 * 1024;
/// How much of a part left on the server is compared with the local file before it is continued.
const TAIL_CHECK: u64 = 64 * 1024;

fn io_err(e: std::io::Error) -> Error {
    Error::Io(e.to_string())
}

/// Folders of `dir` that do not exist yet, created from the top (`mkdir -p`).
async fn make_dirs(sftp: &SftpSession, dir: &str) -> Result<()> {
    let mut missing: Vec<String> = Vec::new();
    let mut cur = dir.trim_end_matches('/').to_string();
    while !cur.is_empty() {
        match tokio::time::timeout(STEP_TIMEOUT, sftp.metadata(cur.as_str())).await {
            Ok(Ok(_)) => break,
            Ok(Err(_)) => {}
            Err(_) => return Err(Error::Timeout("dossier")),
        }
        missing.push(cur.clone());
        match cur.rfind('/') {
            Some(0) | None => break,
            Some(i) => cur.truncate(i),
        }
    }
    for d in missing.iter().rev() {
        let created = tokio::time::timeout(STEP_TIMEOUT, sftp.create_dir(d.as_str()))
            .await
            .map_err(|_| Error::Timeout("dossier"))?;
        if let Err(e) = created {
            // Two concurrent uploads (e.g. AutoSaveSync) can race to create the same parent
            // directory: re-check metadata before failing with SSH_FX_FAILURE.
            let exists_as_dir = matches!(
                tokio::time::timeout(STEP_TIMEOUT, sftp.metadata(d.as_str())).await,
                Ok(Ok(m)) if m.is_dir()
            );
            if !exists_as_dir {
                return Err(write_err(&format!("créer le dossier {d}"), &e.to_string()));
            }
        }
    }
    Ok(())
}

/// What the server says is free in `dir`, when it speaks `statvfs@openssh.com` (OpenSSH does; many NAS do not).
async fn free_bytes(sftp: &SftpSession, dir: &str) -> Option<u64> {
    let st = tokio::time::timeout(
        STEP_TIMEOUT,
        sftp.fs_info(if dir.is_empty() { "." } else { dir }),
    )
    .await
    .ok()?
    .ok()??;
    let unit = if st.fragment_size > 0 {
        st.fragment_size
    } else {
        st.block_size
    };
    Some(st.blocks_avail.saturating_mul(unit))
}

/// A failed write, named: a permission refusal, a full disk (the server's free space is asked again for the number), else the server's own words.
async fn write_failed(sftp: &SftpSession, dir: &str, remote: &str, need: u64, text: &str) -> Error {
    let low = text.to_ascii_lowercase();
    if low.contains("permission denied") {
        return Error::Permission(remote.to_string());
    }
    let free = free_bytes(sftp, dir).await;
    let full = low.contains("space")
        || low.contains("quota")
        || low.contains("full")
        || free.is_some_and(|f| f < need);
    if full {
        return Error::NoSpace { need, free };
    }
    // a bare « Failure » on a write is, on most NAS, a disk or a quota that said no without saying why
    if low.starts_with("failure") {
        return Error::NoSpace { need, free };
    }
    Error::Sftp(format!("écriture sur {remote} : {text}"))
}

/// Short timeout used for best-effort cleanup after cancellation or a transport timeout so cancelling
/// an upload never blocks for another 30–60 s.
const CANCEL_CLEANUP_TIMEOUT: Duration = Duration::from_secs(5);

/// Whether an SFTP error from `set_metadata` is an explicit server refusal (as opposed to a timeout
/// or broken transport), so a multi-GB `.part` is never deleted on a transient disconnect.
fn is_server_truncate_refusal(e: &russh_sftp::client::error::Error) -> bool {
    use russh_sftp::protocol::StatusCode;
    matches!(
        e,
        russh_sftp::client::error::Error::Status(s)
            if matches!(
                s.status_code,
                StatusCode::OpUnsupported
                    | StatusCode::PermissionDenied
                    | StatusCode::Failure
                    | StatusCode::BadMessage
            )
    )
}

/// After a write that failed, the part may hold writes that came after the failed one (a server goes on with the requests already in flight): only what is
/// before the last checkpoint is known to be whole. The part is cut back to it (or removed ONLY when the server explicitly refuses the truncate, never on a
/// timeout or disconnect).
async fn cut_back(sftp: &SftpSession, part: &str, checkpoint: u64, timeout: Duration) {
    let attrs = FileAttributes {
        size: Some(checkpoint),
        ..Default::default()
    };
    let cut = tokio::time::timeout(timeout, sftp.set_metadata(part, attrs)).await;
    if let Ok(Err(ref err)) = cut
        && is_server_truncate_refusal(err)
    {
        let _ = tokio::time::timeout(timeout, sftp.remove_file(part)).await;
    }
}

/// The files that hold a secret of the user and are never sent anywhere (the keys of the console, a signing certificate), by name: what `local` is called when it is one.
pub fn never_leaves(local: &Path) -> Option<String> {
    let name = local.file_name()?.to_str()?.to_ascii_lowercase();
    let secret = matches!(name.as_str(), "prod.keys" | "title.keys" | "dev.keys")
        || [".p12", ".pfx", ".mobileprovision", ".pem", ".key"]
            .iter()
            .any(|e| name.ends_with(e));
    secret.then_some(name)
}

/// Sends `local` to `remote` (a full remote path; the folders above it are created). The bytes go to `<remote>.part`; once they are all there (and the size
/// checked) the old file, if any, is replaced by the part: a cut connection or a cancel leaves the part, which the next call continues where it stops after
/// checking its last 64 KB against the local file (a part that does not match starts again). `progress(done, total)` is called about four times a second.
/// Errors name what went wrong: [`Error::Permission`], [`Error::NoSpace`] (the server's free space is checked first when it tells it), [`Error::Cancelled`].
/// Returns the size sent.
pub fn upload(
    login: &Login<'_>,
    local: &Path,
    remote: &str,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<u64> {
    let remote = remote.trim();
    if let Some(name) = never_leaves(local) {
        return Err(Error::Bad(format!(
            "{name} ne part jamais de l'iPhone : envoi refusé"
        )));
    }
    if remote.is_empty() || remote.ends_with('/') {
        return Err(Error::Bad("chemin distant manquant".into()));
    }
    let mut src = std::fs::File::open(local)
        .map_err(|e| Error::Io(format!("lecture impossible : {} ({e})", local.display())))?;
    let total = src.metadata().map_err(io_err)?.len();
    let part = format!("{remote}.part");
    let dir = remote
        .rsplit_once('/')
        .map(|(d, _)| if d.is_empty() { "/" } else { d })
        .unwrap_or("");
    crate::run(async {
        let (h, sftp) = session(login, cancel).await?;
        if !dir.is_empty() {
            make_dirs(&sftp, dir).await?;
        }
        // what the server already holds of this file
        let mut have = match tokio::time::timeout(STEP_TIMEOUT, sftp.metadata(part.as_str())).await
        {
            Ok(Ok(m)) if m.len() <= total => m.len(),
            _ => 0,
        };
        if have > 0 {
            let n = have.min(TAIL_CHECK) as usize;
            let mut theirs = vec![0u8; n];
            let mut theirs_head = vec![0u8; n];
            let ok = tokio::time::timeout(STEP_TIMEOUT, async {
                let mut f = sftp.open(part.as_str()).await.ok()?;
                f.read_exact(&mut theirs_head).await.ok()?;
                f.seek(SeekFrom::Start(have - n as u64)).await.ok()?;
                f.read_exact(&mut theirs).await.ok()?;
                Some(())
            })
            .await
            .ok()
            .flatten()
            .is_some();
            let mut mine = vec![0u8; n];
            let mut mine_head = vec![0u8; n];
            src.seek(SeekFrom::Start(0)).map_err(io_err)?;
            src.read_exact(&mut mine_head).map_err(io_err)?;
            src.seek(SeekFrom::Start(have - n as u64)).map_err(io_err)?;
            src.read_exact(&mut mine).map_err(io_err)?;
            if !ok || mine != theirs || mine_head != theirs_head {
                have = 0;
            }
        }
        let need = total - have;
        if let Some(free) = free_bytes(&sftp, dir).await
            && free < need
        {
            return Err(Error::NoSpace {
                need,
                free: Some(free),
            });
        }
        let flags = if have == 0 {
            OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::TRUNCATE
        } else {
            OpenFlags::WRITE | OpenFlags::CREATE
        };
        let mut out =
            tokio::time::timeout(STEP_TIMEOUT, sftp.open_with_flags(part.as_str(), flags))
                .await
                .map_err(|_| Error::Timeout("ouverture"))?
                .map_err(|e| write_err(&format!("ouvrir {part}"), &e.to_string()))?;
        out.seek(SeekFrom::Start(have)).await.map_err(io_err)?;
        src.seek(SeekFrom::Start(have)).map_err(io_err)?;
        let mut buf = vec![0u8; CHUNK];
        let mut done = have;
        let mut checkpoint = have;
        let mut last = Instant::now();
        progress(done, total);
        while done < total {
            if cancel.load(Ordering::Relaxed) {
                let closed = tokio::time::timeout(Duration::from_secs(5), out.shutdown()).await;
                drop(out);
                if !matches!(closed, Ok(Ok(()))) {
                    cut_back(&sftp, &part, checkpoint, CANCEL_CLEANUP_TIMEOUT).await;
                }
                return Err(Error::Cancelled);
            }
            let want = CHUNK.min((total - done) as usize);
            src.read_exact(&mut buf[..want])
                .map_err(|e| Error::Io(format!("lecture interrompue : {e}")))?;
            let sent = crate::run_cancellable(
                Duration::from_secs(60),
                cancel,
                out.write_all(&buf[..want]),
            )
            .await;
            match sent {
                Err(crate::CancelOrTimeout::Cancelled) => {
                    drop(out);
                    cut_back(&sftp, &part, checkpoint, CANCEL_CLEANUP_TIMEOUT).await;
                    return Err(Error::Cancelled);
                }
                Err(crate::CancelOrTimeout::TimedOut) => {
                    drop(out);
                    cut_back(&sftp, &part, checkpoint, CANCEL_CLEANUP_TIMEOUT).await;
                    return Err(Error::Timeout("écriture"));
                }
                Ok(Err(e)) => {
                    let _ = tokio::time::timeout(Duration::from_secs(5), out.shutdown()).await;
                    drop(out);
                    let err =
                        write_failed(&sftp, dir, remote, total - checkpoint, &e.to_string()).await;
                    cut_back(&sftp, &part, checkpoint, STEP_TIMEOUT).await;
                    return Err(err);
                }
                Ok(Ok(())) => {}
            }
            done += want as u64;
            if done - checkpoint >= CHECKPOINT {
                match crate::run_cancellable(Duration::from_secs(120), cancel, out.flush()).await {
                    Err(crate::CancelOrTimeout::Cancelled) => {
                        drop(out);
                        cut_back(&sftp, &part, checkpoint, CANCEL_CLEANUP_TIMEOUT).await;
                        return Err(Error::Cancelled);
                    }
                    Err(crate::CancelOrTimeout::TimedOut) => {
                        drop(out);
                        cut_back(&sftp, &part, checkpoint, CANCEL_CLEANUP_TIMEOUT).await;
                        return Err(Error::Timeout("écriture"));
                    }
                    Ok(Err(e)) => {
                        let _ = tokio::time::timeout(Duration::from_secs(5), out.shutdown()).await;
                        drop(out);
                        let err =
                            write_failed(&sftp, dir, remote, total - checkpoint, &e.to_string())
                                .await;
                        cut_back(&sftp, &part, checkpoint, STEP_TIMEOUT).await;
                        return Err(err);
                    }
                    Ok(Ok(())) => checkpoint = done,
                }
            }
            if last.elapsed() >= Duration::from_millis(250) {
                last = Instant::now();
                progress(done, total);
            }
        }
        // the acknowledgements still in flight: a write the server refused shows here
        match crate::run_cancellable(Duration::from_secs(120), cancel, out.shutdown()).await {
            Err(crate::CancelOrTimeout::Cancelled) => {
                drop(out);
                cut_back(&sftp, &part, checkpoint, CANCEL_CLEANUP_TIMEOUT).await;
                return Err(Error::Cancelled);
            }
            Err(crate::CancelOrTimeout::TimedOut) => {
                drop(out);
                cut_back(&sftp, &part, checkpoint, CANCEL_CLEANUP_TIMEOUT).await;
                return Err(Error::Timeout("fin de l'écriture"));
            }
            Ok(Err(e)) => {
                drop(out);
                let err =
                    write_failed(&sftp, dir, remote, total - checkpoint, &e.to_string()).await;
                cut_back(&sftp, &part, checkpoint, STEP_TIMEOUT).await;
                return Err(err);
            }
            Ok(Ok(())) => {}
        }
        drop(out);
        let there = tokio::time::timeout(STEP_TIMEOUT, sftp.metadata(part.as_str()))
            .await
            .map_err(|_| Error::Timeout("contrôle"))?
            .map(|m| m.len())
            .map_err(|e| Error::Sftp(e.to_string()))?;
        if there != total {
            return Err(Error::Sftp(format!(
                "la NAS n'a gardé que {there} octets sur {total} : relance l'envoi (il reprendra)"
            )));
        }
        progress(total, total);
        // the old file goes only now that the new one is whole
        let renamed = tokio::time::timeout(STEP_TIMEOUT, sftp.posix_rename(part.as_str(), remote))
            .await
            .map_err(|_| Error::Timeout("renommage"))?;
        if !matches!(renamed, Ok(true)) {
            if matches!(
                tokio::time::timeout(STEP_TIMEOUT, sftp.try_exists(remote)).await,
                Ok(Ok(true))
            ) {
                tokio::time::timeout(STEP_TIMEOUT, sftp.remove_file(remote))
                    .await
                    .map_err(|_| Error::Timeout("remplacement"))?
                    .map_err(|e| write_err(&format!("remplacer {remote}"), &e.to_string()))?;
            }
            tokio::time::timeout(STEP_TIMEOUT, sftp.rename(part.as_str(), remote))
                .await
                .map_err(|_| Error::Timeout("renommage"))?
                .map_err(|e| write_err(&format!("renommer {part}"), &e.to_string()))?;
        }
        crate::close_session(&h, &sftp).await;
        Ok(total)
    })
}

// ---- random reads -------------------------------------------------------------------------------------------------------------------------------

/// One logged-in session that several files are read through (a pass over many covers costs one handshake).
pub struct Connection {
    rt: Arc<tokio::runtime::Runtime>,
    h: Handle<Pin>,
    sftp: SftpSession,
}

fn block_or_shutdown<T>(
    rt: tokio::runtime::Runtime,
    fut: impl std::future::Future<Output = Result<T>>,
) -> Result<(Arc<tokio::runtime::Runtime>, T)> {
    match rt.block_on(fut) {
        Ok(v) => Ok((Arc::new(rt), v)),
        Err(e) => {
            // Dropping a runtime waits for any in-flight blocking task (e.g. a stalled DNS lookup)
            // that outlived CONNECT_TIMEOUT; detach it in the background as `crate::run` does.
            rt.shutdown_background();
            Err(e)
        }
    }
}

impl Connection {
    /// Connects (the host key checked first), logs in and opens the SFTP subsystem.
    pub fn open(login: &Login<'_>) -> Result<Connection> {
        let (rt, (h, sftp)) = block_or_shutdown(
            runtime()?,
            crate::session_with(
                login,
                crate::patient(russh_sftp::client::Config {
                    // positioned reads of a few KB: the default would queue 16 replies of 256 KiB behind each and throw them away, 4 MiB of the NAS's line for a cover's block
                    max_packet_len: 64 * 1024,
                    max_concurrent_reads: 1,
                    ..Default::default()
                }),
                &crate::NEVER,
            ),
        )?;
        Ok(Connection { rt, h, sftp })
    }

    /// A file of the server, opened for positioned reads. `budget` is the most bytes [`RemoteReader::read_range`] will fetch in total.
    pub fn reader(&self, remote: &str, budget: u64) -> Result<RemoteReader> {
        let (file, size) = self.rt.block_on(async {
            let size = tokio::time::timeout(STEP_TIMEOUT, self.sftp.metadata(remote))
                .await
                .map_err(|_| Error::Timeout("fichier"))?
                .map_err(|e| Error::Sftp(e.to_string()))?
                .len();
            let file = tokio::time::timeout(STEP_TIMEOUT, self.sftp.open(remote))
                .await
                .map_err(|_| Error::Timeout("ouverture"))?
                .map_err(|e| Error::Sftp(e.to_string()))?;
            Ok::<_, Error>((file, size))
        })?;
        Ok(RemoteReader {
            rt: self.rt.clone(),
            file,
            size,
            fetched: 0,
            requests: 0,
            budget,
        })
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        let (rt, sftp, h) = (&self.rt, &self.sftp, &self.h);
        rt.block_on(async {
            let _ = tokio::time::timeout(Duration::from_secs(2), async {
                let _ = sftp.close().await;
                let _ = h
                    .disconnect(russh::Disconnect::ByApplication, "", "en")
                    .await;
            })
            .await;
        });
    }
}

/// Positioned reads of one remote file, counting what it fetches. Owns what it needs: it can outlive the [`Connection`] value that made it only while that
/// connection is alive (drop the readers first).
pub struct RemoteReader {
    rt: Arc<tokio::runtime::Runtime>,
    file: RemoteFile,
    size: u64,
    fetched: u64,
    requests: u64,
    budget: u64,
}

impl RemoteReader {
    pub fn size(&self) -> u64 {
        self.size
    }
    /// Bytes fetched so far.
    pub fn fetched(&self) -> u64 {
        self.fetched
    }
    /// Read requests made so far.
    pub fn requests(&self) -> u64 {
        self.requests
    }

    /// Up to `len` bytes at `offset` (fewer at the end of the file; empty past it). Over the budget: [`Error::Budget`], and nothing is fetched.
    pub fn read_range(&mut self, offset: u64, len: usize) -> Result<Vec<u8>> {
        if offset >= self.size || len == 0 {
            return Ok(Vec::new());
        }
        let len = len.min((self.size - offset) as usize);
        if self.fetched + len as u64 > self.budget {
            return Err(Error::Budget(self.budget));
        }
        self.requests += 1;
        let file = &mut self.file;
        let out = self.rt.block_on(async {
            file.seek(SeekFrom::Start(offset)).await.map_err(io_err)?;
            let mut out = vec![0u8; len];
            let mut got = 0;
            while got < len {
                let n = tokio::time::timeout(STEP_TIMEOUT, file.read(&mut out[got..]))
                    .await
                    .map_err(|_| Error::Timeout("lecture"))?
                    .map_err(io_err)?;
                if n == 0 {
                    break;
                }
                got += n;
            }
            out.truncate(got);
            Ok::<_, Error>(out)
        })?;
        self.fetched += out.len() as u64;
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn block_or_shutdown_detaches_blocking_task_on_error() {
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let t = Instant::now();
        let res = block_or_shutdown(runtime().unwrap(), async move {
            drop(tokio::task::spawn_blocking(move || {
                let _ = started_tx.send(());
                std::thread::sleep(Duration::from_secs(10));
            }));
            let _ = started_rx.recv();
            Err::<(), _>(Error::Timeout("connexion"))
        });
        assert_eq!(res.err(), Some(Error::Timeout("connexion")));
        assert!(t.elapsed() < Duration::from_secs(2), "{:?}", t.elapsed());

        let (_rt, val) =
            block_or_shutdown(runtime().unwrap(), async { Ok::<_, Error>(42) }).unwrap();
        assert_eq!(val, 42);
    }

    #[test]
    fn cut_back_refusal_distinguishes_server_refusal_from_transport_loss() {
        use russh_sftp::client::error::Error as SftpErr;
        use russh_sftp::protocol::{Status, StatusCode};
        let status = |code| {
            SftpErr::Status(Status {
                id: 1,
                status_code: code,
                error_message: String::new(),
                language_tag: String::new(),
            })
        };
        assert!(is_server_truncate_refusal(&status(
            StatusCode::OpUnsupported
        )));
        assert!(is_server_truncate_refusal(&status(
            StatusCode::PermissionDenied
        )));
        assert!(is_server_truncate_refusal(&status(StatusCode::Failure)));
        assert!(!is_server_truncate_refusal(&status(
            StatusCode::ConnectionLost
        )));
        assert!(!is_server_truncate_refusal(&status(
            StatusCode::NoConnection
        )));
        assert!(!is_server_truncate_refusal(&SftpErr::Timeout));
        assert!(!is_server_truncate_refusal(&SftpErr::IO("reset".into())));
    }
}
