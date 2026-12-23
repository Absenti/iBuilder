//! The resumable client: `HELLO`, `LIST`, then `GET` ranges of 4 MiB.
//!
//! A download writes `<dest>/<TitleID>/<payload>.part`, appends only frames whose `DATA.offset`
//! equals the current part length, and renames the part to its final name only after the whole
//! file's SHA-256 matches the one `LIST` announced. A cut connection leaves a valid prefix on disk;
//! calling [`fetch_resumable`] (or `download` on a fresh [`Client`]) asks the server for the bytes
//! from that prefix, so no byte is downloaded twice.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::net::{Shutdown, SocketAddr, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use crate::catalog::sha256_file_with_cancel;
use crate::error::{Error, Result};
use crate::proto::{
    CAPS, CHUNK_SIZE, Data, End, ErrorMessage, Frame, GameEntry, GetRequest, Hello, Kind, ListReply,
};

pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
pub const DEFAULT_READ_TIMEOUT: Duration = Duration::from_secs(60);
pub const DEFAULT_WRITE_TIMEOUT: Duration = Duration::from_secs(60);
/// Upper bound on the chunk a caller may request (the server caps one `GET` at 64 MiB).
pub const MAX_CHUNK: u64 = 64 * 1024 * 1024;
/// How often a cancellable call looks at its cancel flag while it waits (name resolution, connect, a blocked read or write).
pub const CANCEL_POLL: Duration = Duration::from_millis(50);

#[derive(Debug, Clone)]
pub struct ClientOptions {
    pub connect_timeout: Duration,
    pub read_timeout: Duration,
    pub write_timeout: Duration,
    pub chunk_size: u64,
}

impl Default for ClientOptions {
    fn default() -> Self {
        ClientOptions {
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            read_timeout: DEFAULT_READ_TIMEOUT,
            write_timeout: DEFAULT_WRITE_TIMEOUT,
            chunk_size: CHUNK_SIZE,
        }
    }
}

#[derive(Debug)]
pub struct Client {
    stream: TcpStream,
    server: Hello,
    opts: ClientOptions,
}

#[derive(Debug, Clone)]
pub struct DownloadReport {
    pub title_id: String,
    pub path: PathBuf,
    pub size: u64,
    /// Bytes already on disk when this call started (the resume offset).
    pub resumed_from: u64,
    /// Bytes fetched over the network by this call.
    pub bytes_fetched: u64,
    /// `GET` rounds made by this call (each is one 4 MiB chunk by default).
    pub chunks: u32,
    pub sha256: Option<[u8; 32]>,
    pub verified: bool,
    /// The final file was already valid; nothing was fetched.
    pub already_present: bool,
    /// Connection attempts made by this call (`1` for a single [`Client::download`]).
    pub attempts: u32,
}

#[derive(Debug, Clone)]
pub struct VerifyReport {
    pub title_id: String,
    pub path: PathBuf,
    pub size: u64,
    /// Size announced by `LIST` (what the file must have).
    pub expected_size: u64,
    pub expected: Option<[u8; 32]>,
    pub actual: [u8; 32],
    pub ok: bool,
}

impl Client {
    pub fn connect(addr: &str) -> Result<Client> {
        Client::connect_with(addr, &ClientOptions::default())
    }

    /// Resolves `host:port`, tries each address with the connect timeout, sends `HELLO` and waits
    /// for `HELLO_ACK`.
    pub fn connect_with(addr: &str, opts: &ClientOptions) -> Result<Client> {
        let stream = open_stream(addr, opts)?;
        handshake(stream, opts)
    }

    /// [`connect_with`](Client::connect_with) that stops with [`Error::Cancelled`] within [`CANCEL_POLL`] of `cancel` being set, at any point: the name resolution and
    /// the TCP connect (up to `connect_timeout` per address) run on a helper thread this call stops waiting for (it ends by itself and closes what it opened), and the
    /// `HELLO` exchange (up to `read_timeout`) runs under a watcher that shuts the socket down. A failure that is not the cancel's doing (a refused connection, an
    /// unknown host, a server's ERROR) is reported as such.
    pub fn connect_with_cancel(
        addr: &str,
        opts: &ClientOptions,
        cancel: &AtomicBool,
    ) -> Result<Client> {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let (tx, rx) = mpsc::channel();
        let (a, o) = (addr.to_string(), opts.clone());
        thread::Builder::new()
            .name("hc-forge-lan-connect".into())
            .spawn(move || {
                // the receiver is gone when the caller cancelled: the stream is dropped (closed) here
                let _ = tx.send(open_stream(&a, &o));
            })?;
        let stream = loop {
            match rx.recv_timeout(CANCEL_POLL) {
                Ok(r) => break r.map_err(|e| settle(e, cancel))?,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if cancel.load(Ordering::Relaxed) {
                        return Err(Error::Cancelled);
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(Error::Protocol(format!(
                        "{addr}: the connect thread ended without an answer"
                    )));
                }
            }
        };
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let dup = stream.try_clone().ok();
        with_cancel_watch(dup, cancel, || handshake(stream, opts))
    }

    /// What the server announced in `HELLO_ACK`.
    pub fn server(&self) -> &Hello {
        &self.server
    }

    pub fn list(&mut self) -> Result<Vec<GameEntry>> {
        Frame::list().write_to(&mut self.stream)?;
        let f = self.expect_frame()?;
        match f.kind {
            Kind::ListReply => Ok(ListReply::decode(&f.payload)?.games),
            Kind::Error => Err(protocol_error(&f.payload)),
            other => Err(Error::Protocol(format!(
                "expected LIST_REPLY, got {}",
                other.as_str()
            ))),
        }
    }

