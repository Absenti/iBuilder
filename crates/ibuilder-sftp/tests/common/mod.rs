//! The SSH side of the in-process servers of these tests (`russh::server`, loopback only, no `sshd`): one user with a password, and the `sftp` subsystem, which each test
//! answers with its own files.

use russh::keys::{Algorithm, HashAlg, PrivateKey};
use russh::server::{self, Auth, Msg, Server as _, Session};
use russh::{Channel, ChannelId};
use russh_sftp::protocol::FileAttributes;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const USER: &str = "nas";

#[derive(Clone)]
struct Srv<F> {
    password: &'static str,
    files: F,
    attempts: Arc<Mutex<Vec<String>>>,
}

impl<F, H> server::Server for Srv<F>
where
    F: Fn() -> H + Clone + Send + 'static,
    H: russh_sftp::server::Handler + Send + 'static,
{
    type Handler = Sess<F>;
    fn new_client(&mut self, _: Option<SocketAddr>) -> Sess<F> {
        Sess {
            srv: self.clone(),
            channels: HashMap::new(),
        }
    }
}

struct Sess<F> {
    srv: Srv<F>,
    channels: HashMap<ChannelId, Channel<Msg>>,
}

impl<F, H> server::Handler for Sess<F>
where
    F: Fn() -> H + Send + 'static,
    H: russh_sftp::server::Handler + Send + 'static,
{
    type Error = russh::Error;
    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
        self.srv.attempts.lock().unwrap().push(user.to_string());
        if user == USER && password == self.srv.password {
            Ok(Auth::Accept)
        } else {
            Ok(Auth::Reject {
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
            let sftp = (self.srv.files)();
            tokio::spawn(async move { russh_sftp::server::run(channel.into_stream(), sftp).await });
        } else {
            session.channel_failure(id)?;
        }
        Ok(())
    }
}

/// A server on a free loopback port in a thread of its own, each session served by what `files` makes; returns its port, its key's fingerprint and the login attempts it saw.
pub fn start<F, H>(password: &'static str, files: F) -> (u16, String, Arc<Mutex<Vec<String>>>)
where
    F: Fn() -> H + Clone + Send + 'static,
    H: russh_sftp::server::Handler + Send + 'static,
{
    let key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();
    let fp = key.public_key().fingerprint(HashAlg::Sha256).to_string();
    let attempts = Arc::new(Mutex::new(Vec::new()));
    let mut srv = Srv {
        password,
        files,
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
            let _ = srv.run_on_socket(Arc::new(config), &listener).await;
        });
    });
    (rx.recv().unwrap(), fp, attempts)
}

/// The path of the served folder that `p` names
pub fn real(root: &Path, p: &str) -> PathBuf {
    let rel = p.trim_start_matches('/');
    if rel.is_empty() || rel == "." {
        root.to_path_buf()
    } else {
        root.join(rel)
    }
}

pub fn attrs(path: &Path) -> Option<FileAttributes> {
    let md = std::fs::metadata(path).ok()?;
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
