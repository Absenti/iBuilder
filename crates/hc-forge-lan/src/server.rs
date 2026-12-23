//! The Range server: `std::net::TcpListener` on `0.0.0.0`, one thread per connection.
//!
//! Each connection must start with `HELLO`; the server answers `HELLO_ACK`, then serves `LIST` and
//! `GET` until the peer closes. A `GET` is answered with `DATA` frames of at most 256 KiB and a
//! final `END` carrying the byte count and the whole-file SHA-256. `offset`/`length` make every
//! request a Range request, so a client resumes after a cut by asking for the bytes it is missing.
//!
//! Malformed framing (bad magic, bad CRC, unknown kind, version != 1, payload > 1 MiB) closes the
//! connection **without** an `ERROR` frame: the stream cannot be trusted to be frame-aligned. A
//! well-formed request naming an unknown game, or a range past EOF, gets an `ERROR` frame.

use std::io::{Read, Seek, SeekFrom};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::catalog::Catalog;
use crate::error::{Error, Result};
use crate::proto::{
    CAP_RANGE, CAP_RESUME, CAP_SHA256, CAPS, ERR_BAD_REQUEST, ERR_INTERNAL, ERR_NOT_FOUND,
    ERR_RANGE, End, ErrorMessage, Frame, GetRequest, Hello, Kind, ListReply, MAX_DATA_BYTES,
};

/// Default read timeout for one peer: a stalled client is dropped after 30 s.
pub const DEFAULT_READ_TIMEOUT: Duration = Duration::from_secs(30);
/// Default write timeout: a client that stops draining a transfer is dropped after 60 s.
pub const DEFAULT_WRITE_TIMEOUT: Duration = Duration::from_secs(60);
/// One `GET` can ask for at most 64 MiB; the client asks for 4 MiB chunks.
pub const DEFAULT_MAX_RANGE: u64 = 64 * 1024 * 1024;
/// Default cap on simultaneous peer handler threads so a LAN client cannot exhaust OS threads.
pub const DEFAULT_MAX_CONNECTIONS: usize = 16;

#[derive(Debug, Clone)]
pub struct ServerOptions {
    pub server_name: String,
    pub server_version: String,
    pub read_timeout: Duration,
    pub write_timeout: Duration,
    pub max_range: u64,
    pub max_connections: usize,
    /// Print one line per connection / protocol error on stderr. Off in tests and embedded use.
    pub verbose: bool,
}

impl Default for ServerOptions {
    fn default() -> Self {
        ServerOptions {
            server_name: default_server_name(),
            server_version: env!("CARGO_PKG_VERSION").to_string(),
            read_timeout: DEFAULT_READ_TIMEOUT,
            write_timeout: DEFAULT_WRITE_TIMEOUT,
            max_range: DEFAULT_MAX_RANGE,
            max_connections: DEFAULT_MAX_CONNECTIONS,
            verbose: false,
        }
    }
}

fn default_server_name() -> String {
    std::env::var("HYPERFORGE_NAME")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "hyperforge".to_string())
}

/// A bound server, not yet accepting. [`Server::bind`] uses `0.0.0.0:0` (ephemeral port).
#[derive(Debug)]
pub struct Server {
    listener: TcpListener,
    catalog: Arc<Catalog>,
    addr: SocketAddr,
    opts: ServerOptions,
}

impl Server {
    /// Scans `root` and binds `0.0.0.0:0`.
    pub fn bind(root: impl AsRef<Path>) -> Result<Server> {
        Server::bind_with(root, SocketAddr::from(([0, 0, 0, 0], 0)))
    }

    /// Scans `root` and binds `addr` (the test uses `127.0.0.1:0`; production uses `0.0.0.0:0`).
    pub fn bind_with(root: impl AsRef<Path>, addr: SocketAddr) -> Result<Server> {
        Self::bind_with_options(root, addr, ServerOptions::default())
    }