    /// [`list`](Client::list) that stops with [`Error::Cancelled`] within [`CANCEL_POLL`] of `cancel` being set (a watcher shuts the socket down under the blocked read).
    pub fn list_with_cancel(&mut self, cancel: &AtomicBool) -> Result<Vec<GameEntry>> {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let dup = self.stream.try_clone().ok();
        with_cancel_watch(dup, cancel, || self.list())
    }

    /// `len` bytes of one game's payload from `offset` (fewer at the end of the file), in one `GET`: nothing is written and no hash is checked. For what a caller
    /// wants of the head of a file (a cover) without downloading it. `len` is capped at [`MAX_CHUNK`]; an offset past the end is the server's refusal.
    pub fn read_range(&mut self, title_id: &str, offset: u64, len: u64) -> Result<Vec<u8>> {
        if !is_title_id(title_id) {
            return Err(Error::Protocol(format!("invalid title id {title_id:?}")));
        }
        let len = len.min(MAX_CHUNK);
        if len == 0 {
            return Ok(Vec::new());
        }
        let req = GetRequest {
            title_id: title_id.to_string(),
            offset,
            length: len,
        };
        Frame::get(&req)?.write_to(&mut self.stream)?;
        let mut out: Vec<u8> = Vec::with_capacity(len.min(1 << 20) as usize);
        let mut frame_buf = Vec::new();
        loop {
            let kind = self.expect_frame_into(&mut frame_buf)?;
            match kind {
                Kind::Data => {
                    let d = Data::decode_ref(&frame_buf)?;
                    let expected = offset.checked_add(out.len() as u64);
                    if expected != Some(d.offset) {
                        return Err(Error::Protocol(format!(
                            "DATA at offset {} while the range is at {}",
                            d.offset,
                            expected
                                .map(|o| o.to_string())
                                .unwrap_or_else(|| "overflow".into())
                        )));
                    }
                    if exceeds_limit(out.len() as u64, d.bytes.len(), len) {
                        return Err(Error::Protocol("DATA past the range asked for".into()));
                    }
                    out.extend_from_slice(d.bytes);
                }
                Kind::End => {
                    let e = End::decode(&frame_buf)?;
                    if e.bytes != out.len() as u64 {
                        return Err(Error::Protocol(format!(
                            "END reports {} bytes, received {}",
                            e.bytes,
                            out.len()
                        )));
                    }
                    return Ok(out);
                }
                Kind::Error => return Err(protocol_error(&frame_buf)),
                other => {
                    return Err(Error::Protocol(format!(
                        "expected DATA/END, got {}",
                        other.as_str()
                    )));
                }
            }
        }
    }

    /// [`read_range`](Client::read_range) that stops with [`Error::Cancelled`] within [`CANCEL_POLL`] of `cancel` being set, the `GET` written or not, a `DATA` frame
    /// half received or not (a watcher shuts the socket down under the blocked read or write, as for [`list_with_cancel`](Client::list_with_cancel)). A flag already
    /// set returns at once without a request. After a cancel the connection is closed: the client is spent. A failure that is not the cancel's doing (a server's ERROR,
    /// a range past the end) is reported as such.
    pub fn read_range_with_cancel(
        &mut self,
        title_id: &str,
        offset: u64,
        len: u64,
        cancel: &AtomicBool,
    ) -> Result<Vec<u8>> {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let dup = self.stream.try_clone().ok();
        with_cancel_watch(dup, cancel, || self.read_range(title_id, offset, len))
    }

    /// Downloads one game, resuming from any existing `.part`. Returns once the file is complete
    /// and (when `LIST` carried a hash) verified; on a cut connection the part stays for a later
    /// call.
    pub fn download(&mut self, title_id: &str, dest: &Path) -> Result<DownloadReport> {
        let never = AtomicBool::new(false);
        self.download_with_cancel(title_id, dest, &never)
    }

    /// Downloads one game, resuming from any existing `.part`, and stops cleanly when `cancel` becomes true: between chunks, inside a blocked read or write (a watcher
    /// shuts the socket down) and between the 1 MiB blocks of a hash (an existing file, a complete `.part`, the finished part). The `.part` stays for a later call.
    /// [`Error::Cancelled`] only for what the cancel caused; a real failure that came with it (a full disk, a hash mismatch, a file in the way) is reported as such.
    pub fn download_with_cancel(
        &mut self,
        title_id: &str,
        dest: &Path,
        cancel: &AtomicBool,
    ) -> Result<DownloadReport> {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let dup = self.stream.try_clone().ok();
        with_cancel_watch(dup, cancel, || {
            let games = self.list()?;
            let entry = games
                .iter()
                .find(|g| g.title_id.eq_ignore_ascii_case(title_id))
                .cloned()
                .ok_or_else(|| {
                    Error::NotFound(format!("game {title_id} on {}", self.server.name))
                })?;
            self.download_entry(&entry, dest, cancel)
        })
    }

    fn download_entry(
        &mut self,
        entry: &GameEntry,
        dest: &Path,
        cancel: &AtomicBool,
    ) -> Result<DownloadReport> {
        if !is_title_id(&entry.title_id) {
            return Err(Error::Protocol(format!(
                "server announced an invalid title id {:?}",
                entry.title_id
            )));
        }
        let base = Path::new(&entry.payload_name)
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| !n.is_empty() && *n != "." && *n != "..")
            .ok_or_else(|| Error::UnsafePath(format!("payload name {:?}", entry.payload_name)))?;
        let dir = dest.join(&entry.title_id);
        fs::create_dir_all(&dir)?;
        let final_path = dir.join(base);
        let part_path = with_suffix(&final_path, ".part");

