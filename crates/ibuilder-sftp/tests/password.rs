//! The whole client against an in-process SSH + SFTP server (`russh::server` and `russh_sftp::server`, serving a temporary folder): password login, the pinned host key
//! (and that a wrong pin means the server never sees a login attempt), a wrong password, listing one level, a resumed download, and that no secret leaks into a `Debug` or an
//! error text. Hermetic: loopback only, no `sshd`. (`tests/openssh.rs` is the same against the real OpenSSH.)

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

mod common;
use common::{USER, attrs, real, start};
use ibuilder_sftp::{Auth, Error, Login, download, host_key, list};
use russh_sftp::protocol::{
    Attrs, Data, File, FileAttributes, Handle, Name, OpenFlags, Status, StatusCode, Version,
};

const PASSWORD: &str = "correct horse battery staple";

/// A read-only SFTP view of `root` (paths are served as given, under it).
struct Files {
    root: PathBuf,
    open_dirs: HashSet<String>,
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
        if !real(&self.root, &p).is_dir() {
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
        let dir = real(&self.root, h.trim_start_matches("d:"));
        let mut files = Vec::new();
        for e in fs::read_dir(dir)
            .map_err(|_| StatusCode::Failure)?
            .flatten()
        {
            if let Some(a) = attrs(&e.path()) {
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
        attrs(&real(&self.root, &p))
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
        if !real(&self.root, &p).is_file() {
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
        attrs(&real(&self.root, h.trim_start_matches("f:")))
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
        let mut f = fs::File::open(real(&self.root, h.trim_start_matches("f:")))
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

    let (port, fp, attempts) = {
        let root = root.clone();
        start(PASSWORD, move || Files {
            root: root.clone(),
            open_dirs: HashSet::new(),
        })
    };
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

#[test]
fn a_closed_port_is_said_in_plain_words() {
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .unwrap()
        .port(); // free again: the listener is gone
    let said = host_key("127.0.0.1", port).unwrap_err().to_string();
    assert!(
        said.contains(&format!("connexion refusée sur le port {port}")),
        "{said}"
    );
}
