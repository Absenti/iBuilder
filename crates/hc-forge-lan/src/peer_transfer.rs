//! Direct paired iPhone -> iPad transfer over `IBFL0002` (SPAKE2 6-digit pairing + AES-256-GCM).
//!
//! Protocol boundary:
//! - `IBFL0001` (v1, unauthenticated) remains solely for the legacy Mac `hyperforge-server` source.
//! - `IBFL0002` (v2, paired) is mandatory for direct iPhone -> iPad transfer of a built game slot,
//!   its shader pack, and its saves. Neither `LIST_ITEMS` nor `GET_FILE` can be parsed or served
//!   before the SPAKE2 handshake + mutual key confirmation succeed.

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use sha2::{Digest, Sha256};

use crate::error::{Error, Result};
use crate::pake::{RecordType, SecureChannel, validate_pairing_code, write_raw_record};
use crate::proto::{MAX_DATA_BYTES, MAX_FRAME_PAYLOAD, MAX_LIST_ENTRIES, MAX_STRING};
use crate::server::{
    AcceptErrorAction, DEFAULT_MAX_CONNECTIONS, DeadlineReader, classify_accept_error,
    try_acquire_slot,
};

/// Artifact categories transferred from iPhone to iPad for a game.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ArtifactCategory {
    /// Built game slot (`Documents/slots/<TID>/...`: framework, extract, profile.tsv, stamp).
    BuiltGame = 1,
    /// Shader pack (`Documents/shaders/<profile>/<TID>/...`).
    ShaderPack = 2,
    /// Saves (`Documents/games/<TID>/save/...` or `Documents/Saves/<TID>/...`).
    Saves = 3,
}

impl ArtifactCategory {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::BuiltGame),
            2 => Some(Self::ShaderPack),
            3 => Some(Self::Saves),
            _ => None,
        }
    }

    pub fn dir_name(self) -> &'static str {
        match self {
            Self::BuiltGame => "slot",
            Self::ShaderPack => "shaders",
            Self::Saves => "saves",
        }
    }
}

/// One file offered by the iPhone peer server inside the authenticated session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerArtifact {
    pub category: ArtifactCategory,
    /// Safe relative POSIX path (`a/b/c`, never absolute, never `..`).
    pub rel_path: String,
    pub size: u64,
    pub sha256: [u8; 32],
}

/// Local folders on the iPhone that form a transferable game package.
#[derive(Debug, Clone)]
pub struct PeerGameSource {
    pub title_id: String,
    pub built_slot_dir: Option<PathBuf>,
    pub shader_pack_dir: Option<PathBuf>,
    pub saves_dir: Option<PathBuf>,
}

/// Summary of what the iPad received and verified.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerReceiveReport {
    pub title_id: String,
    pub files: usize,
    pub bytes: u64,
    pub session_fingerprint: [u8; 32],
}

#[derive(Debug, Clone)]
pub struct PeerServerOptions {
    pub read_timeout: Duration,
    pub write_timeout: Duration,
    /// Maximum failed pairing attempts before locking out the pairing session.
    pub max_failed_attempts: usize,
    /// Cap on simultaneous peer handler threads (same default as v1 server).
    pub max_connections: usize,
}

impl Default for PeerServerOptions {
    fn default() -> Self {
        Self {
            read_timeout: Duration::from_secs(30),
            write_timeout: Duration::from_secs(30),
            max_failed_attempts: 5,
            max_connections: DEFAULT_MAX_CONNECTIONS,
        }
    }
}

#[derive(Debug, Clone)]
pub struct PeerClientOptions {
    pub connect_timeout: Duration,
    pub read_timeout: Duration,
    pub write_timeout: Duration,
}

impl Default for PeerClientOptions {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(10),
            read_timeout: Duration::from_secs(30),
            write_timeout: Duration::from_secs(30),
        }
    }
}

// Inner encrypted message opcodes (never seen in plaintext on the wire).
const OP_LIST_REQ: u8 = 1;
const OP_LIST_RESP: u8 = 2;
const OP_GET_REQ: u8 = 3;
const OP_FILE_DATA: u8 = 4;
const OP_FILE_END: u8 = 5;
const OP_ERR: u8 = 6;

