//! The download path against an in-process SSH + SFTP server (loopback, a temporary folder, no `sshd`) that can answer reads short, record every read it gets,
//! raise the client's cancel flag after N reads, and sit behind a latency proxy: file sizes around the chunk boundary, short replies (fixed and varying), a
//! cancel mid-transfer that leaves a valid prefix, a resume whose tail matches or does not, and that the reads are really pipelined (a window in flight, not
//! one round trip per chunk).
//!
//! `russh-sftp` answers requests one at a time and in order, so out-of-order replies cannot be produced by this server; the library pairs replies to requests
//! by id and consumes them FIFO (see `ReadState` in russh-sftp 4.0.0), which the varying-short-read matrix exercises (gaps re-requested after a short reply).

use std::collections::HashMap;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ibuilder_sftp::{Auth, DownloadStats, Error, Login, download, download_with_stats};
use russh::keys::{Algorithm, HashAlg, PrivateKey};
use russh::server::{self, Auth as SAuth, Msg, Server as _, Session};
use russh::{Channel, ChannelId};
use russh_sftp::protocol::{
    Attrs, Data, File, FileAttributes, Handle, Name, OpenFlags, Status, StatusCode, Version,
};

const USER: &str = "nas";
const PASSWORD: &str = "download test password";
/// What one SFTP read carries with the client's 256 KiB packet limit (packet header 13 bytes).
const CHUNK: usize = 256 * 1024 - 13;
const TAIL: usize = 64 * 1024;

#[derive(Clone, Copy, Debug)]
enum Cap {
    /// every reply as long as asked (up to the file's end)
    Full,
    /// every reply at most this long
    Fixed(u32),
    /// the reply at offset 0 is this long, every other as asked (a NAS that has just woken its disks)
    First(u32),
    /// a reply length that varies with the offset: short replies in the middle of a pipeline, not only at its first request
    Varying,
}

impl Cap {
    fn len(self, offset: u64, asked: u32) -> u32 {
        match self {
            Cap::Full => asked,
            Cap::Fixed(n) => asked.min(n),
            Cap::First(n) => asked.min(if offset == 0 { n } else { u32::MAX }),
            Cap::Varying => asked.min(4096 + (offset.wrapping_mul(7919) % 150_000) as u32),
        }
    }
}

#[derive(Clone)]
struct Knobs {
    cap: Cap,
    /// every (offset, asked length) received, in arrival order
    reads: Arc<Mutex<Vec<(u64, u32)>>>,
    /// raise this flag once this many reads were received
    cancel_after: Option<(usize, Arc<AtomicBool>)>,
}

#[derive(Clone)]
struct Srv {
    root: PathBuf,
    knobs: Knobs,
}

impl server::Server for Srv {
    type Handler = Sess;
    fn new_client(&mut self, _: Option<SocketAddr>) -> Sess {
        Sess {
            srv: self.clone(),
            channels: HashMap::new(),
        }
    }
}

struct Sess {
    srv: Srv,
    channels: HashMap<ChannelId, Channel<Msg>>,
}

impl server::Handler for Sess {
    type Error = russh::Error;
    async fn auth_password(&mut self, user: &str, password: &str) -> Result<SAuth, Self::Error> {
        if user == USER && password == PASSWORD {
            Ok(SAuth::Accept)
        } else {
            Ok(SAuth::Reject {
                proceed_with_methods: None,
                partial_success: false,
            })
        }
    }
    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: russh::server::ChannelOpenHandle,
        _s: &mut Session,
    ) -> Result<(), Self::Error> {
        self.channels.insert(channel.id(), channel);
        reply.accept().await;
        Ok(())
    }
    async fn subsystem_request(
        &mut self,
        id: ChannelId,
        name: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        if name == "sftp" {
            let channel = self.channels.remove(&id).expect("channel");
            session.channel_success(id)?;
            let sftp = Files {
                root: self.srv.root.clone(),
                knobs: self.srv.knobs.clone(),
            };
            tokio::spawn(async move { russh_sftp::server::run(channel.into_stream(), sftp).await });
        } else {
            session.channel_failure(id)?;
        }
        Ok(())
    }
}