        if final_path.is_file() {
            let size = fs::metadata(&final_path)?.len();
            let sha = sha256_file_with_cancel(&final_path, cancel)?;
            if size == entry.size && sha_matches(entry.sha256, sha) {
                return Ok(DownloadReport {
                    title_id: entry.title_id.clone(),
                    path: final_path,
                    size,
                    resumed_from: size,
                    bytes_fetched: 0,
                    chunks: 0,
                    sha256: Some(sha),
                    verified: entry.sha256.is_some(),
                    already_present: true,
                    attempts: 1,
                });
            }
            return Err(Error::Protocol(format!(
                "{} exists with a different size/hash; move it away to download again",
                final_path.display()
            )));
        }

        let part_len = match fs::metadata(&part_path) {
            Ok(m) => Some(m.len()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(Error::Io(e)),
        };
        let mut resumed_from = part_len.unwrap_or(0);
        if resumed_from > entry.size {
            fs::OpenOptions::new()
                .write(true)
                .open(&part_path)?
                .set_len(0)?;
            resumed_from = 0;
        } else if part_len == Some(entry.size) {
            // A complete part from a previous run: verify it instead of trusting its length.
            let sha = sha256_file_with_cancel(&part_path, cancel)?;
            if sha_matches(entry.sha256, sha) {
                fs::rename(&part_path, &final_path)?;
                return Ok(DownloadReport {
                    title_id: entry.title_id.clone(),
                    path: final_path,
                    size: entry.size,
                    resumed_from,
                    bytes_fetched: 0,
                    chunks: 0,
                    sha256: Some(sha),
                    verified: entry.sha256.is_some(),
                    already_present: false,
                    attempts: 1,
                });
            }
            fs::OpenOptions::new()
                .write(true)
                .open(&part_path)?
                .set_len(0)?;
            resumed_from = 0;
        }

        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&part_path)?;
        let mut have = resumed_from;
        let mut fetched = 0u64;
        let mut chunks = 0u32;
        let mut frame_buf = Vec::new();
        while have < entry.size {
            if cancel.load(Ordering::Relaxed) {
                file.sync_all().ok();
                let _ = self.stream.shutdown(Shutdown::Both);
                return Err(Error::Cancelled);
            }
            let want = self.opts.chunk_size.min(entry.size - have);
            let req = GetRequest {
                title_id: entry.title_id.clone(),
                offset: have,
                length: want,
            };
            // a failure here keeps the prefix on disk; whether it was the cancel's doing is decided once, by `with_cancel_watch` (`settle`)
            if let Err(e) = Frame::get(&req)?.write_to(&mut self.stream) {
                file.sync_all().ok();
                return Err(e);
            }
            let mut range_got = 0u64;
            loop {
                let kind = match self.expect_frame_into(&mut frame_buf) {
                    Ok(k) => k,
                    Err(e) => {
                        file.sync_all().ok();
                        return Err(e);
                    }
                };
                match kind {
                    Kind::Data => {
                        let d = Data::decode_ref(&frame_buf)?;
                        if d.offset != have {
                            return Err(Error::Protocol(format!(
                                "DATA at offset {} while the file is at {}",
                                d.offset, have
                            )));
                        }
                        if exceeds_limit(have, d.bytes.len(), entry.size) {
                            return Err(Error::Protocol(
                                "DATA would write past the announced file size".into(),
                            ));
                        }
                        file.write_all(d.bytes)?;
                        have += d.bytes.len() as u64;
                        fetched += d.bytes.len() as u64;
                        range_got += d.bytes.len() as u64;
                        if cancel.load(Ordering::Relaxed) {
                            file.sync_all().ok();
                            let _ = self.stream.shutdown(Shutdown::Both);
                            return Err(Error::Cancelled);
                        }
                    }
                    Kind::End => {
                        let e = End::decode(&frame_buf)?;
                        if e.total != entry.size {
                            return Err(Error::Protocol(format!(
                                "server file size changed: LIST said {}, END says {}",
                                entry.size, e.total
                            )));
                        }
                        if e.bytes != range_got {
                            return Err(Error::Protocol(format!(
                                "END reports {} bytes, received {range_got}",
                                e.bytes
                            )));
                        }
                        break;
                    }
                    Kind::Error => return Err(protocol_error(&frame_buf)),
                    other => {
                        return Err(Error::Protocol(format!(
                            "expected DATA/END, got {}",
                            other.as_str()
                        )));
                    }
                }
            }
            chunks += 1;
            if range_got == 0 && have < entry.size {
                return Err(Error::Protocol("GET made no progress".into()));
            }
        }
        file.sync_all()?;
        drop(file);