fn validate_rel_path(rel: &str) -> Result<PathBuf> {
    if rel.is_empty() || rel.len() > MAX_STRING || rel.contains('\0') || rel.contains('\\') {
        return Err(Error::UnsafePath(format!("invalid relative path: {rel:?}")));
    }
    let p = Path::new(rel);
    if p.is_absolute() {
        return Err(Error::UnsafePath(format!("absolute path refused: {rel:?}")));
    }
    let mut clean = PathBuf::new();
    for c in p.components() {
        match c {
            Component::Normal(seg) => clean.push(seg),
            _ => {
                return Err(Error::UnsafePath(format!(
                    "path traversal component refused: {rel:?}"
                )));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err(Error::UnsafePath("empty normalized path".into()));
    }
    Ok(clean)
}

fn sha256_path(path: &Path) -> Result<(u64, [u8; 32])> {
    let mut f = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    Ok((total, hasher.finalize().into()))
}

fn scan_category(
    cat: ArtifactCategory,
    root: &Path,
    out: &mut Vec<(PeerArtifact, PathBuf)>,
) -> Result<()> {
    if !root.exists() {
        return Ok(());
    }
    let canon_root = fs::canonicalize(root)?;
    let mut stack = vec![(canon_root.clone(), String::new())];
    while let Some((dir, prefix)) = stack.pop() {
        let mut entries: Vec<_> = fs::read_dir(&dir)?.collect::<std::io::Result<Vec<_>>>()?;
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let name = entry.file_name();
            let name_str = name
                .to_str()
                .ok_or_else(|| Error::UnsafePath("non-UTF8 file name".into()))?;
            if name_str.starts_with('.') {
                continue;
            }
            let path = entry.path();
            let meta = fs::symlink_metadata(&path)?;
            if meta.file_type().is_symlink() {
                continue;
            }
            let rel = if prefix.is_empty() {
                name_str.to_string()
            } else {
                format!("{prefix}/{name_str}")
            };
            if meta.is_dir() {
                stack.push((path, rel));
            } else if meta.is_file() {
                let canon_file = fs::canonicalize(&path)?;
                if !canon_file.starts_with(&canon_root) {
                    return Err(Error::UnsafePath(format!("symlink escape: {rel}")));
                }
                let (size, sha256) = sha256_path(&canon_file)?;
                out.push((
                    PeerArtifact {
                        category: cat,
                        rel_path: rel,
                        size,
                        sha256,
                    },
                    canon_file,
                ));
            }
        }
    }
    Ok(())
}

#[derive(Debug)]
struct IndexedSource {
    title_id: String,
    files: Vec<(PeerArtifact, PathBuf)>,
}

impl IndexedSource {
    fn scan(src: &PeerGameSource) -> Result<Self> {
        let mut files = Vec::new();
        if let Some(d) = &src.built_slot_dir {
            scan_category(ArtifactCategory::BuiltGame, d, &mut files)?;
        }
        if let Some(d) = &src.shader_pack_dir {
            scan_category(ArtifactCategory::ShaderPack, d, &mut files)?;
        }
        if let Some(d) = &src.saves_dir {
            scan_category(ArtifactCategory::Saves, d, &mut files)?;
        }
        if files.len() > MAX_LIST_ENTRIES {
            return Err(Error::Protocol(format!(
                "too many files to transfer ({} > {MAX_LIST_ENTRIES})",
                files.len()
            )));
        }
        Ok(Self {
            title_id: src.title_id.clone(),
            files,
        })
    }

    fn find(&self, cat: ArtifactCategory, rel_path: &str) -> Option<(&PeerArtifact, &Path)> {
        self.files
            .iter()
            .find(|(a, _)| a.category == cat && a.rel_path == rel_path)
            .map(|(a, p)| (a, p.as_path()))
    }
}

fn put_str(out: &mut Vec<u8>, s: &str) -> Result<()> {
    if s.len() > MAX_STRING {
        return Err(Error::Protocol("string exceeds MAX_STRING".into()));
    }
    out.extend_from_slice(&(s.len() as u16).to_le_bytes());
    out.extend_from_slice(s.as_bytes());
    Ok(())
}

fn take_u8(buf: &mut &[u8]) -> Result<u8> {
    if buf.is_empty() {
        return Err(Error::Protocol("truncated u8".into()));
    }
    let v = buf[0];
    *buf = &buf[1..];
    Ok(v)
}

fn take_u16(buf: &mut &[u8]) -> Result<u16> {
    if buf.len() < 2 {
        return Err(Error::Protocol("truncated u16".into()));
    }
    let v = u16::from_le_bytes(buf[0..2].try_into().unwrap());
    *buf = &buf[2..];
    Ok(v)
}

fn take_u32(buf: &mut &[u8]) -> Result<u32> {
    if buf.len() < 4 {
        return Err(Error::Protocol("truncated u32".into()));
    }
    let v = u32::from_le_bytes(buf[0..4].try_into().unwrap());
    *buf = &buf[4..];
    Ok(v)
}

fn take_u64(buf: &mut &[u8]) -> Result<u64> {
    if buf.len() < 8 {
        return Err(Error::Protocol("truncated u64".into()));
    }
    let v = u64::from_le_bytes(buf[0..8].try_into().unwrap());
    *buf = &buf[8..];
    Ok(v)
}

fn take_str(buf: &mut &[u8]) -> Result<String> {
    let n = take_u16(buf)? as usize;
    if n > MAX_STRING || buf.len() < n {
        return Err(Error::Protocol("truncated string".into()));
    }
    let s = std::str::from_utf8(&buf[..n])
        .map_err(|_| Error::Protocol("invalid UTF-8 string".into()))?
        .to_string();
    *buf = &buf[n..];
    Ok(s)
}

fn take_hash(buf: &mut &[u8]) -> Result<[u8; 32]> {
    if buf.len() < 32 {
        return Err(Error::Protocol("truncated sha256".into()));
    }
    let h: [u8; 32] = buf[0..32].try_into().unwrap();
    *buf = &buf[32..];
    Ok(h)
}

fn encode_list_response(src: &IndexedSource) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    out.push(OP_LIST_RESP);
    put_str(&mut out, &src.title_id)?;
    out.extend_from_slice(&(src.files.len() as u32).to_le_bytes());
    for (a, _) in &src.files {
        out.push(a.category as u8);
        put_str(&mut out, &a.rel_path)?;
        out.extend_from_slice(&a.size.to_le_bytes());
        out.extend_from_slice(&a.sha256);
    }
    // the list travels in ONE encrypted frame: past it, send_encrypted fails with FrameTooLarge and the
    // client only saw the connection drop; this error reaches it as an OP_ERR it can show
    if out.len() > MAX_FRAME_PAYLOAD {
        return Err(Error::Protocol(format!(
            "file list too large to send ({} files, {} bytes > {MAX_FRAME_PAYLOAD}): shorten paths or split the transfer",
            src.files.len(),
            out.len()
        )));
    }
    Ok(out)
}