struct Files {
    root: PathBuf,
    knobs: Knobs,
}

impl Files {
    fn real(&self, p: &str) -> PathBuf {
        self.root.join(p.trim_start_matches('/'))
    }
    fn attrs(path: &Path) -> Option<FileAttributes> {
        let md = fs::metadata(path).ok()?;
        let mut a = FileAttributes {
            size: Some(md.len()),
            ..Default::default()
        };
        if md.is_dir() {
            a.set_dir(true)
        } else {
            a.set_regular(true)
        }
        Some(a)
    }
}

fn ok(id: u32) -> Status {
    Status {
        id,
        status_code: StatusCode::Ok,
        error_message: String::new(),
        language_tag: "en-US".into(),
    }
}

impl russh_sftp::server::Handler for Files {
    type Error = StatusCode;
    fn unimplemented(&self) -> Self::Error {
        StatusCode::OpUnsupported
    }
    async fn init(&mut self, _v: u32, _e: HashMap<String, String>) -> Result<Version, Self::Error> {
        Ok(Version::new())
    }
    async fn realpath(&mut self, id: u32, path: String) -> Result<Name, Self::Error> {
        Ok(Name {
            id,
            files: vec![File::dummy(path)],
        })
    }
    async fn close(
        &mut self,
        id: u32,
        _h: russh_sftp::protocol::SftpHandle,
    ) -> Result<Status, Self::Error> {
        Ok(ok(id))
    }
    async fn stat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
        Self::attrs(&self.real(&path))
            .map(|attrs| Attrs { id, attrs })
            .ok_or(StatusCode::NoSuchFile)
    }
    async fn open(
        &mut self,
        id: u32,
        filename: String,
        _f: OpenFlags,
        _a: FileAttributes,
    ) -> Result<Handle, Self::Error> {
        if !self.real(&filename).is_file() {
            return Err(StatusCode::NoSuchFile);
        }
        Ok(Handle {
            id,
            handle: format!("f:{filename}").into(),
        })
    }
    async fn fstat(
        &mut self,
        id: u32,
        handle: russh_sftp::protocol::SftpHandle,
    ) -> Result<Attrs, Self::Error> {
        let h = String::from_utf8_lossy(handle.as_bytes()).into_owned();
        Self::attrs(&self.real(h.trim_start_matches("f:")))
            .map(|attrs| Attrs { id, attrs })
            .ok_or(StatusCode::NoSuchFile)
    }
    async fn read(
        &mut self,
        id: u32,
        handle: russh_sftp::protocol::SftpHandle,
        offset: u64,
        len: u32,
    ) -> Result<Data, Self::Error> {
        let seen = {
            let mut reads = self.knobs.reads.lock().unwrap();
            reads.push((offset, len));
            reads.len()
        };
        if let Some((n, flag)) = &self.knobs.cancel_after
            && seen >= *n
        {
            flag.store(true, Ordering::Relaxed);
        }
        let h = String::from_utf8_lossy(handle.as_bytes()).into_owned();
        let mut f = fs::File::open(self.real(h.trim_start_matches("f:")))
            .map_err(|_| StatusCode::NoSuchFile)?;
        f.seek(SeekFrom::Start(offset))
            .map_err(|_| StatusCode::Failure)?;
        let mut buf = vec![0u8; self.knobs.cap.len(offset, len) as usize];
        let n = f.read(&mut buf).map_err(|_| StatusCode::Failure)?;
        if n == 0 {
            return Err(StatusCode::Eof);
        }
        buf.truncate(n);
        Ok(Data { id, data: buf })
    }
}

struct Fixture {
    root: PathBuf,
    port: u16,
    fp: String,
    reads: Arc<Mutex<Vec<(u64, u32)>>>,
}