        let sha = sha256_file_with_cancel(&part_path, cancel)?;
        if let Some(expected) = entry.sha256
            && sha != expected
        {
            fs::OpenOptions::new()
                .write(true)
                .open(&part_path)?
                .set_len(0)?;
            if resumed_from > 0 {
                // the part was the beginning of another version of the file: once more from the start (nothing is resumed then, so only once)
                return self.download_entry(entry, dest, cancel);
            }
            return Err(Error::Sha256Mismatch { expected, got: sha });
        }
        fs::rename(&part_path, &final_path)?;
        Ok(DownloadReport {
            title_id: entry.title_id.clone(),
            path: final_path,
            size: entry.size,
            resumed_from,
            bytes_fetched: fetched,
            chunks,
            sha256: Some(sha),
            verified: entry.sha256.is_some(),
            already_present: false,
            attempts: 1,
        })
    }

    /// Hashes `path` and compares it with the `LIST` entry (size and SHA-256). A mismatch is a
    /// report, not an error: the caller decides what to do with the file.
    pub fn verify(&mut self, title_id: &str, path: &Path) -> Result<VerifyReport> {
        self.verify_with_cancel(title_id, path, &AtomicBool::new(false))
    }

    /// [`verify`](Client::verify) that stops with [`Error::Cancelled`] when `cancel` is set: during `LIST` and between the blocks of the hash.
    pub fn verify_with_cancel(
        &mut self,
        title_id: &str,
        path: &Path,
        cancel: &AtomicBool,
    ) -> Result<VerifyReport> {
        let games = self.list_with_cancel(cancel)?;
        let entry = games
            .iter()
            .find(|g| g.title_id.eq_ignore_ascii_case(title_id))
            .ok_or_else(|| Error::NotFound(format!("game {title_id} on {}", self.server.name)))?;
        let size = fs::metadata(path)?.len();
        let actual = sha256_file_with_cancel(path, cancel)?;
        let ok = size == entry.size && sha_matches(entry.sha256, actual);
        Ok(VerifyReport {
            title_id: entry.title_id.clone(),
            path: path.to_path_buf(),
            size,
            expected_size: entry.size,
            expected: entry.sha256,
            actual,
            ok,
        })
    }

    fn expect_frame(&mut self) -> Result<Frame> {
        match Frame::read_from(&mut self.stream) {
            Ok(f) => Ok(f),
            Err(Error::Closed) => {
                let _ = self.stream.shutdown(Shutdown::Both);
                Err(Error::Closed)
            }
            Err(e) => {
                let _ = self.stream.shutdown(Shutdown::Both);
                Err(e)
            }
        }
    }

    fn expect_frame_into(&mut self, buf: &mut Vec<u8>) -> Result<Kind> {
        match Frame::read_into(&mut self.stream, buf) {
            Ok((kind, _)) => Ok(kind),
            Err(Error::Closed) => {
                let _ = self.stream.shutdown(Shutdown::Both);
                Err(Error::Closed)
            }
            Err(e) => {
                let _ = self.stream.shutdown(Shutdown::Both);
                Err(e)
            }
        }
    }
}

fn normalized(opts: &ClientOptions) -> ClientOptions {
    ClientOptions {
        chunk_size: if opts.chunk_size == 0 {
            CHUNK_SIZE
        } else {
            opts.chunk_size.min(MAX_CHUNK)
        },
        ..opts.clone()
    }
}

/// Resolves `addr` and opens a TCP connection to the first address that answers within `connect_timeout`, with the client's socket options.
fn open_stream(addr: &str, opts: &ClientOptions) -> Result<TcpStream> {
    let addrs: Vec<SocketAddr> = addr
        .to_socket_addrs()
        .map_err(|e| Error::Io(std::io::Error::new(e.kind(), format!("{addr}: {e}"))))?
        .collect();
    if addrs.is_empty() {
        return Err(Error::Protocol(format!("{addr}: no address")));
    }
    let mut last: Option<Error> = None;
    let mut stream = None;
    for a in &addrs {
        match TcpStream::connect_timeout(a, opts.connect_timeout) {
            Ok(s) => {
                stream = Some(s);
                break;
            }
            Err(e) => last = Some(Error::Io(e)),
        }
    }
    let stream = stream.ok_or_else(|| {
        last.unwrap_or_else(|| Error::Protocol(format!("{addr}: cannot connect")))
    })?;
    stream.set_nodelay(true).ok();
    stream.set_read_timeout(Some(opts.read_timeout))?;
    stream.set_write_timeout(Some(opts.write_timeout))?;
    Ok(stream)
}

/// `HELLO`, then the server's `HELLO_ACK`: the client on `stream`.
fn handshake(mut stream: TcpStream, opts: &ClientOptions) -> Result<Client> {
    let hello = Hello {
        name: format!("hyperforge-client-{}", std::process::id()),
        version: env!("CARGO_PKG_VERSION").to_string(),
        caps: CAPS,
    };
    Frame::hello(&hello)?.write_to(&mut stream)?;
    let ack = Frame::read_from(&mut stream)?;
    match ack.kind {
        Kind::HelloAck => {
            let server = Hello::decode(&ack.payload)?;
            Ok(Client {
                stream,
                server,
                opts: normalized(opts),
            })
        }
        Kind::Error => Err(protocol_error(&ack.payload)),
        other => Err(Error::Protocol(format!(
            "expected HELLO_ACK, got {}",
            other.as_str()
        ))),
    }
}

/// What a failure becomes once `cancel` may have been set: [`Error::Cancelled`] when the flag is set and the failure is the connection's (what shutting the socket
/// down produces, [`Error::is_transport`]); the failure itself otherwise (a full disk, a hash mismatch, a file in the way, a server's ERROR).
fn settle(e: Error, cancel: &AtomicBool) -> Error {
    if cancel.load(Ordering::Relaxed) && e.is_transport() {
        Error::Cancelled
    } else {
        e
    }
}

/// Runs `f` while a watcher thread shuts `sock` (a clone of the client's socket) down as soon as `cancel` is set, so a read or write blocked in `f` returns at once;
/// `f`'s error goes through [`settle`]. The watcher is stopped and joined however `f` ends, a panic included (a guard dropped on unwinding wakes it), so this never hangs.
fn with_cancel_watch<T>(
    sock: Option<TcpStream>,
    cancel: &AtomicBool,
    f: impl FnOnce() -> Result<T>,
) -> Result<T> {
    struct StopOnDrop<'a> {
        stop: &'a AtomicBool,
        watcher: Option<thread::Thread>,
    }
    impl Drop for StopOnDrop<'_> {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if let Some(t) = &self.watcher {
                t.unpark();
            }
        }
    }
    let stop = AtomicBool::new(false);
    thread::scope(|scope| {
        let watcher = sock.map(|sock| {
            let stop = &stop;
            scope
                .spawn(move || {
                    while !stop.load(Ordering::Relaxed) {
                        if cancel.load(Ordering::Relaxed) {
                            let _ = sock.shutdown(Shutdown::Both);
                            break;
                        }
                        thread::park_timeout(CANCEL_POLL);
                    }
                })
                .thread()
                .clone()
        });
        let _stop = StopOnDrop {
            stop: &stop,
            watcher,
        };
        f().map_err(|e| settle(e, cancel))
    })
}