fn decode_list_response(mut buf: &[u8]) -> Result<(String, Vec<PeerArtifact>)> {
    let op = take_u8(&mut buf)?;
    if op == OP_ERR {
        return Err(Error::Protocol(take_str(&mut buf)?));
    }
    if op != OP_LIST_RESP {
        return Err(Error::Protocol(format!("expected LIST_RESP, got {op}")));
    }
    let title_id = take_str(&mut buf)?;
    let count = take_u32(&mut buf)? as usize;
    if count > MAX_LIST_ENTRIES {
        return Err(Error::Protocol("LIST_RESP exceeds MAX_LIST_ENTRIES".into()));
    }
    let mut items = Vec::with_capacity(count);
    for _ in 0..count {
        let cat_raw = take_u8(&mut buf)?;
        let category = ArtifactCategory::from_u8(cat_raw)
            .ok_or_else(|| Error::Protocol(format!("unknown category {cat_raw}")))?;
        let rel_path = take_str(&mut buf)?;
        let _ = validate_rel_path(&rel_path)?;
        let size = take_u64(&mut buf)?;
        let sha256 = take_hash(&mut buf)?;
        items.push(PeerArtifact {
            category,
            rel_path,
            size,
            sha256,
        });
    }
    if !buf.is_empty() {
        return Err(Error::Protocol("trailing bytes in LIST_RESP".into()));
    }
    Ok((title_id, items))
}