impl Fixture {
    fn new(tag: &str, cap: Cap, cancel_after: Option<(usize, Arc<AtomicBool>)>) -> Fixture {
        let root =
            std::env::temp_dir().join(format!("ibuilder-sftp-dl-{}-{tag}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();
        let fp = key.public_key().fingerprint(HashAlg::Sha256).to_string();
        let reads = Arc::new(Mutex::new(Vec::new()));
        let srv = Srv {
            root: root.clone(),
            knobs: Knobs {
                cap,
                reads: reads.clone(),
                cancel_after,
            },
        };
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
                let config = server::Config {
                    keys: vec![key],
                    auth_rejection_time: Duration::from_millis(5),
                    auth_rejection_time_initial: Some(Duration::from_millis(0)),
                    ..Default::default()
                };
                let mut srv = srv;
                let _ = srv.run_on_socket(Arc::new(config), &listener).await;
            });
        });
        Fixture {
            root,
            port: rx.recv().unwrap(),
            fp,
            reads,
        }
    }

    fn put(&self, name: &str, data: &[u8]) {
        fs::write(self.root.join(name), data).unwrap();
    }

    fn download(
        &self,
        port: u16,
        name: &str,
        part: &Path,
        cancel: &AtomicBool,
        first: &mut Option<u64>,
    ) -> Result<u64, Error> {
        let auth = Auth::password(PASSWORD);
        let login = Login {
            host: "127.0.0.1",
            port,
            user: USER,
            auth: &auth,
            pinned: &self.fp,
        };
        download(&login, name, part, cancel, &mut |d, _| {
            first.get_or_insert(d);
        })
    }

    fn get(&self, name: &str, part: &Path) -> (Result<u64, Error>, Option<u64>) {
        let mut first = None;
        let r = self.download(self.port, name, part, &AtomicBool::new(false), &mut first);
        (r, first)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn data(n: usize) -> Vec<u8> {
    (0..n as u32)
        .map(|i| (i.wrapping_mul(2246822519) >> 11) as u8)
        .collect()
}

#[test]
fn sizes_around_the_chunk_boundary_with_every_kind_of_reply() {
    let sizes = [
        0,
        1,
        CHUNK - 1,
        CHUNK,
        CHUNK + 1,
        2 * CHUNK,
        3 * CHUNK + 17,
        40 * CHUNK / 8,
    ];
    for cap in [Cap::Full, Cap::Fixed(70_000), Cap::Varying] {
        let fx = Fixture::new(&format!("sizes-{cap:?}").replace(['(', ')'], ""), cap, None);
        for &n in &sizes {
            let expected = data(n);
            fx.put("f.bin", &expected);
            let part = fx.root.join(format!("f-{n}.part"));
            let (r, first) = fx.get("f.bin", &part);
            assert_eq!(r.unwrap_or_else(|e| panic!("{cap:?} {n}: {e}")), n as u64);
            assert_eq!(first, Some(0));
            assert!(fs::read(&part).unwrap() == expected, "{cap:?} size {n}");
        }
    }
}

#[test]
fn a_cancel_mid_transfer_leaves_a_prefix_that_resumes() {
    for cap in [Cap::Full, Cap::Varying] {
        let cancel = Arc::new(AtomicBool::new(false));
        let fx = Fixture::new(&format!("cancel-{cap:?}"), cap, Some((6, cancel.clone())));
        let expected = data(12 * CHUNK + 5);
        fx.put("f.bin", &expected);
        let part = fx.root.join("f.part");
        let mut first = None;
        let r = fx.download(fx.port, "f.bin", &part, &cancel, &mut first);
        assert_eq!(r, Err(Error::Cancelled), "{cap:?}");
        let got = fs::read(&part).unwrap();
        assert!(!got.is_empty() && got.len() < expected.len(), "{cap:?}");
        assert!(expected.starts_with(&got), "{cap:?}: a part is a prefix");
        // the resume goes on from the prefix
        cancel.store(false, Ordering::Relaxed);
        let mut first = None;
        let r = fx.download(fx.port, "f.bin", &part, &AtomicBool::new(false), &mut first);
        assert_eq!(r, Ok(expected.len() as u64), "{cap:?}");
        assert_eq!(first, Some(got.len() as u64));
        assert!(fs::read(&part).unwrap() == expected);
    }
}

#[test]
fn resume_continues_only_when_the_tail_matches() {
    let fx = Fixture::new("tail", Cap::Full, None);
    let expected = data(5 * CHUNK + 123);
    fx.put("f.bin", &expected);
    let part = fx.root.join("f.part");

    // (part length, byte to corrupt, whether the resume is kept)
    let cases: [(usize, Option<usize>, bool); 9] = [
        (CHUNK + 7, None, true),
        (CHUNK + 7, Some(CHUNK + 6), false), // last byte of the tail
        (CHUNK + 7, Some(CHUNK + 7 - TAIL), false), // first byte of the tail
        (CHUNK + 7, Some(CHUNK + 7 - TAIL - 1), true), // just before the tail: not looked at
        (10, None, true),                    // shorter than the tail
        (10, Some(3), false),
        (TAIL, Some(0), false),       // exactly the tail
        (expected.len(), None, true), // whole file already there
        (expected.len(), Some(expected.len() - 1), false),
    ];
    for (i, (len, corrupt, kept)) in cases.into_iter().enumerate() {
        let mut local = expected[..len].to_vec();
        if let Some(at) = corrupt {
            local[at] ^= 0x55;
        }
        fs::write(&part, &local).unwrap();
        let (r, first) = fx.get("f.bin", &part);
        assert_eq!(r, Ok(expected.len() as u64), "case {i}");
        assert_eq!(first, Some(if kept { len as u64 } else { 0 }), "case {i}");
        // a byte corrupted before the checked tail is, by design, not noticed
        let result = fs::read(&part).unwrap();
        if corrupt.is_some() && kept {
            assert_eq!(result.len(), expected.len());
        } else {
            assert!(result == expected, "case {i}");
        }
    }

    // a part longer than the remote file, and a missing part
    fs::write(&part, vec![1u8; expected.len() + 1]).unwrap();
    let (r, first) = fx.get("f.bin", &part);
    assert_eq!((r, first), (Ok(expected.len() as u64), Some(0)));
    assert!(fs::read(&part).unwrap() == expected);
    let _ = fs::remove_file(&part);
    let (r, first) = fx.get("f.bin", &part);
    assert_eq!((r, first), (Ok(expected.len() as u64), Some(0)));
    assert!(fs::read(&part).unwrap() == expected);
}

#[test]
fn resume_reads_the_tail_then_goes_on_from_the_part_length() {
    let fx = Fixture::new("tail-reads", Cap::Full, None);
    let expected = data(3 * CHUNK);
    fx.put("f.bin", &expected);
    let part = fx.root.join("f.part");
    let have = CHUNK + 1000;
    fs::write(&part, &expected[..have]).unwrap();
    let (r, _) = fx.get("f.bin", &part);
    assert_eq!(r, Ok(expected.len() as u64));
    let reads = fx.reads.lock().unwrap().clone();
    assert!(
        reads.iter().any(|&(o, _)| o == (have - TAIL) as u64),
        "the server was asked for the tail: {reads:?}"
    );
    assert!(
        reads.iter().any(|&(o, _)| o == have as u64),
        "then for what follows"
    );
    assert!(
        !reads
            .iter()
            .any(|&(o, _)| o > 0 && o < (have - TAIL) as u64),
        "nothing before the tail is read again"
    );
}

/// A TCP relay that holds every chunk back by `one_way` (order kept), to give the loopback server a Wi-Fi-like round trip.
fn latency_proxy(target: u16, one_way: Duration) -> u16 {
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
            loop {
                let Ok((client, _)) = listener.accept().await else {
                    break;
                };
                let Ok(upstream) = tokio::net::TcpStream::connect(("127.0.0.1", target)).await
                else {
                    continue;
                };
                let (cr, cw) = client.into_split();
                let (ur, uw) = upstream.into_split();
                tokio::spawn(relay(cr, uw, one_way));
                tokio::spawn(relay(ur, cw, one_way));
            }
        });
    });
    rx.recv().unwrap()
}

