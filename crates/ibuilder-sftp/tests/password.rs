//! The whole client against an in-process SSH + SFTP server (`russh::server` and `russh_sftp::server`, serving a temporary folder): password login, the pinned host key
//! (and that a wrong pin means the server never sees a login attempt), a wrong password, listing one level, a resumed download, and that no secret leaks into a `Debug` or an
//! error text. Hermetic: loopback only, no `sshd`. (`tests/openssh.rs` is the same against the real OpenSSH.)

use std::collections::{HashMap, HashSet};
use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ibuilder_sftp::{Auth, Error, Login, download, host_key, list};
use russh::keys::{Algorithm, HashAlg, PrivateKey};
use russh::server::{self, Auth as SAuth, Msg, Server as _, Session};
use russh::{Channel, ChannelId};
use russh_sftp::protocol::{
    Attrs, Data, File, FileAttributes, Handle, Name, OpenFlags, Status, StatusCode, Version,
};

const USER: &str = "nas";
const PASSWORD: &str = "correct horse battery staple";

#[derive(Clone)]
struct Srv {
    root: PathBuf,
    attempts: Arc<Mutex<Vec<String>>>,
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
        self.srv.attempts.lock().unwrap().push(user.to_string());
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
                open_dirs: HashSet::new(),
            };
            tokio::spawn(async move { russh_sftp::server::run(channel.into_stream(), sftp).await });
        } else {
            session.channel_failure(id)?;
        }
        Ok(())
    }
}

/// A read-only SFTP view of `root` (paths are served as given, under it).
struct Files {
    root: PathBuf,
    open_dirs: HashSet<String>,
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

fn status(id: u32, code: StatusCode) -> Status {
    Status {
        id,
        status_code: code,
        error_message: code.to_string(),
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
        let p = path;
        let shown = if p == "." || p.is_empty() {
            "/".to_string()
        } else {
            p
        };
        Ok(Name {
            id,
            files: vec![File::dummy(shown)],
        })
    }

    async fn opendir(&mut self, id: u32, path: String) -> Result<Handle, Self::Error> {
        let p = path;
        if !self.real(&p).is_dir() {
            return Err(StatusCode::NoSuchFile);
        }
        Ok(Handle {
            id,
            handle: format!("d:{p}").into(),
        })
    }

    async fn readdir(
        &mut self,
        id: u32,
        handle: russh_sftp::protocol::SftpHandle,
    ) -> Result<Name, Self::Error> {
        let h = String::from_utf8_lossy(handle.as_bytes()).into_owned();
        if !self.open_dirs.insert(h.clone()) {
            return Err(StatusCode::Eof);
        }
        let dir = self.real(h.trim_start_matches("d:"));
        let mut files = Vec::new();
        for e in fs::read_dir(dir)
            .map_err(|_| StatusCode::Failure)?
            .flatten()
        {
            if let Some(a) = Self::attrs(&e.path()) {
                files.push(File::new(e.file_name().to_string_lossy().into_owned(), a));
            }
        }
        Ok(Name { id, files })
    }

    async fn close(
        &mut self,
        id: u32,
        handle: russh_sftp::protocol::SftpHandle,
    ) -> Result<Status, Self::Error> {
        self.open_dirs
            .remove(&String::from_utf8_lossy(handle.as_bytes()).into_owned());
        Ok(status(id, StatusCode::Ok))
    }

    async fn stat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
        let p = path;
        Self::attrs(&self.real(&p))
            .map(|attrs| Attrs { id, attrs })
            .ok_or(StatusCode::NoSuchFile)
    }

