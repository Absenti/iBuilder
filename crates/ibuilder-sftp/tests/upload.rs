//! Upload and random reads against an in-process SSH + SFTP server that WRITES (a temporary folder; loopback only, no `sshd`): a new file into folders that do not
//! exist yet, the `.part` renamed when whole, a part left by a cut connection continued (and one that does not match started again), a cancel that leaves the part,
//! an old file kept when the new one cannot be written (a full disk), a read-only folder named as such, and positioned reads that respect their byte budget.
//! (`tests/openssh.rs` does the same against the real OpenSSH.)

use std::collections::HashMap;
use std::fs;
use std::net::SocketAddr;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ibuilder_sftp::{Auth, Connection, Error, Login, upload};
use russh::keys::{Algorithm, HashAlg, PrivateKey};
use russh::server::{self, Auth as SAuth, Msg, Server as _, Session};
use russh::{Channel, ChannelId};
use russh_sftp::protocol::{
    Attrs, Data, File, FileAttributes, Handle, Name, OpenFlags, Status, StatusCode, Version,
};

const USER: &str = "nas";
const PASSWORD: &str = "upload test password";

#[derive(Clone)]
struct Srv {
    root: PathBuf,
    /// bytes this server accepts in total from now on (a full disk after that); `u64::MAX` = no limit
    room: Arc<Mutex<u64>>,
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
                room: self.srv.room.clone(),
                open: HashMap::new(),
                next: 0,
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
    room: Arc<Mutex<u64>>,
    open: HashMap<String, (fs::File, bool)>,
    next: u32,
}

impl Files {
    fn real(&self, p: &str) -> PathBuf {
        let rel = p.trim_start_matches('/');
        if rel.is_empty() || rel == "." {
            self.root.clone()
        } else {
            self.root.join(rel)
        }
    }
    /// everything under `ro/` is a read-only share
    fn read_only(p: &str) -> bool {
        let p = p.trim_start_matches('/');
        p.starts_with("ro/") || p == "ro"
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

fn status(id: u32, code: StatusCode, msg: &str) -> Status {
    Status {
        id,
        status_code: code,
        error_message: msg.into(),
        language_tag: "en-US".into(),
    }
}

fn hs(h: &russh_sftp::protocol::SftpHandle) -> String {
    String::from_utf8_lossy(h.as_bytes()).into_owned()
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
        let shown = if path == "." || path.is_empty() {
            "/".to_string()
        } else {
            path
        };
        Ok(Name {
            id,
            files: vec![File::dummy(shown)],
        })
    }
    async fn stat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
        Self::attrs(&self.real(&path))
            .map(|attrs| Attrs { id, attrs })
            .ok_or(StatusCode::NoSuchFile)
    }
    async fn lstat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
        self.stat(id, path).await
    }
    async fn mkdir(
        &mut self,
        id: u32,
        path: String,
        _a: FileAttributes,
    ) -> Result<Status, Self::Error> {
        if Self::read_only(&path) {
            return Err(StatusCode::PermissionDenied);
        }
        fs::create_dir(self.real(&path)).map_err(|_| StatusCode::Failure)?;
        Ok(status(id, StatusCode::Ok, ""))
    }
    async fn open(
        &mut self,
        id: u32,
        filename: String,
        f: OpenFlags,
        _a: FileAttributes,
    ) -> Result<Handle, Self::Error> {
        let writing = f.contains(OpenFlags::WRITE);
        if writing && Self::read_only(&filename) {
            return Err(StatusCode::PermissionDenied);
        }
        let mut o = fs::OpenOptions::new();
        o.read(true);
        if writing {
            o.write(true);
        }
        if f.contains(OpenFlags::CREATE) {
            o.create(true);
        }
        if f.contains(OpenFlags::TRUNCATE) {
            o.truncate(true);
        }
        let file = o
            .open(self.real(&filename))
            .map_err(|_| StatusCode::NoSuchFile)?;
        self.next += 1;
        let key = format!("f{}", self.next);
        self.open.insert(key.clone(), (file, writing));
        Ok(Handle {
            id,
            handle: key.into(),
        })
    }
    async fn close(
        &mut self,
        id: u32,
        handle: russh_sftp::protocol::SftpHandle,
    ) -> Result<Status, Self::Error> {
        self.open.remove(&hs(&handle));
        Ok(status(id, StatusCode::Ok, ""))
    }
    async fn fstat(
        &mut self,
        id: u32,
        handle: russh_sftp::protocol::SftpHandle,
    ) -> Result<Attrs, Self::Error> {
        let (f, _) = self.open.get(&hs(&handle)).ok_or(StatusCode::Failure)?;
        let md = f.metadata().map_err(|_| StatusCode::Failure)?;
        let mut a = FileAttributes {
            size: Some(md.len()),
            ..Default::default()
        };
        a.set_regular(true);
        Ok(Attrs { id, attrs: a })
    }
    async fn read(
        &mut self,
        id: u32,
        handle: russh_sftp::protocol::SftpHandle,
        offset: u64,
        len: u32,
    ) -> Result<Data, Self::Error> {
        let (f, _) = self.open.get(&hs(&handle)).ok_or(StatusCode::Failure)?;
        let mut buf = vec![0u8; len as usize];
        let n = f
            .read_at(&mut buf, offset)
            .map_err(|_| StatusCode::Failure)?;
        if n == 0 {
            return Err(StatusCode::Eof);
        }
        buf.truncate(n);
        Ok(Data { id, data: buf })
    }
    async fn write(
        &mut self,
        id: u32,
        handle: russh_sftp::protocol::SftpHandle,
        offset: u64,
        data: Vec<u8>,
    ) -> Result<Status, Self::Error> {
        {
            let mut room = self.room.lock().unwrap();
            if (data.len() as u64) > *room {
                // a full disk stays full: no smaller write slips in after the one that failed (that would leave a hole in the part)
                if *room != u64::MAX {
                    *room = 0;
                }
                return Ok(status(id, StatusCode::Failure, "No space left on device"));
            }
            *room -= data.len() as u64;
        }
        let (f, w) = self.open.get(&hs(&handle)).ok_or(StatusCode::Failure)?;
        if !*w {
            return Err(StatusCode::PermissionDenied);
        }
        f.write_all_at(&data, offset)
            .map_err(|_| StatusCode::Failure)?;
        Ok(status(id, StatusCode::Ok, ""))
    }
    async fn rename(&mut self, id: u32, old: String, new: String) -> Result<Status, Self::Error> {
        if self.real(&new).exists() {
            // SFTP v3: a rename onto an existing file fails
            return Err(StatusCode::Failure);
        }
        fs::rename(self.real(&old), self.real(&new)).map_err(|_| StatusCode::Failure)?;
        Ok(status(id, StatusCode::Ok, ""))
    }
    async fn setstat(
        &mut self,
        id: u32,
        path: String,
        attrs: FileAttributes,
    ) -> Result<Status, Self::Error> {
        if let Some(size) = attrs.size {
            let f = fs::OpenOptions::new()
                .write(true)
                .open(self.real(&path))
                .map_err(|_| StatusCode::NoSuchFile)?;
            f.set_len(size).map_err(|_| StatusCode::Failure)?;
        }
        Ok(status(id, StatusCode::Ok, ""))
    }
    async fn remove(&mut self, id: u32, name: String) -> Result<Status, Self::Error> {
        fs::remove_file(self.real(&name)).map_err(|_| StatusCode::NoSuchFile)?;
        Ok(status(id, StatusCode::Ok, ""))
    }
}