async fn relay(
    mut from: tokio::net::tcp::OwnedReadHalf,
    mut to: tokio::net::tcp::OwnedWriteHalf,
    delay: Duration,
) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<(Instant, Vec<u8>)>();
    let writer = tokio::spawn(async move {
        while let Some((due, bytes)) = rx.recv().await {
            tokio::time::sleep_until(due.into()).await;
            if to.write_all(&bytes).await.is_err() {
                break;
            }
        }
    });
    let mut buf = vec![0u8; 64 * 1024];
    while let Ok(n) = from.read(&mut buf).await {
        if n == 0
            || tx
                .send((Instant::now() + delay, buf[..n].to_vec()))
                .is_err()
        {
            break;
        }
    }
    drop(tx);
    let _ = writer.await;
}

#[test]
fn reads_are_pipelined_not_one_round_trip_per_chunk() {
    let fx = Fixture::new("latency", Cap::Full, None);
    let chunks = 48;
    let expected = data(chunks * CHUNK);
    fx.put("f.bin", &expected);
    let rtt = Duration::from_millis(40);
    let port = latency_proxy(fx.port, rtt / 2);
    let part = fx.root.join("f.part");
    let mut first = None;
    let t = Instant::now();
    let r = fx.download(port, "f.bin", &part, &AtomicBool::new(false), &mut first);
    let took = t.elapsed();
    assert_eq!(r, Ok(expected.len() as u64));
    assert!(fs::read(&part).unwrap() == expected);
    let serial = rtt * chunks as u32;
    eprintln!(
        "{chunks} chunks at {rtt:?} round trip: {took:?} (one request at a time would need over {serial:?})"
    );
    // the setup (key exchange, login, open) is a dozen round trips; a serial reader would add one per chunk on top
    assert!(took < serial, "{took:?} is not under {serial:?}");
}