    pub fn bind_with_options(
        root: impl AsRef<Path>,
        addr: SocketAddr,
        opts: ServerOptions,
    ) -> Result<Server> {
        let catalog = Arc::new(Catalog::load(root)?);
        let listener = TcpListener::bind(addr)?;
        let addr = listener.local_addr()?;
        Ok(Server {
            listener,
            catalog,
            addr,
            opts,
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn catalog(&self) -> &Catalog {
        &self.catalog
    }

    /// Accepts until the process dies.
    pub fn serve(self) -> Result<()> {
        let never = Arc::new(AtomicBool::new(false));
        self.serve_with_shutdown(never)
    }

    /// Accepts until `shutdown` is set (checked every 15 ms). In-flight connections finish or hit
    /// their own timeout.
    pub fn serve_with_shutdown(self, shutdown: Arc<AtomicBool>) -> Result<()> {
        run(self.listener, self.catalog, self.opts, shutdown)
    }

    /// Accepts on a background thread; the returned handle stops it deterministically.
    pub fn spawn(self) -> Result<ServerHandle> {
        let addr = self.addr;
        let shutdown = Arc::new(AtomicBool::new(false));
        let flag = shutdown.clone();
        let thread = thread::Builder::new()
            .name(format!("hyperforge-server-{addr}"))
            .spawn(move || run(self.listener, self.catalog, self.opts, flag))?;
        Ok(ServerHandle {
            addr,
            shutdown,
            thread: Some(thread),
        })
    }
}

#[derive(Debug)]
pub struct ServerHandle {
    addr: SocketAddr,
    shutdown: Arc<AtomicBool>,
    thread: Option<JoinHandle<Result<()>>>,
}

impl ServerHandle {
    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn shutdown(&self) {
        self.shutdown.store(true, Ordering::SeqCst);
    }

    /// Stops accepting and waits for the accept loop (in-flight connections are detached).
    pub fn join(mut self) -> Result<()> {
        self.shutdown();
        match self.thread.take() {
            Some(t) => t
                .join()
                .unwrap_or_else(|_| Err(Error::Protocol("server thread panicked".into()))),
            None => Ok(()),
        }
    }
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
        self.shutdown();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

pub(crate) struct ConnectionSlot {
    active: Arc<AtomicUsize>,
}

impl Drop for ConnectionSlot {
    fn drop(&mut self) {
        self.active.fetch_sub(1, Ordering::AcqRel);
    }
}

pub(crate) fn try_acquire_slot(active: &Arc<AtomicUsize>, limit: usize) -> Option<ConnectionSlot> {
    if limit == 0 {
        return None;
    }
    let mut cur = active.load(Ordering::Acquire);
    loop {
        if cur >= limit {
            return None;
        }
        match active.compare_exchange_weak(cur, cur + 1, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => {
                return Some(ConnectionSlot {
                    active: Arc::clone(active),
                });
            }
            Err(next) => cur = next,
        }
    }
}

/// How an accept loop should react to a non-`WouldBlock` `TcpListener::accept` error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AcceptErrorAction {
    /// Per-peer or signal error (`Interrupted`, `ConnectionAborted`, `ConnectionReset`, `TimedOut`).
    Continue,
    /// Transient resource exhaustion (`OutOfMemory`, `EMFILE`, `ENFILE`, `ENOBUFS`, `ENOMEM`).
    Backoff,
    /// Fatal listener error (e.g. `EBADF`, `EINVAL`).
    Fatal,
}

pub(crate) fn classify_accept_error(e: &std::io::Error) -> AcceptErrorAction {
    use std::io::ErrorKind;
    match e.kind() {
        ErrorKind::Interrupted
        | ErrorKind::ConnectionAborted
        | ErrorKind::ConnectionReset
        | ErrorKind::TimedOut => AcceptErrorAction::Continue,
        ErrorKind::OutOfMemory => AcceptErrorAction::Backoff,
        _ => {
            #[cfg(unix)]
            if let Some(code) = e.raw_os_error() {
                const ENOMEM: i32 = 12;
                const ENFILE: i32 = 23;
                const EMFILE: i32 = 24;
                #[cfg(target_os = "linux")]
                const ENOBUFS: i32 = 105;
                #[cfg(not(target_os = "linux"))]
                const ENOBUFS: i32 = 55;
                if matches!(code, ENOMEM | ENFILE | EMFILE | ENOBUFS) {
                    return AcceptErrorAction::Backoff;
                }
            }
            AcceptErrorAction::Fatal
        }
    }
}

fn run(
    listener: TcpListener,
    catalog: Arc<Catalog>,
    opts: ServerOptions,
    shutdown: Arc<AtomicBool>,
) -> Result<()> {
    listener.set_nonblocking(true)?;
    let active = Arc::new(AtomicUsize::new(0));
    loop {
        if shutdown.load(Ordering::SeqCst) {
            return Ok(());
        }
        match listener.accept() {
            Ok((stream, peer)) => {
                let Some(slot) = try_acquire_slot(&active, opts.max_connections) else {
                    if opts.verbose {
                        eprintln!(
                            "hyperforge: {peer}: connection refused (limit {} reached)",
                            opts.max_connections
                        );
                    }
                    close(&stream);
                    continue;
                };
                let catalog = Arc::clone(&catalog);
                let conn_opts = opts.clone();
                if let Err(e) = thread::Builder::new()
                    .name(format!("hyperforge-conn-{peer}"))
                    .spawn(move || {
                        let _slot = slot;
                        if let Err(e) = handle_connection(stream, &catalog, &conn_opts)
                            && conn_opts.verbose
                        {
                            eprintln!("hyperforge: {peer}: {e}");
                        }
                    })
                {
                    if opts.verbose {
                        eprintln!("hyperforge: {peer}: failed to spawn handler thread: {e}");
                    }
                    thread::sleep(Duration::from_millis(50));
                    continue;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(15));
            }
            Err(e) => match classify_accept_error(&e) {
                AcceptErrorAction::Continue => {
                    if opts.verbose {
                        eprintln!("hyperforge: transient accept error: {e}");
                    }
                }
                AcceptErrorAction::Backoff => {
                    if opts.verbose {
                        eprintln!("hyperforge: accept resource pressure: {e}");
                    }
                    thread::sleep(Duration::from_millis(50));
                }
                AcceptErrorAction::Fatal => {
                    if opts.verbose {
                        eprintln!("hyperforge: fatal accept error: {e}");
                    }
                    return Err(Error::Io(e));
                }
            },
        }
    }
}

/// Serves one accepted connection. Public so a test can drive a single connection without an
/// accept loop.
pub fn handle_connection(
    mut stream: TcpStream,
    catalog: &Catalog,
    opts: &ServerOptions,
) -> Result<()> {
    // macOS/BSD `accept()` inherits the listener's O_NONBLOCK; the handler needs blocking reads
    // with explicit timeouts, not an instant EAGAIN.
    stream.set_nonblocking(false)?;
    stream.set_nodelay(true).ok();
    stream.set_read_timeout(Some(opts.read_timeout))?;
    stream.set_write_timeout(Some(opts.write_timeout))?;

    let first = match read_frame_with_deadline(&mut stream, opts.read_timeout) {
        Ok(f) => f,
        Err(e) => {
            close(&stream);
            return Err(e);
        }
    };
    if first.kind != Kind::Hello {
        let _ =
            Frame::error(ERR_BAD_REQUEST, "the first frame must be HELLO")?.write_to(&mut stream);
        close(&stream);
        return Err(Error::Protocol(format!(
            "first frame was {} not HELLO",
            first.kind.as_str()
        )));
    }
    let hello = match Hello::decode(&first.payload) {
        Ok(h) => h,
        Err(e) => {
            close(&stream);
            return Err(e);
        }
    };
    if opts.verbose {
        eprintln!(
            "hyperforge: HELLO from {:?} v{} caps={:#x}",
            hello.name, hello.version, hello.caps
        );
    }
    let ack_caps = CAPS & (CAP_RANGE | CAP_SHA256 | CAP_RESUME);
    let ack = Hello {
        name: opts.server_name.clone(),
        version: opts.server_version.clone(),
        caps: ack_caps,
    };
    Frame::hello_ack(&ack)?.write_to(&mut stream)?;

    loop {
        let frame = match read_frame_with_deadline(&mut stream, opts.read_timeout) {
            Ok(f) => f,
            Err(Error::Closed) => return Ok(()),
            Err(e) => {
                close(&stream);
                return Err(e);
            }
        };
        match frame.kind {
            Kind::List => {
                let reply = ListReply {
                    games: catalog.games().to_vec(),
                };
                Frame::list_reply(&reply)?.write_to(&mut stream)?;
            }
            Kind::Get => {
                let req = match GetRequest::decode(&frame.payload) {
                    Ok(r) => r,
                    Err(e) => {
                        send_error(&mut stream, ERR_BAD_REQUEST, &e.to_string())?;
                        continue;
                    }
                };
                if let Err(e) = serve_get(&mut stream, catalog, opts, &req) {
                    match e {
                        Error::Io(_) | Error::Closed => return Err(e),
                        _ => {
                            // Already reported to the client when possible; keep the session.
                            if opts.verbose {
                                eprintln!("hyperforge: GET {:?}: {e}", req.title_id);
                            }
                        }
                    }
                }
            }
            Kind::Error => {
                let msg = ErrorMessage::decode(&frame.payload).unwrap_or(ErrorMessage::new(0, ""));
                return Err(Error::Protocol(format!(
                    "client sent ERROR {}: {}",
                    msg.code, msg.message
                )));
            }
            other => {
                send_error(
                    &mut stream,
                    ERR_BAD_REQUEST,
                    &format!("{} is not valid after HELLO", other.as_str()),
                )?;
                close(&stream);
                return Err(Error::Protocol(format!(
                    "unexpected client frame {}",
                    other.as_str()
                )));
            }
        }
    }
}

fn serve_get(
    stream: &mut TcpStream,
    catalog: &Catalog,
    opts: &ServerOptions,
    req: &GetRequest,
) -> Result<()> {
    let (mut file, entry) = match catalog.open_payload(&req.title_id) {
        Ok(v) => v,
        Err(e @ Error::NotFound(_)) | Err(e @ Error::UnsafePath(_)) => {
            send_error(stream, ERR_NOT_FOUND, &e.to_string())?;
            return Err(e);
        }
        Err(e) => {
            send_error(stream, ERR_INTERNAL, &e.to_string())?;
            return Err(e);
        }
    };
    let size = entry.size;
    if req.offset > size {
        let e = Error::Protocol(format!("offset {} is past EOF {}", req.offset, size));
        send_error(stream, ERR_RANGE, &e.to_string())?;
        return Err(e);
    }
    let remaining = size - req.offset;
    let want = if req.length == 0 {
        remaining
    } else {
        req.length.min(remaining)
    };
    let want = want.min(opts.max_range);
    file.seek(SeekFrom::Start(req.offset))?;

    let mut sent = 0u64;
    let mut buf = vec![0u8; MAX_DATA_BYTES.min(want.max(1) as usize)];
    while sent < want {
        let n = (want - sent).min(buf.len() as u64) as usize;
        let read = file.read(&mut buf[..n])?;
        if read == 0 {
            break;
        }
        Frame::write_data(stream, req.offset + sent, &buf[..read])?;
        sent += read as u64;
    }
    let complete = req.offset + sent == size;
    let end = End {
        complete,
        eof: complete || sent < want,
        bytes: sent,
        total: size,
        sha256: entry.sha256,
    };
    Frame::end(&end)?.write_to(stream)?;
    Ok(())
}

fn send_error(stream: &mut TcpStream, code: u16, msg: &str) -> Result<()> {
    Frame::error(code, msg)?.write_to(stream)
}

pub(crate) struct DeadlineReader<'a>(pub(crate) &'a mut TcpStream, pub(crate) std::time::Instant);

impl<'a> DeadlineReader<'a> {
    pub(crate) fn new(stream: &'a mut TcpStream, timeout: Duration) -> Self {
        Self(stream, std::time::Instant::now() + timeout)
    }
}

impl std::io::Read for DeadlineReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let now = std::time::Instant::now();
        if now >= self.1 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "frame read exceeded deadline",
            ));
        }
        let rem = self.1.duration_since(now);
        let _ = self.0.set_read_timeout(Some(rem));
        self.0.read(buf)
    }
}