fn start(root: &Path) -> (u16, String, Arc<Mutex<u64>>) {
    let key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();
    let fp = key.public_key().fingerprint(HashAlg::Sha256).to_string();
    let room = Arc::new(Mutex::new(u64::MAX));
    let srv = Srv {
        root: root.to_path_buf(),
        room: room.clone(),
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
    (rx.recv().unwrap(), fp, room)
}

fn noise(n: usize, seed: u32) -> Vec<u8> {
    (0..n as u32)
        .map(|i| (i.wrapping_add(seed).wrapping_mul(2654435761) >> 13) as u8)
        .collect()
}

#[test]
fn upload_resume_cancel_full_disk_and_read_only() {
    let root = std::env::temp_dir().join(format!("ibuilder-sftp-up-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let scratch = root.join("local");
    fs::create_dir_all(&scratch).unwrap();
    fs::create_dir_all(root.join("share/ro")).unwrap();
    let share = root.join("share");
    let (port, fp, room) = start(&share);
    let auth = Auth::password(PASSWORD);
    let login = Login {
        host: "127.0.0.1",
        port,
        user: USER,
        auth: &auth,
        pinned: &fp,
    };
    let never = AtomicBool::new(false);

    let big = noise(3_700_000, 1);
    let local = scratch.join("Export.ipa");
    fs::write(&local, &big).unwrap();
    let dest = "/games/Exports/Export.ipa";
    let dest_real = share.join("games/Exports/Export.ipa");
    let part_real = share.join("games/Exports/Export.ipa.part");

    // 1. a new file into folders that do not exist: the part is renamed, nothing else is left, progress ends at the total
    let mut last = (0, 0);
    let n = upload(&login, &local, dest, &never, &mut |d, t| last = (d, t)).expect("upload");
    assert_eq!(n, big.len() as u64);
    assert_eq!(last, (big.len() as u64, big.len() as u64));
    assert_eq!(fs::read(&dest_real).unwrap(), big);
    assert!(!part_real.exists(), "the part is renamed");

    // 2. a part left by a cut connection is continued (the first progress call says where), then renamed
    let _ = fs::remove_file(&dest_real);
    fs::write(&part_real, &big[..1_234_567]).unwrap();
    let mut first = None;
    upload(&login, &local, dest, &never, &mut |d, _| {
        first.get_or_insert(d);
    })
    .expect("resume");
    assert_eq!(
        first,
        Some(1_234_567),
        "it continued, it did not start again"
    );
    assert_eq!(fs::read(&dest_real).unwrap(), big);

    // 3. a part that is not this file's (its last bytes differ) starts again
    let _ = fs::remove_file(&dest_real);
    let mut wrong = big[..900_000].to_vec();
    wrong[899_999] ^= 0xFF;
    fs::write(&part_real, &wrong).unwrap();
    let mut first = None;
    upload(&login, &local, dest, &never, &mut |d, _| {
        first.get_or_insert(d);
    })
    .expect("restart");
    assert_eq!(first, Some(0));
    assert_eq!(fs::read(&dest_real).unwrap(), big);

    // 4. a cancel asked before the first byte: the old file is untouched; the next call replaces it, only once the new one is whole
    let old = noise(10_000, 9);
    fs::write(&dest_real, &old).unwrap();
    let r = upload(&login, &local, dest, &AtomicBool::new(true), &mut |_, _| {});
    assert_eq!(r, Err(Error::Cancelled));
    assert_eq!(fs::read(&dest_real).unwrap(), old);
    // a cancel in the middle (set by the progress callback once something was sent) leaves a part that is a part, and the old file
    let _ = fs::remove_file(&part_real);
    let stop = AtomicBool::new(false);
    let sent_once = AtomicBool::new(false);
    let r = upload(&login, &local, dest, &stop, &mut |d, t| {
        if d > 0 && d < t {
            sent_once.store(true, Ordering::Relaxed);
            stop.store(true, Ordering::Relaxed);
        }
    });
    // progress is reported every 250 ms: a loopback upload can end before the first report, and then there was nothing to cancel
    if sent_once.load(Ordering::Relaxed) {
        assert_eq!(r, Err(Error::Cancelled));
        assert!(fs::metadata(&part_real).map(|m| m.len()).unwrap_or(0) < big.len() as u64);
        assert_eq!(
            fs::read(&dest_real).unwrap(),
            old,
            "the old file stays until the new one is whole"
        );
    }
    upload(&login, &local, dest, &never, &mut |_, _| {}).expect("replace");
    assert_eq!(
        fs::read(&dest_real).unwrap(),
        big,
        "the old file is replaced once the new one is whole"
    );
    assert!(!part_real.exists());

    // 5. a full disk (on a bigger file, so a checkpoint was passed): named; the old file is still the old file; the part is cut back to what is known whole, and continued
    let huge = noise(20_000_000, 5);
    let huge_local = scratch.join("Huge.ipa");
    fs::write(&huge_local, &huge).unwrap();
    let full_real = share.join("games/Exports/Full.ipa");
    fs::write(&full_real, &old).unwrap();
    *room.lock().unwrap() = 12_000_000;
    let e = upload(
        &login,
        &huge_local,
        "/games/Exports/Full.ipa",
        &never,
        &mut |_, _| {},
    )
    .unwrap_err();
    match &e {
        Error::NoSpace { need, .. } => assert_eq!(
            *need,
            huge.len() as u64 - 8 * 1024 * 1024,
            "need must equal total - checkpoint ({e:?})"
        ),
        other => panic!("expected NoSpace, got {other:?}"),
    }
    assert!(
        e.to_string().contains("place") || e.to_string().contains("disque plein"),
        "{e}"
    );
    assert_eq!(fs::read(&full_real).unwrap(), old);
    let part_len = fs::metadata(share.join("games/Exports/Full.ipa.part"))
        .map(|m| m.len())
        .unwrap_or(0);
    assert_eq!(
        part_len,
        8 * 1024 * 1024,
        "cut back to the last checkpoint: nothing after a failed write is trusted"
    );

    // 5b. full disk failing on shutdown (file smaller than CHECKPOINT, so done == total while checkpoint == 0):
    // need must be total - checkpoint (total), never 0 (total - done).
    let med = noise(2_000_000, 6);
    let med_local = scratch.join("Med.ipa");
    fs::write(&med_local, &med).unwrap();
    *room.lock().unwrap() = 1_000_000;
    let e_med = upload(
        &login,
        &med_local,
        "/games/Exports/Med.ipa",
        &never,
        &mut |_, _| {},
    )
    .unwrap_err();
    match &e_med {
        Error::NoSpace { need, .. } => assert_eq!(
            *need,
            med.len() as u64,
            "shutdown failure must report total - checkpoint, never 0: {e_med:?}"
        ),
        other => panic!("expected NoSpace on shutdown failure, got {other:?}"),
    }
    let med_part = share.join("games/Exports/Med.ipa.part");
    assert_eq!(
        fs::metadata(&med_part).map(|m| m.len()).unwrap_or(0),
        0,
        "cut back to checkpoint 0 after closing handle"
    );
    let _ = fs::remove_file(&med_part);
    *room.lock().unwrap() = u64::MAX;
    let mut first = None;
    upload(
        &login,
        &huge_local,
        "/games/Exports/Full.ipa",
        &never,
        &mut |d, _| {
            first.get_or_insert(d);
        },
    )
    .expect("after the disk is freed");
    assert_eq!(
        first,
        Some(8 * 1024 * 1024),
        "the part of the failed attempt was continued"
    );
    assert!(fs::read(&full_real).unwrap() == huge);

    // 6. a read-only share: a permission refusal, named, with no part left
    let e = upload(&login, &local, "/ro/Export.ipa", &never, &mut |_, _| {}).unwrap_err();
    assert!(matches!(e, Error::Permission(_)), "{e:?}");
    assert!(e.to_string().contains("lecture seule"), "{e}");
    let e = upload(
        &login,
        &local,
        "/ro/deeper/Export.ipa",
        &never,
        &mut |_, _| {},
    )
    .unwrap_err();
    assert!(matches!(e, Error::Permission(_)), "{e:?}");
    assert!(!share.join("ro/Export.ipa.part").exists());

    // 7a. the keys of the console and a signing certificate are never sent, whatever the destination
    for secret in ["prod.keys", "Title.Keys", "cert.p12", "dev.mobileprovision"] {
        let f = scratch.join(secret);
        fs::write(&f, b"secret").unwrap();
        let e = upload(
            &login,
            &f,
            &format!("/games/Exports/{secret}"),
            &never,
            &mut |_, _| {},
        )
        .unwrap_err();
        assert!(matches!(e, Error::Bad(_)), "{secret}: {e:?}");
        assert!(
            !share.join("games/Exports").join(secret).exists()
                && !share
                    .join("games/Exports")
                    .join(format!("{secret}.part"))
                    .exists()
        );
    }

    // 7. a missing local file, a wrong password, a wrong pin
    assert!(matches!(
        upload(
            &login,
            &scratch.join("nope"),
            "/x/nope",
            &never,
            &mut |_, _| {}
        ),
        Err(Error::Io(_))
    ));
    let bad = Auth::password("wrong");
    let l2 = Login {
        host: "127.0.0.1",
        port,
        user: USER,
        auth: &bad,
        pinned: &fp,
    };
    assert_eq!(
        upload(&l2, &local, "/x/y", &never, &mut |_, _| {}),
        Err(Error::AuthFailed)
    );
    let l3 = Login {
        host: "127.0.0.1",
        port,
        user: USER,
        auth: &auth,
        pinned: "SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
    };
    assert!(matches!(
        upload(&l3, &local, "/x/y", &never, &mut |_, _| {}),
        Err(Error::HostKeyChanged { .. })
    ));

    // 8. positioned reads: one session, a byte budget
    let conn = Connection::open(&login).expect("connect");
    let mut r = conn.reader(dest, 1_000_000).expect("reader");
    assert_eq!(r.size(), big.len() as u64);
    assert_eq!(r.read_range(0, 100).unwrap(), &big[..100]);
    assert_eq!(
        r.read_range(3_000_000, 700).unwrap(),
        &big[3_000_000..3_000_700]
    );
    assert_eq!(
        r.read_range(big.len() as u64 - 10, 100).unwrap(),
        &big[big.len() - 10..],
        "short at the end"
    );
    assert!(r.read_range(big.len() as u64, 10).unwrap().is_empty());
    assert_eq!(r.fetched(), 100 + 700 + 10);
    assert_eq!(r.requests(), 3);
    assert!(
        matches!(
            r.read_range(100_000, 999_500),
            Err(Error::Budget(1_000_000))
        ),
        "over the budget: refused, nothing fetched"
    );
    assert_eq!(r.fetched(), 810);
    assert!(
        r.read_range(100_000, 900_000).unwrap() == big[100_000..1_000_000],
        "within what is left"
    );
    drop(r);
    drop(conn);
    let _ = fs::remove_dir_all(&root);
}