/// A NAS that answers the first read short: the library then asks for that little for the rest of the transfer (measured: the same file, the same line, many times slower than a resume, which
/// starts with another read). The download asks again for a full reply and gets back to the line's speed.
#[test]
fn a_short_first_reply_does_not_hold_the_whole_download_back() {
    let fx = Fixture::new("first-short", Cap::First(8 * 1024), None);
    let expected = data(40 << 20);
    fx.put("f.bin", &expected);
    let port = latency_proxy(fx.port, Duration::from_millis(5));
    let auth = Auth::password(PASSWORD);
    let login = Login {
        host: "127.0.0.1",
        port,
        user: USER,
        auth: &auth,
        pinned: &fx.fp,
    };
    let part = fx.root.join("f.part");
    let mut st = DownloadStats::default();
    let t = Instant::now();
    let r = download_with_stats(
        &login,
        "f.bin",
        &part,
        &AtomicBool::new(false),
        &mut |_, _| {},
        &mut st,
    );
    eprintln!("{:?}: {st}", t.elapsed());
    assert_eq!(r, Ok(expected.len() as u64));
    assert!(fs::read(&part).unwrap() == expected);
    assert_eq!(
        (st.from, st.bytes, st.first),
        (0, expected.len() as u64, 8192)
    );
    assert_eq!((st.reprobes, st.max), (1, CHUNK as u64));
    // what is read after the second question comes in full replies
    assert!(fx.reads.lock().unwrap().last().unwrap().1 as usize == CHUNK);
}