    async fn lstat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
        self.stat(id, path).await
    }

    async fn open(
        &mut self,
        id: u32,
        filename: String,
        _f: OpenFlags,
        _a: FileAttributes,
    ) -> Result<Handle, Self::Error> {
        let p = filename;
        if !self.real(&p).is_file() {
            return Err(StatusCode::NoSuchFile);
        }
        Ok(Handle {
            id,
            handle: format!("f:{p}").into(),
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
        use std::io::{Read, Seek, SeekFrom};
        let h = String::from_utf8_lossy(handle.as_bytes()).into_owned();
        let mut f = fs::File::open(self.real(h.trim_start_matches("f:")))
            .map_err(|_| StatusCode::NoSuchFile)?;
        f.seek(SeekFrom::Start(offset))
            .map_err(|_| StatusCode::Failure)?;
        let mut buf = vec![0u8; len as usize];
        let n = f.read(&mut buf).map_err(|_| StatusCode::Failure)?;
        if n == 0 {
            return Err(StatusCode::Eof);
        }
        buf.truncate(n);
        Ok(Data { id, data: buf })
    }
}

/// A server on a free loopback port in a thread of its own; returns its port, its key's fingerprint and the list of login attempts it saw.
fn start(root: &Path) -> (u16, String, Arc<Mutex<Vec<String>>>) {
    let key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();
    let fp = key.public_key().fingerprint(HashAlg::Sha256).to_string();
    let attempts = Arc::new(Mutex::new(Vec::new()));
    let srv = Srv {
        root: root.to_path_buf(),
        attempts: attempts.clone(),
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
    (rx.recv().unwrap(), fp, attempts)
}

#[test]
fn password_login_pinned_key_listing_and_resume() {
    let root = std::env::temp_dir().join(format!("ibuilder-sftp-pw-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("games/Sub")).unwrap();
    fs::create_dir_all(root.join("games/#recycle")).unwrap();
    let big: Vec<u8> = (0..2_200_000u32)
        .map(|i| (i.wrapping_mul(2246822519) >> 9) as u8)
        .collect();
    fs::write(root.join("games/Racer [0100ABCDEF012000].nsp"), &big).unwrap();
    fs::write(
        root.join("games/Sub/Inner [0100ABCDEF013000].xci"),
        b"inner",
    )
    .unwrap();
    fs::write(root.join("games/#recycle/Gone.nsp"), b"x").unwrap();
    fs::write(root.join("games/notes.txt"), b"x").unwrap();

    let (port, fp, attempts) = start(&root);
    let host = "127.0.0.1";

    // the server's key is read and nothing is sent
    let hk = host_key(host, port).expect("host key");
    assert_eq!(hk.fingerprint, fp);
    assert_eq!(hk.algorithm, "ssh-ed25519");
    assert!(
        attempts.lock().unwrap().is_empty(),
        "host_key never logs in"
    );

    // a wrong pin: refused, and the server saw no login attempt (the password was not sent)
    let auth = Auth::password(PASSWORD);
    let wrong = Login {
        host,
        port,
        user: USER,
        auth: &auth,
        pinned: "SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
    };
    let e = list(&wrong, "games").unwrap_err();
    assert!(matches!(e, Error::HostKeyChanged { .. }), "{e:?}");
    assert!(
        attempts.lock().unwrap().is_empty(),
        "a key that is not the pinned one gets no credentials"
    );
    assert!(
        !format!("{e} {e:?} {auth:?} {wrong:?}").contains(PASSWORD),
        "no secret in any text"
    );

    // a wrong password: refused with a plain message
    let bad = Auth::password("not the password");
    let login_bad = Login {
        host,
        port,
        user: USER,
        auth: &bad,
        pinned: &fp,
    };
    let e = list(&login_bad, "games").unwrap_err();
    assert_eq!(e, Error::AuthFailed);
    assert!(!e.to_string().contains("not the password"));

    // the right one: one level down, NAS system folders and non-games' folders left out by name, hidden files not listed
    let login = Login {
        host,
        port,
        user: USER,
        auth: &auth,
        pinned: &fp,
    };
    let (entries, shown_root, note) = list(&login, "games").expect("list");
    assert!(note.is_none());
    assert_eq!(shown_root, "games");
    let rels: Vec<&str> = entries.iter().map(|e| e.rel.as_str()).collect();
    assert_eq!(
        rels,
        vec![
            "Racer [0100ABCDEF012000].nsp",
            "Sub/Inner [0100ABCDEF013000].xci",
            "notes.txt"
        ]
    );
    assert_eq!(entries[0].size, big.len() as u64);
    assert_eq!(entries[0].path, "games/Racer [0100ABCDEF012000].nsp");

    // a part left by a cut connection is continued, and the result is the server's file
    let part = root.join("racer.part");
    fs::write(&part, &big[..777_777]).unwrap();
    let mut first = None;
    let n = download(
        &login,
        &entries[0].path,
        &part,
        &AtomicBool::new(false),
        &mut |d, _| {
            first.get_or_insert(d);
        },
    )
    .expect("download");
    assert_eq!(n, big.len() as u64);
    assert_eq!(first, Some(777_777));
    assert_eq!(fs::read(&part).unwrap(), big);

    // a part larger than the remote file starts again
    fs::write(&part, vec![7u8; big.len() + 10]).unwrap();
    download(
        &login,
        &entries[0].path,
        &part,
        &AtomicBool::new(false),
        &mut |_, _| {},
    )
    .expect("download again");
    assert_eq!(fs::read(&part).unwrap(), big);

    let _ = fs::remove_dir_all(&root);
}