/// Sleeps `d`, waking every [`CANCEL_POLL`] to look at `cancel`; true when it was set.
fn sleep_unless_cancelled(d: Duration, cancel: &AtomicBool) -> bool {
    let end = Instant::now() + d;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return true;
        }
        let now = Instant::now();
        if now >= end {
            return false;
        }
        thread::sleep(CANCEL_POLL.min(end - now));
    }
}

fn protocol_error(payload: &[u8]) -> Error {
    match ErrorMessage::decode(payload) {
        Ok(m) => Error::Protocol(format!("server error {}: {}", m.code, m.message)),
        Err(e) => e,
    }
}

fn sha_matches(expected: Option<[u8; 32]>, actual: [u8; 32]) -> bool {
    expected.is_none_or(|e| e == actual)
}

fn exceeds_limit(have: u64, chunk: usize, limit: u64) -> bool {
    have.checked_add(chunk as u64).is_none_or(|t| t > limit)
}

fn is_title_id(s: &str) -> bool {
    s.len() == 16 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_os_string();
    s.push(suffix);
    PathBuf::from(s)
}

/// One client per attempt, each reconnecting and resuming from the `.part`: the loop a CLI or the
/// iOS shell runs after a Wi-Fi cut. Retries only transport failures (never protocol errors).
pub fn fetch_resumable(
    addr: &str,
    title_id: &str,
    dest: &Path,
    opts: &ClientOptions,
    attempts: u32,
) -> Result<DownloadReport> {
    fetch_resumable_with_cancel(
        addr,
        title_id,
        dest,
        opts,
        attempts,
        &AtomicBool::new(false),
    )
}