fn encode_err(msg: &str) -> Vec<u8> {
    let trimmed = if msg.len() > MAX_STRING {
        &msg[..msg.floor_char_boundary(MAX_STRING)]
    } else {
        msg
    };
    let mut out = Vec::with_capacity(3 + trimmed.len());
    out.push(OP_ERR);
    out.extend_from_slice(&(trimmed.len() as u16).to_le_bytes());
    out.extend_from_slice(trimmed.as_bytes());
    out
}

/// Paired iPhone peer server (`IBFL0002`).
#[derive(Debug)]
pub struct PeerServer {
    listener: TcpListener,
    local_addr: SocketAddr,
    pairing_code: String,
    source: Arc<IndexedSource>,
    opts: PeerServerOptions,
}

#[derive(Debug)]
pub struct PeerServerHandle {
    local_addr: SocketAddr,
    shutdown: Arc<AtomicBool>,
    failed_attempts: Arc<AtomicUsize>,
    thread: Option<JoinHandle<()>>,
}

impl PeerServerHandle {
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn failed_attempts(&self) -> usize {
        self.failed_attempts.load(Ordering::Acquire)
    }

    pub fn stop(mut self) {
        self.shutdown.store(true, Ordering::Release);
        let _ = TcpStream::connect(self.local_addr);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for PeerServerHandle {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        let _ = TcpStream::connect(self.local_addr);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl PeerServer {
    pub fn bind(
        bind_addr: SocketAddr,
        pairing_code: String,
        source: &PeerGameSource,
        opts: PeerServerOptions,
    ) -> Result<Self> {
        validate_pairing_code(&pairing_code)?;
        let indexed = Arc::new(IndexedSource::scan(source)?);
        let listener = TcpListener::bind(bind_addr)?;
        let local_addr = listener.local_addr()?;
        Ok(Self {
            listener,
            local_addr,
            pairing_code,
            source: indexed,
            opts,
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn spawn(self) -> Result<PeerServerHandle> {
        let local_addr = self.local_addr;
        let shutdown = Arc::new(AtomicBool::new(false));
        let failed_attempts = Arc::new(AtomicUsize::new(0));
        let shutdown_bg = shutdown.clone();
        let failed_bg = failed_attempts.clone();
        self.listener.set_nonblocking(true)?;

        let handle = thread::Builder::new()
            .name(format!("ibfl0002-peer-{local_addr}"))
            .spawn(move || {
                let active = Arc::new(AtomicUsize::new(0));
                while !shutdown_bg.load(Ordering::Acquire) {
                    match self.listener.accept() {
                        Ok((stream, peer)) => {
                            if shutdown_bg.load(Ordering::Acquire) {
                                break;
                            }
                            let Some(slot) = try_acquire_slot(&active, self.opts.max_connections)
                            else {
                                let _ = stream.shutdown(Shutdown::Both);
                                continue;
                            };
                            let _ = stream.set_nonblocking(false);
                            let _ = stream.set_nodelay(true);
                            let _ = stream.set_read_timeout(Some(self.opts.read_timeout));
                            let _ = stream.set_write_timeout(Some(self.opts.write_timeout));
                            let code = self.pairing_code.clone();
                            let src = self.source.clone();
                            let opts = self.opts.clone();
                            let failed = failed_bg.clone();
                            if let Err(e) = thread::Builder::new()
                                .name(format!("ibfl0002-conn-{peer}"))
                                .spawn(move || {
                                    let _slot = slot;
                                    handle_peer_conn(stream, &code, &src, &opts, &failed);
                                })
                            {
                                eprintln!("ibfl0002: {peer}: failed to spawn handler thread: {e}");
                                thread::sleep(Duration::from_millis(50));
                                continue;
                            }
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(10));
                        }
                        Err(e) => match classify_accept_error(&e) {
                            AcceptErrorAction::Continue => {}
                            AcceptErrorAction::Backoff => {
                                eprintln!("ibfl0002: accept resource pressure: {e}");
                                thread::sleep(Duration::from_millis(50));
                            }
                            AcceptErrorAction::Fatal => {
                                eprintln!("ibfl0002: fatal accept error: {e}");
                                break;
                            }
                        },
                    }
                }
            })?;

        Ok(PeerServerHandle {
            local_addr,
            shutdown,
            failed_attempts,
            thread: Some(handle),
        })
    }
}

fn handle_peer_conn(
    mut stream: TcpStream,
    pairing_code: &str,
    src: &IndexedSource,
    opts: &PeerServerOptions,
    failed_attempts: &AtomicUsize,
) {
    // Only a well-formed ClientHello is a guess of the code: a connection that closes, times out or sends
    // garbage before it (a port scan, an idle socket) must not consume a pairing attempt.
    let Ok(hello) =
        SecureChannel::read_client_hello(&mut DeadlineReader::new(&mut stream, opts.read_timeout))
    else {
        return;
    };

    // The attempt is counted BEFORE the ServerHello (which tests the code) and given back only when the
    // handshake succeeds: parallel connections cannot hold more than `max_failed_attempts` guesses of the
    // code in flight (a check-then-count let every connection opened at once try its guess before the
    // first failure was counted).
    let reserved = failed_attempts.try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
        (n < opts.max_failed_attempts).then_some(n + 1)
    });
    if reserved.is_err() {
        let _ = write_raw_record(
            &mut stream,
            RecordType::HandshakeError,
            0,
            0,
            b"pairing locked out after too many failed attempts",
        );
        return;
    }

    let mut chan = match SecureChannel::finish_server_handshake(
        &mut DeadlineReader::new(&mut stream, opts.read_timeout),
        pairing_code,
        hello,
    ) {
        Ok(c) => {
            failed_attempts.fetch_sub(1, Ordering::AcqRel);
            c
        }
        // the reserved attempt stays counted: a failed guess
        Err(_) => return,
    };

    while let Ok(req) =
        chan.recv_encrypted(&mut DeadlineReader::new(&mut stream, opts.read_timeout))
    {
        if req.is_empty() {
            break;
        }
        let mut cursor = req.as_slice();
        let Ok(op) = take_u8(&mut cursor) else {
            break;
        };
        match op {
            OP_LIST_REQ => {
                if !cursor.is_empty() {
                    let _ = chan.send_encrypted(&mut stream, &encode_err("bad LIST_REQ"));
                    break;
                }
                match encode_list_response(src) {
                    Ok(resp) => {
                        if chan.send_encrypted(&mut stream, &resp).is_err() {
                            break;
                        }
                    }
                    Err(e) => {
                        let _ = chan.send_encrypted(&mut stream, &encode_err(&e.to_string()));
                        break;
                    }
                }
            }
            OP_GET_REQ => {
                let Ok(cat_raw) = take_u8(&mut cursor) else {
                    break;
                };
                let Some(cat) = ArtifactCategory::from_u8(cat_raw) else {
                    let _ = chan.send_encrypted(&mut stream, &encode_err("invalid category"));
                    break;
                };
                let Ok(rel_path) = take_str(&mut cursor) else {
                    break;
                };
                let Ok(offset) = take_u64(&mut cursor) else {
                    break;
                };
                let Ok(length) = take_u64(&mut cursor) else {
                    break;
                };
                if !cursor.is_empty() || validate_rel_path(&rel_path).is_err() {
                    let _ = chan.send_encrypted(&mut stream, &encode_err("unsafe path"));
                    break;
                }
                let Some((artifact, full_path)) = src.find(cat, &rel_path) else {
                    let _ = chan.send_encrypted(&mut stream, &encode_err("not found"));
                    continue;
                };
                if offset > artifact.size {
                    let _ = chan.send_encrypted(&mut stream, &encode_err("offset past EOF"));
                    continue;
                }
                let to_send = if length == 0 {
                    artifact.size - offset
                } else {
                    length.min(artifact.size - offset)
                };
                let Ok(mut f) = File::open(full_path) else {
                    let _ = chan.send_encrypted(&mut stream, &encode_err("cannot open file"));
                    continue;
                };
                if f.seek(SeekFrom::Start(offset)).is_err() {
                    let _ = chan.send_encrypted(&mut stream, &encode_err("seek failed"));
                    continue;
                }
                let mut rem = to_send;
                let mut buf = vec![0u8; MAX_DATA_BYTES];
                let mut ok = true;
                while rem > 0 {
                    let take = (rem as usize).min(MAX_DATA_BYTES);
                    let Ok(n) = f.read(&mut buf[..take]) else {
                        ok = false;
                        break;
                    };
                    if n == 0 {
                        ok = false;
                        break;
                    }
                    let mut frame = Vec::with_capacity(1 + n);
                    frame.push(OP_FILE_DATA);
                    frame.extend_from_slice(&buf[..n]);
                    if chan.send_encrypted(&mut stream, &frame).is_err() {
                        ok = false;
                        break;
                    }
                    rem -= n as u64;
                }
                if !ok {
                    break;
                }
                let mut end_msg = Vec::with_capacity(1 + 8 + 32);
                end_msg.push(OP_FILE_END);
                end_msg.extend_from_slice(&to_send.to_le_bytes());
                end_msg.extend_from_slice(&artifact.sha256);
                if chan.send_encrypted(&mut stream, &end_msg).is_err() {
                    break;
                }
            }
            _ => {
                let _ = chan.send_encrypted(&mut stream, &encode_err("unknown opcode"));
                break;
            }
        }
    }
}

/// Paired iPad peer client (`IBFL0002`).
#[derive(Debug)]
pub struct PeerClient {
    stream: TcpStream,
    channel: SecureChannel,
}

impl PeerClient {
    pub fn connect(addr: SocketAddr, pairing_code: &str, opts: PeerClientOptions) -> Result<Self> {
        let mut stream = TcpStream::connect_timeout(&addr, opts.connect_timeout)?;
        stream.set_nodelay(true)?;
        stream.set_read_timeout(Some(opts.read_timeout))?;
        stream.set_write_timeout(Some(opts.write_timeout))?;
        let channel = SecureChannel::handshake_client(&mut stream, pairing_code)?;
        Ok(Self { stream, channel })
    }

    pub fn session_fingerprint(&self) -> [u8; 32] {
        self.channel.session_fingerprint()
    }

    pub fn list_artifacts(&mut self) -> Result<(String, Vec<PeerArtifact>)> {
        self.channel
            .send_encrypted(&mut self.stream, &[OP_LIST_REQ])?;
        let resp = self.channel.recv_encrypted(&mut self.stream)?;
        decode_list_response(&resp)
    }

    /// Downloads every artifact (built slot, shader pack, saves) into `dest_root/<category>/<rel_path>`,
    /// verifying each file's SHA-256 and writing atomically via `.part` -> rename.
    pub fn receive_all(&mut self, dest_root: &Path) -> Result<PeerReceiveReport> {
        let (title_id, artifacts) = self.list_artifacts()?;
        fs::create_dir_all(dest_root)?;
        let mut total_bytes = 0u64;

        for art in &artifacts {
            let rel_clean = validate_rel_path(&art.rel_path)?;
            let target = dest_root.join(art.category.dir_name()).join(&rel_clean);
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            let part = target.with_file_name(format!(
                ".{}.part",
                target
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("file")
            ));

            let mut req = Vec::with_capacity(1 + 1 + 2 + art.rel_path.len() + 16);
            req.push(OP_GET_REQ);
            req.push(art.category as u8);
            put_str(&mut req, &art.rel_path)?;
            req.extend_from_slice(&0u64.to_le_bytes());
            req.extend_from_slice(&0u64.to_le_bytes());
            self.channel.send_encrypted(&mut self.stream, &req)?;

            // every failure (network cut, oversized or corrupt file, rename) removes the `.part`: an
            // aborted transfer leaves nothing behind
            let got = match self.receive_one(art, &part, &target) {
                Ok(got) => got,
                Err(e) => {
                    let _ = fs::remove_file(&part);
                    return Err(e);
                }
            };
            total_bytes += got;
        }

        Ok(PeerReceiveReport {
            title_id,
            files: artifacts.len(),
            bytes: total_bytes,
            session_fingerprint: self.channel.session_fingerprint(),
        })
    }

    /// Receives the OP_FILE_DATA stream of `art` into `part`, verifies it, renames it to `target` and
    /// returns its size. The caller removes `part` on any error.
    fn receive_one(&mut self, art: &PeerArtifact, part: &Path, target: &Path) -> Result<u64> {
        let mut f = File::create(part)?;
        let mut hasher = Sha256::new();
        let mut got = 0u64;
        loop {
            let msg = self.channel.recv_encrypted(&mut self.stream)?;
            if msg.is_empty() {
                return Err(Error::Protocol("empty encrypted message".into()));
            }
            match msg[0] {
                OP_FILE_DATA => {
                    let data = &msg[1..];
                    // a peer that sends more than the size it listed would fill the disk before the
                    // final length check: stop at the first byte past `art.size`
                    if exceeds_size_after(got, data.len(), art.size) {
                        return Err(Error::Protocol(format!(
                            "peer sent more than the {} bytes listed for {}",
                            art.size, art.rel_path
                        )));
                    }
                    f.write_all(data)?;
                    hasher.update(data);
                    got += data.len() as u64;
                }
                OP_FILE_END => {
                    let mut c = &msg[1..];
                    let announced_len = take_u64(&mut c)?;
                    let announced_hash = take_hash(&mut c)?;
                    if !c.is_empty() || announced_len != got || announced_len != art.size {
                        return Err(Error::Protocol("file length mismatch".into()));
                    }
                    let actual_hash: [u8; 32] = hasher.finalize().into();
                    if actual_hash != art.sha256 || actual_hash != announced_hash {
                        return Err(Error::Sha256Mismatch {
                            expected: art.sha256,
                            got: actual_hash,
                        });
                    }
                    break;
                }
                OP_ERR => {
                    let mut c = &msg[1..];
                    return Err(Error::Protocol(take_str(&mut c)?));
                }
                other => {
                    return Err(Error::Protocol(format!("unexpected opcode {other}")));
                }
            }
        }
        f.sync_all()?;
        drop(f);
        fs::rename(part, target)?;
        Ok(got)
    }
}

/// True when `chunk` more bytes after `got` would go past the listed `size`.
fn exceeds_size_after(got: u64, chunk: usize, size: u64) -> bool {
    got.checked_add(chunk as u64)
        .is_none_or(|total| total > size)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_err_truncates_on_utf8_boundary() {
        let mut msg = "a".repeat(MAX_STRING - 1);
        msg.push('é');
        msg.push_str(" suite");
        let encoded = encode_err(&msg);
        assert_eq!(encoded[0], OP_ERR);
        let len = u16::from_le_bytes([encoded[1], encoded[2]]) as usize;
        assert_eq!(len, MAX_STRING - 1);
        let decoded = std::str::from_utf8(&encoded[3..]).expect("valid UTF-8");
        assert_eq!(decoded.len(), MAX_STRING - 1);
    }

    #[test]
    fn data_past_the_listed_size_is_refused() {
        assert!(!exceeds_size_after(0, 10, 10));
        assert!(exceeds_size_after(0, 11, 10));
        assert!(exceeds_size_after(10, 1, 10));
        assert!(exceeds_size_after(u64::MAX, 1, u64::MAX));
    }

    #[test]
    fn a_list_larger_than_one_frame_is_an_error_not_a_frame_too_large() {
        let long = "d".repeat(250);
        let files = (0..MAX_LIST_ENTRIES)
            .map(|i| {
                (
                    PeerArtifact {
                        category: ArtifactCategory::BuiltGame,
                        rel_path: format!("{long}/{i:05}"),
                        size: 1,
                        sha256: [0; 32],
                    },
                    PathBuf::new(),
                )
            })
            .collect();
        let src = IndexedSource {
            title_id: "0100CAFE00001000".into(),
            files,
        };
        let err =
            encode_list_response(&src).expect_err("a list past MAX_FRAME_PAYLOAD must be refused");
        assert!(err.to_string().contains("file list too large"), "{err}");
    }

    #[test]
    fn peer_server_enforces_max_connections_and_recovers_after_release() {
        let src = PeerGameSource {
            title_id: "0100CAFE00001000".into(),
            built_slot_dir: None,
            shader_pack_dir: None,
            saves_dir: None,
        };
        let opts = PeerServerOptions {
            read_timeout: Duration::from_secs(2),
            write_timeout: Duration::from_secs(2),
            max_connections: 1,
            ..Default::default()
        };
        let server =
            PeerServer::bind("127.0.0.1:0".parse().unwrap(), "123456".into(), &src, opts).unwrap();
        let addr = server.local_addr();
        let handle = server.spawn().unwrap();

        // Hold the only available connection slot open without sending ClientHello.
        let holder = TcpStream::connect(addr).unwrap();
        thread::sleep(Duration::from_millis(50));

        // A second peer must be closed immediately because the slot cap is 1.
        let mut rejected = TcpStream::connect(addr).unwrap();
        rejected
            .set_read_timeout(Some(Duration::from_millis(500)))
            .unwrap();
        let mut buf = [0u8; 1];
        let n = rejected.read(&mut buf).unwrap_or(0);
        assert_eq!(n, 0, "second connection should be closed when limit=1");
        drop(rejected);

        // Once the first connection closes, the slot is freed and a paired client succeeds.
        drop(holder);
        thread::sleep(Duration::from_millis(50));
        let mut client = PeerClient::connect(addr, "123456", PeerClientOptions::default()).unwrap();
        let (tid, list) = client.list_artifacts().unwrap();
        assert_eq!(tid, "0100CAFE00001000");
        assert!(list.is_empty());

        handle.stop();
    }

    #[test]
    fn slow_dripping_peer_hits_record_deadline_and_frees_slot() {
        use std::time::Instant;

        let src = PeerGameSource {
            title_id: "0100CAFE00001000".into(),
            built_slot_dir: None,
            shader_pack_dir: None,
            saves_dir: None,
        };
        let opts = PeerServerOptions {
            read_timeout: Duration::from_millis(160),
            write_timeout: Duration::from_secs(2),
            max_connections: 1,
            ..Default::default()
        };
        let server =
            PeerServer::bind("127.0.0.1:0".parse().unwrap(), "123456".into(), &src, opts).unwrap();
        let addr = server.local_addr();
        let handle = server.spawn().unwrap();

        // Phase 1: trickle a ClientHello header 1 byte every 35 ms (faster than SO_RCVTIMEO per
        // byte, slower than the 160 ms per-record deadline for a 72-byte hello).
        let mut drip = TcpStream::connect(addr).unwrap();
        drip.set_nodelay(true).unwrap();
        let hdr = crate::pake::encode_record_header(RecordType::PakeClientHello, 0, 0, 48);
        let t0 = Instant::now();
        let mut dropped = false;
        for &b in hdr.iter().chain(std::iter::repeat_n(&0u8, 48)) {
            if drip.write_all(&[b]).is_err() {
                dropped = true;
                break;
            }
            thread::sleep(Duration::from_millis(35));
            if t0.elapsed() > Duration::from_secs(2) {
                break;
            }
        }
        // Even if kernel send buffers absorbed the last byte before RST, a fresh client must be
        // able to acquire the single slot shortly after the 160 ms deadline.
        let mut connected = None;
        let wait_start = Instant::now();
        while wait_start.elapsed() < Duration::from_secs(2) {
            if let Ok(c) = PeerClient::connect(addr, "123456", PeerClientOptions::default()) {
                connected = Some(c);
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }
        let _ = dropped;
        let mut client = connected.expect("slot must be freed after slow-dripping ClientHello");
        drop(drip);

        // Phase 2: after pairing, trickle an encrypted request header 1 byte every 35 ms and check
        // that `recv_encrypted`'s per-record deadline also closes the session and frees the slot.
        let enc_hdr = crate::pake::encode_record_header(RecordType::EncryptedApp, 0, 0, 64);
        client.stream.set_nodelay(true).unwrap();
        let t1 = Instant::now();
        for &b in enc_hdr.iter().chain(std::iter::repeat_n(&0u8, 64)) {
            if client.stream.write_all(&[b]).is_err() {
                break;
            }
            thread::sleep(Duration::from_millis(35));
            if t1.elapsed() > Duration::from_secs(2) {
                break;
            }
        }
        assert!(
            t1.elapsed() < Duration::from_secs(2),
            "slow-dripping encrypted request was not cut off: {:?}",
            t1.elapsed()
        );
        let mut recovered = None;
        let wait_start = Instant::now();
        while wait_start.elapsed() < Duration::from_secs(2) {
            if let Ok(c) = PeerClient::connect(addr, "123456", PeerClientOptions::default()) {
                recovered = Some(c);
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }
        let mut peer2 = recovered.expect("slot must be freed after slow-dripping encrypted record");
        let (tid, list) = peer2.list_artifacts().unwrap();
        assert_eq!(tid, "0100CAFE00001000");
        assert!(list.is_empty());

        handle.stop();
    }
}