impl std::io::Write for DeadlineReader<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}

fn read_frame_with_deadline(stream: &mut TcpStream, timeout: Duration) -> Result<Frame> {
    let mut reader = DeadlineReader::new(stream, timeout);
    Frame::read_from(&mut reader)
}

fn close(stream: &TcpStream) {
    let _ = stream.shutdown(Shutdown::Both);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::Data;
    use std::fs;

    #[test]
    fn server_options_masks_its_caps_to_what_it_implements() {
        assert_eq!(CAPS & (CAP_RANGE | CAP_SHA256 | CAP_RESUME), CAPS);
    }

    #[test]
    fn accept_error_classification_keeps_server_alive_on_transient_errors() {
        use std::io::{Error as IoError, ErrorKind};

        for kind in [
            ErrorKind::Interrupted,
            ErrorKind::ConnectionAborted,
            ErrorKind::ConnectionReset,
            ErrorKind::TimedOut,
        ] {
            assert_eq!(
                classify_accept_error(&IoError::new(kind, "transient")),
                AcceptErrorAction::Continue,
                "kind {kind:?} should continue"
            );
        }
        assert_eq!(
            classify_accept_error(&IoError::new(ErrorKind::OutOfMemory, "oom")),
            AcceptErrorAction::Backoff
        );
        #[cfg(unix)]
        {
            assert_eq!(
                classify_accept_error(&IoError::from_raw_os_error(24)), // EMFILE
                AcceptErrorAction::Backoff
            );
            assert_eq!(
                classify_accept_error(&IoError::from_raw_os_error(23)), // ENFILE
                AcceptErrorAction::Backoff
            );
        }
        assert_eq!(
            classify_accept_error(&IoError::new(ErrorKind::InvalidInput, "bad listener")),
            AcceptErrorAction::Fatal
        );
    }

    #[test]
    fn an_unknown_game_gets_an_error_frame_and_the_session_survives() {
        let root = std::env::temp_dir().join(format!("hc-forge-lan-srv-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("0100AAAAAAAAAAAA")).unwrap();
        fs::write(root.join("0100AAAAAAAAAAAA/game.tsv"), "name\tA\n").unwrap();
        fs::write(root.join("0100AAAAAAAAAAAA/framework"), b"abc").unwrap();
        let catalog = Catalog::load(&root).unwrap();
        let opts = ServerOptions {
            verbose: false,
            ..Default::default()
        };

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let cat = catalog;
        let o = opts;
        let t = thread::spawn(move || {
            let (s, _) = listener.accept().unwrap();
            handle_connection(s, &cat, &o)
        });
        let mut client = TcpStream::connect(addr).unwrap();
        Frame::hello(&Hello {
            name: "t".into(),
            version: "0".into(),
            caps: CAPS,
        })
        .unwrap()
        .write_to(&mut client)
        .unwrap();
        assert_eq!(Frame::read_from(&mut client).unwrap().kind, Kind::HelloAck);
        Frame::get(&GetRequest {
            title_id: "0100FFFFFFFFFFFF".into(),
            offset: 0,
            length: 0,
        })
        .unwrap()
        .write_to(&mut client)
        .unwrap();
        let f = Frame::read_from(&mut client).unwrap();
        assert_eq!(f.kind, Kind::Error);
        assert_eq!(
            ErrorMessage::decode(&f.payload).unwrap().code,
            ERR_NOT_FOUND
        );
        Frame::list().write_to(&mut client).unwrap();
        let f = Frame::read_from(&mut client).unwrap();
        assert_eq!(ListReply::decode(&f.payload).unwrap().games.len(), 1);
        drop(client);
        assert!(t.join().unwrap().is_ok());

        // an empty DATA payload is refused by the builder
        assert!(
            Data {
                offset: 0,
                bytes: vec![]
            }
            .encode()
            .is_err()
        );
        fs::remove_dir_all(&root).unwrap();
    }
}