/// [`fetch_resumable`] that stops with [`Error::Cancelled`] when `cancel` is set: during each connect ([`Client::connect_with_cancel`]), each download
/// ([`Client::download_with_cancel`]) and the pause between attempts. A cancel is never retried.
pub fn fetch_resumable_with_cancel(
    addr: &str,
    title_id: &str,
    dest: &Path,
    opts: &ClientOptions,
    attempts: u32,
    cancel: &AtomicBool,
) -> Result<DownloadReport> {
    let attempts = attempts.max(1);
    let mut last: Option<Error> = None;
    for attempt in 1..=attempts {
        match Client::connect_with_cancel(addr, opts, cancel) {
            Ok(mut client) => match client.download_with_cancel(title_id, dest, cancel) {
                Ok(mut r) => {
                    // `bytes_fetched` and `resumed_from` describe the successful attempt; earlier
                    // cuts left a valid prefix that this attempt resumed from.
                    r.attempts = attempt;
                    return Ok(r);
                }
                Err(e) if e.is_retryable() && attempt < attempts => last = Some(e),
                Err(e) => return Err(e),
            },
            Err(e) if e.is_retryable() && attempt < attempts => last = Some(e),
            Err(e) => return Err(e),
        }
        // The next attempt reconnects and resumes from whatever the `.part` kept.
        if sleep_unless_cancelled(Duration::from_millis(150), cancel) {
            return Err(Error::Cancelled);
        }
    }
    Err(last.unwrap_or_else(|| Error::Protocol("download failed".into())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn part_naming_appends_rather_than_replaces_the_extension() {
        let p = Path::new("/tmp/game.nsp");
        assert_eq!(with_suffix(p, ".part"), PathBuf::from("/tmp/game.nsp.part"));
    }

    #[test]
    fn chunk_size_is_normalized() {
        let o = normalized(&ClientOptions {
            chunk_size: 0,
            ..Default::default()
        });
        assert_eq!(o.chunk_size, CHUNK_SIZE);
        let o = normalized(&ClientOptions {
            chunk_size: u64::MAX,
            ..Default::default()
        });
        assert_eq!(o.chunk_size, MAX_CHUNK);
    }

    #[test]
    fn title_ids_are_checked() {
        assert!(is_title_id("0100AAAAAAAAAAAA"));
        assert!(is_title_id("0100aaaaaaaaaaaa"));
        assert!(!is_title_id("0100../AAAAAAAA"));
        assert!(!is_title_id("0100AAAAAAAAAAA"));
    }

    #[test]
    fn pre_cancelled_flag_aborts_before_connecting() {
        let cancel = std::sync::atomic::AtomicBool::new(true);
        // Connect is only needed when cancel is false; verify pre-set cancel returns Cancelled via download_with_cancel
        // by spawning a local listener that accepts one connection and closes.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let h = std::thread::spawn(move || {
            let _ = listener.accept();
        });
        let mut client = Client {
            stream: TcpStream::connect(addr).unwrap(),
            server: Hello {
                name: "test".into(),
                version: "1".into(),
                caps: 0,
            },
            opts: ClientOptions::default(),
        };
        let err = client
            .download_with_cancel("0100AAAAAAAAAAAA", Path::new("/tmp"), &cancel)
            .unwrap_err();
        assert!(matches!(err, Error::Cancelled));
        let _ = h.join();
    }

    #[test]
    fn cancel_during_stalled_read_aborts_promptly() {
        use std::io::Write;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            // Read LIST (Client was constructed directly without connect/HELLO), send LIST_REPLY, then stall on GET
            let _ = Frame::read_from(&mut s);
            let reply = ListReply {
                games: vec![GameEntry {
                    title_id: "0100AAAAAAAAAAAA".into(),
                    name: "test".into(),
                    version: "1.0.0".into(),
                    size: 1024,
                    sha256: None,
                    payload_name: "test.nsp".into(),
                }],
            };
            let _ = Frame::list_reply(&reply).unwrap().write_to(&mut s);
            let _ = s.flush();
            // Hold connection open until client shuts it down
            let mut buf = [0u8; 64];
            while let Ok(n) = std::io::Read::read(&mut s, &mut buf) {
                if n == 0 {
                    break;
                }
            }
        });

        let mut client = Client {
            stream: TcpStream::connect(addr).unwrap(),
            server: Hello {
                name: "test".into(),
                version: "1".into(),
                caps: 0,
            },
            opts: ClientOptions {
                read_timeout: Duration::from_secs(30),
                ..ClientOptions::default()
            },
        };
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let cancel_c = std::sync::Arc::clone(&cancel);
        let flipper = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(120));
            cancel_c.store(true, std::sync::atomic::Ordering::Relaxed);
        });
        let tmp = std::env::temp_dir().join(format!("lan-cancel-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&tmp);
        let t0 = std::time::Instant::now();
        let err = client
            .download_with_cancel("0100AAAAAAAAAAAA", &tmp, &cancel)
            .unwrap_err();
        let elapsed = t0.elapsed();
        let _ = std::fs::remove_dir_all(&tmp);
        let _ = flipper.join();
        let _ = server.join();
        assert!(
            matches!(err, Error::Cancelled),
            "expected Cancelled, got {err:?}"
        );
        assert!(
            elapsed < Duration::from_secs(2),
            "cancel took too long: {elapsed:?}"
        );
    }

    #[test]
    fn cancel_during_stalled_list_aborts_promptly() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut buf = [0u8; 64];
            while let Ok(n) = std::io::Read::read(&mut s, &mut buf) {
                if n == 0 {
                    break;
                }
            }
        });

        let mut client = Client {
            stream: TcpStream::connect(addr).unwrap(),
            server: Hello {
                name: "test".into(),
                version: "1".into(),
                caps: 0,
            },
            opts: ClientOptions {
                read_timeout: Duration::from_secs(30),
                ..ClientOptions::default()
            },
        };
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let cancel_c = std::sync::Arc::clone(&cancel);
        let flipper = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(120));
            cancel_c.store(true, std::sync::atomic::Ordering::Relaxed);
        });
        let tmp = std::env::temp_dir().join(format!("lan-cancel-list-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&tmp);
        let t0 = std::time::Instant::now();
        let err = client
            .download_with_cancel("0100AAAAAAAAAAAA", &tmp, &cancel)
            .unwrap_err();
        let elapsed = t0.elapsed();
        let _ = std::fs::remove_dir_all(&tmp);
        let _ = flipper.join();
        let _ = server.join();
        assert!(
            matches!(err, Error::Cancelled),
            "expected Cancelled, got {err:?}"
        );
        assert!(
            elapsed < Duration::from_secs(2),
            "cancel took too long: {elapsed:?}"
        );
    }

    /// A listener that accepts one connection and holds it, reading and answering nothing, until the client closes it.
    fn silent_server() -> (SocketAddr, thread::JoinHandle<()>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let h = thread::spawn(move || {
            if let Ok((mut s, _)) = listener.accept() {
                let mut buf = [0u8; 64];
                while let Ok(n) = std::io::Read::read(&mut s, &mut buf) {
                    if n == 0 {
                        break;
                    }
                }
            }
        });
        (addr, h)
    }

    fn flip_after(ms: u64) -> (std::sync::Arc<AtomicBool>, thread::JoinHandle<()>) {
        let cancel = std::sync::Arc::new(AtomicBool::new(false));
        let c = std::sync::Arc::clone(&cancel);
        let h = thread::spawn(move || {
            thread::sleep(Duration::from_millis(ms));
            c.store(true, Ordering::Relaxed);
        });
        (cancel, h)
    }

    #[test]
    fn connect_with_cancel_stops_a_hello_the_server_never_answers() {
        let (addr, server) = silent_server();
        let (cancel, flipper) = flip_after(120);
        let t0 = Instant::now();
        let err = Client::connect_with_cancel(
            &addr.to_string(),
            &ClientOptions {
                read_timeout: Duration::from_secs(30),
                ..ClientOptions::default()
            },
            &cancel,
        )
        .unwrap_err();
        let elapsed = t0.elapsed();
        let _ = flipper.join();
        let _ = server.join();
        assert!(
            matches!(err, Error::Cancelled),
            "expected Cancelled, got {err:?}"
        );
        assert!(
            elapsed < Duration::from_secs(2),
            "cancel took too long: {elapsed:?}"
        );
    }

    #[test]
    fn connect_with_cancel_keeps_a_real_failure_and_honours_a_flag_set_before() {
        // nothing listens there: the refusal is the answer, not a cancel
        let port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let never = AtomicBool::new(false);
        let err = Client::connect_with_cancel(
            &format!("127.0.0.1:{port}"),
            &ClientOptions::default(),
            &never,
        )
        .unwrap_err();
        assert!(!matches!(err, Error::Cancelled), "{err:?}");
        let set = AtomicBool::new(true);
        let err = Client::connect_with_cancel("127.0.0.1:1", &ClientOptions::default(), &set)
            .unwrap_err();
        assert!(matches!(err, Error::Cancelled), "{err:?}");
        let err = fetch_resumable_with_cancel(
            "127.0.0.1:1",
            "0100AAAAAAAAAAAA",
            Path::new("/nonexistent"),
            &ClientOptions::default(),
            3,
            &set,
        )
        .unwrap_err();
        assert!(matches!(err, Error::Cancelled), "{err:?}");
    }

    #[test]
    fn list_with_cancel_stops_a_stalled_list() {
        let (addr, server) = silent_server();
        let mut client = Client {
            stream: TcpStream::connect(addr).unwrap(),
            server: Hello {
                name: "test".into(),
                version: "1".into(),
                caps: 0,
            },
            opts: ClientOptions {
                read_timeout: Duration::from_secs(30),
                ..ClientOptions::default()
            },
        };
        let (cancel, flipper) = flip_after(120);
        let t0 = Instant::now();
        let err = client.list_with_cancel(&cancel).unwrap_err();
        let elapsed = t0.elapsed();
        let _ = flipper.join();
        drop(client);
        let _ = server.join();
        assert!(
            matches!(err, Error::Cancelled),
            "expected Cancelled, got {err:?}"
        );
        assert!(
            elapsed < Duration::from_secs(2),
            "cancel took too long: {elapsed:?}"
        );
    }

    #[test]
    fn read_range_with_cancel_stops_a_range_stalled_mid_response() {
        // the server answers the GET with the first DATA frame of the range, then stalls (the 30 s read timeout is not what ends the call)
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let f = Frame::read_from(&mut s).unwrap();
            assert_eq!(f.kind, Kind::Get);
            let req = GetRequest::decode(&f.payload).unwrap();
            Frame::data(req.offset, &[9u8; 1024])
                .unwrap()
                .write_to(&mut s)
                .unwrap();
            let mut buf = [0u8; 64];
            while let Ok(n) = std::io::Read::read(&mut s, &mut buf) {
                if n == 0 {
                    break;
                }
            }
        });
        let mut client = Client {
            stream: TcpStream::connect(addr).unwrap(),
            server: Hello {
                name: "test".into(),
                version: "1".into(),
                caps: 0,
            },
            opts: ClientOptions {
                read_timeout: Duration::from_secs(30),
                ..ClientOptions::default()
            },
        };
        client
            .stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let (cancel, flipper) = flip_after(150);
        let t0 = Instant::now();
        let err = client
            .read_range_with_cancel("0100AAAAAAAAAAAA", 0, 64 * 1024, &cancel)
            .unwrap_err();
        let elapsed = t0.elapsed();
        let _ = flipper.join();
        drop(client);
        let _ = server.join();
        assert!(
            matches!(err, Error::Cancelled),
            "expected Cancelled, got {err:?}"
        );
        assert!(
            elapsed < Duration::from_secs(2),
            "cancel took too long: {elapsed:?}"
        );
        // a flag already set: no request at all, and a real refusal stays one
        let (addr, server) = silent_server();
        let mut client = Client {
            stream: TcpStream::connect(addr).unwrap(),
            server: Hello {
                name: "test".into(),
                version: "1".into(),
                caps: 0,
            },
            opts: ClientOptions::default(),
        };
        let set = AtomicBool::new(true);
        assert!(matches!(
            client.read_range_with_cancel("0100AAAAAAAAAAAA", 0, 16, &set),
            Err(Error::Cancelled)
        ));
        let never = AtomicBool::new(false);
        assert!(matches!(
            client.read_range_with_cancel("not-a-title", 0, 16, &never),
            Err(Error::Protocol(_))
        ));
        drop(client);
        let _ = server.join();
    }

    #[test]
    fn only_the_cancels_own_transport_failures_become_cancelled() {
        let set = AtomicBool::new(true);
        let unset = AtomicBool::new(false);
        let io = |k: std::io::ErrorKind| Error::Io(std::io::Error::from(k));
        // what shutting the socket down produces
        for e in [
            Error::Closed,
            io(std::io::ErrorKind::BrokenPipe),
            io(std::io::ErrorKind::ConnectionReset),
            io(std::io::ErrorKind::ConnectionAborted),
            io(std::io::ErrorKind::NotConnected),
            io(std::io::ErrorKind::UnexpectedEof),
            io(std::io::ErrorKind::TimedOut),
            io(std::io::ErrorKind::Interrupted),
        ] {
            assert!(e.is_transport(), "{e:?}");
            assert!(matches!(settle(e, &set), Error::Cancelled));
        }
        assert!(matches!(settle(Error::Closed, &unset), Error::Closed));
        // real failures stay what they are, cancel or not
        for flag in [&set, &unset] {
            assert!(matches!(
                settle(io(std::io::ErrorKind::StorageFull), flag),
                Error::Io(ref e) if e.kind() == std::io::ErrorKind::StorageFull
            ));
            assert!(matches!(
                settle(
                    Error::Sha256Mismatch {
                        expected: [0; 32],
                        got: [1; 32]
                    },
                    flag
                ),
                Error::Sha256Mismatch { .. }
            ));
            assert!(matches!(
                settle(
                    Error::Protocol("x exists with a different size/hash".into()),
                    flag
                ),
                Error::Protocol(_)
            ));
            assert!(matches!(
                settle(Error::NotFound("g".into()), flag),
                Error::NotFound(_)
            ));
        }
        // through the watcher too
        let r: Result<()> = with_cancel_watch(None, &set, || {
            Err(Error::Sha256Mismatch {
                expected: [0; 32],
                got: [1; 32],
            })
        });
        assert!(matches!(r, Err(Error::Sha256Mismatch { .. })));
    }

    #[test]
    fn a_panic_under_the_watcher_does_not_hang() {
        let (addr, server) = silent_server();
        let stream = TcpStream::connect(addr).unwrap();
        let never = AtomicBool::new(false);
        let t0 = Instant::now();
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            with_cancel_watch(stream.try_clone().ok(), &never, || -> Result<()> {
                panic!("boom inside the download")
            })
        }));
        assert!(r.is_err(), "the panic goes through");
        assert!(t0.elapsed() < Duration::from_secs(2), "{:?}", t0.elapsed());
        drop(stream);
        let _ = server.join();
    }

    #[test]
    fn hashing_stops_on_cancel() {
        let dir = std::env::temp_dir().join(format!("lan-hash-cancel-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let f = dir.join("game.nsp");
        fs::write(&f, vec![7u8; 3 * 1024 * 1024]).unwrap();
        let set = AtomicBool::new(true);
        assert!(matches!(
            sha256_file_with_cancel(&f, &set),
            Err(Error::Cancelled)
        ));
        assert_eq!(
            sha256_file_with_cancel(&f, &AtomicBool::new(false)).unwrap(),
            crate::catalog::sha256_file(&f).unwrap()
        );
        // a download that finds the final file hashes it: a cancel there is a cancel, and the file is left alone
        let entry = GameEntry {
            title_id: "0100AAAAAAAAAAAA".into(),
            name: "t".into(),
            version: "1".into(),
            size: 3 * 1024 * 1024,
            sha256: None,
            payload_name: "game.nsp".into(),
        };
        let tid_dir = dir.join("0100AAAAAAAAAAAA");
        fs::create_dir_all(&tid_dir).unwrap();
        fs::copy(&f, tid_dir.join("game.nsp")).unwrap();
        let (addr, server) = silent_server();
        let mut client = Client {
            stream: TcpStream::connect(addr).unwrap(),
            server: Hello {
                name: "test".into(),
                version: "1".into(),
                caps: 0,
            },
            opts: ClientOptions::default(),
        };
        let err = client.download_entry(&entry, &dir, &set).unwrap_err();
        assert!(matches!(err, Error::Cancelled), "{err:?}");
        // a complete .part is hashed too
        fs::remove_file(tid_dir.join("game.nsp")).unwrap();
        fs::copy(&f, tid_dir.join("game.nsp.part")).unwrap();
        let err = client.download_entry(&entry, &dir, &set).unwrap_err();
        assert!(matches!(err, Error::Cancelled), "{err:?}");
        assert!(tid_dir.join("game.nsp.part").is_file(), "the part stays");
        drop(client);
        let _ = server.join();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn zero_byte_entry_does_not_fail_with_not_found_when_part_missing() {
        let dir = std::env::temp_dir().join(format!("lan-zero-byte-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let entry = GameEntry {
            title_id: "0100BBBBBBBBBBBB".into(),
            name: "empty".into(),
            version: "1".into(),
            size: 0,
            sha256: Some([
                0xe3, 0xb0, 0xc4, 0x42, 0x98, 0xfc, 0x1c, 0x14, 0x9a, 0xfb, 0xf4, 0xc8, 0x99, 0x6f,
                0xb9, 0x24, 0x27, 0xae, 0x41, 0xe4, 0x64, 0x9b, 0x93, 0x4c, 0xa4, 0x95, 0x99, 0x1b,
                0x78, 0x52, 0xb8, 0x55,
            ]),
            payload_name: "empty.nsp".into(),
        };
        let (addr, server) = silent_server();
        let mut client = Client {
            stream: TcpStream::connect(addr).unwrap(),
            server: Hello {
                name: "test".into(),
                version: "1".into(),
                caps: 0,
            },
            opts: ClientOptions::default(),
        };
        let report = client
            .download_entry(&entry, &dir, &AtomicBool::new(false))
            .unwrap();
        assert_eq!(report.size, 0);
        assert!(report.path.is_file());
        assert_eq!(fs::metadata(&report.path).unwrap().len(), 0);
        drop(client);
        let _ = server.join();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn checked_add_rejects_data_offset_and_size_overflow() {
        // Direct boundary check for `have + chunk > entry.size` at u64::MAX.
        assert!(!exceeds_limit(0, 10, 10));
        assert!(exceeds_limit(10, 1, 10));
        assert!(exceeds_limit(u64::MAX - 2, 4, u64::MAX));
        assert!(exceeds_limit(u64::MAX, 1, u64::MAX));

        // End-to-end check on `read_range`: offset near u64::MAX where `offset + out.len()` wraps.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let f = Frame::read_from(&mut s).unwrap();
            assert_eq!(f.kind, Kind::Get);
            let req = GetRequest::decode(&f.payload).unwrap();
            Frame::data(req.offset, &[1u8; 8])
                .unwrap()
                .write_to(&mut s)
                .unwrap();
            // Second DATA frame uses the wrapped u64 offset (req.offset.wrapping_add(8)).
            let _ = Frame::data(req.offset.wrapping_add(8), &[2u8; 4])
                .unwrap()
                .write_to(&mut s);
        });
        let mut client = Client {
            stream: TcpStream::connect(addr).unwrap(),
            server: Hello {
                name: "test".into(),
                version: "1".into(),
                caps: 0,
            },
            opts: ClientOptions::default(),
        };
        let err = client
            .read_range("0100AAAAAAAAAAAA", u64::MAX - 4, 16)
            .unwrap_err();
        assert!(
            matches!(err, Error::Protocol(ref m) if m.contains("overflow")),
            "expected protocol error on offset overflow, got {err:?}"
        );
        drop(client);
        let _ = server.join();
    }
}
