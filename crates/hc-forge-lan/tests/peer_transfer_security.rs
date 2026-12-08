//! End-to-end and adversarial security tests for `IBFL0002` paired iPhone -> iPad transfer
//! (SPAKE2 Ristretto255 + HKDF-SHA256 + AES-256-GCM).

use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::thread;
use std::time::Duration;

use hc_forge_lan::pake::{
    RECORD_HEADER_LEN, RecordType, encode_record_header, read_raw_record, write_raw_record,
};
use hc_forge_lan::{
    Error, PeerClient, PeerClientOptions, PeerGameSource, PeerServer, PeerServerOptions,
    generate_pairing_code, proto,
};

struct TempDir(PathBuf);
impl TempDir {
    fn new(prefix: &str) -> Self {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let id = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("{prefix}-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        Self(p)
    }
    fn path(&self) -> &std::path::Path {
        &self.0
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn sample_game_source(root: &std::path::Path) -> PeerGameSource {
    let slot = root.join("slot");
    let shaders = root.join("shaders");
    let saves = root.join("saves");
    fs::create_dir_all(slot.join("extract")).unwrap();
    fs::create_dir_all(&shaders).unwrap();
    fs::create_dir_all(saves.join("user0")).unwrap();

    fs::write(slot.join("profile.tsv"), b"title_id\t0100CAFE00001000\n").unwrap();
    fs::write(slot.join("extract/RomFS.img"), vec![0xA5u8; 300 * 1024]).unwrap();
    fs::write(shaders.join("pack.txt"), b"shaders\t42\nair_emit\t1\n").unwrap();
    fs::write(shaders.join("b-0.img"), vec![0x5Au8; 400 * 1024]).unwrap();
    fs::write(saves.join("user0/progress.sav"), b"SAVEDATA-CHAPTER-7").unwrap();

    PeerGameSource {
        title_id: "0100CAFE00001000".into(),
        built_slot_dir: Some(slot),
        shader_pack_dir: Some(shaders),
        saves_dir: Some(saves),
    }
}

fn spawn_server(
    src: &PeerGameSource,
    code: &str,
    max_attempts: usize,
) -> hc_forge_lan::PeerServerHandle {
    let addr: SocketAddr = "127.0.0.1:0".parse().unwrap();
    let opts = PeerServerOptions {
        max_failed_attempts: max_attempts,
        ..PeerServerOptions::default()
    };
    PeerServer::bind(addr, code.into(), src, opts)
        .unwrap()
        .spawn()
        .unwrap()
}

#[test]
fn pairing_code_generator_produces_valid_six_digit_codes() {
    let mut seen = std::collections::BTreeSet::new();
    for _ in 0..32 {
        let code = generate_pairing_code().unwrap();
        assert_eq!(code.len(), 6);
        assert!(code.bytes().all(|b| b.is_ascii_digit()));
        seen.insert(code);
    }
    assert!(seen.len() > 1, "generated codes must be random");
}

#[test]
fn full_paired_transfer_moves_built_game_shaders_and_saves() {
    let dir = TempDir::new("ibfl2-full");
    let src = sample_game_source(&dir.path().join("iphone"));
    let code = "482913";
    let srv = spawn_server(&src, code, 5);

    let mut client =
        PeerClient::connect(srv.local_addr(), code, PeerClientOptions::default()).unwrap();
    let dest = dir.path().join("ipad");
    let report = client.receive_all(&dest).unwrap();

    assert_eq!(report.title_id, "0100CAFE00001000");
    assert_eq!(report.files, 5);
    assert_eq!(
        fs::read(dest.join("slot/profile.tsv")).unwrap(),
        b"title_id\t0100CAFE00001000\n"
    );
    assert_eq!(
        fs::read(dest.join("slot/extract/RomFS.img")).unwrap(),
        vec![0xA5u8; 300 * 1024]
    );
    assert_eq!(
        fs::read(dest.join("shaders/b-0.img")).unwrap(),
        vec![0x5Au8; 400 * 1024]
    );
    assert_eq!(
        fs::read(dest.join("saves/user0/progress.sav")).unwrap(),
        b"SAVEDATA-CHAPTER-7"
    );
    srv.stop();
}

#[test]
fn wrong_pairing_code_rejected_and_locks_out() {
    let dir = TempDir::new("ibfl2-wrong-code");
    let src = sample_game_source(&dir.path().join("iphone"));
    let srv = spawn_server(&src, "123456", 2);

    for bad in ["000000", "123457"] {
        let err = PeerClient::connect(srv.local_addr(), bad, PeerClientOptions::default())
            .expect_err("wrong pairing code must fail");
        assert!(
            matches!(err, Error::AuthenticationFailed(_) | Error::Closed),
            "expected auth failure, got {err:?}"
        );
    }
    // Give server thread a brief moment to increment failed_attempts after disconnect.
    thread::sleep(Duration::from_millis(50));
    assert!(srv.failed_attempts() >= 2);

    // Even the correct code is now locked out.
    let locked = PeerClient::connect(srv.local_addr(), "123456", PeerClientOptions::default())
        .expect_err("server must lock out after max failed attempts");
    assert!(
        matches!(locked, Error::LockedOut),
        "expected LockedOut, got {locked:?}"
    );
    srv.stop();
}

#[test]
fn unauthenticated_list_and_ibfl0001_are_refused() {
    let dir = TempDir::new("ibfl2-unauth");
    let src = sample_game_source(&dir.path().join("iphone"));
    let srv = spawn_server(&src, "654321", 5);

    // 1) Legacy IBFL0001 LIST frame must be rejected immediately.
    {
        let mut s = TcpStream::connect(srv.local_addr()).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let list_v1 = proto::Frame::new(proto::Kind::List, Vec::new()).unwrap();
        list_v1.write_to(&mut s).unwrap();
        let mut buf = [0u8; 64];
        let n = s.read(&mut buf).unwrap_or(0);
        assert_eq!(n, 0, "server must close on IBFL0001 without returning data");
    }

    // 2) Premature IBFL0002 EncryptedApp record before SPAKE2 must be rejected.
    {
        let mut s = TcpStream::connect(srv.local_addr()).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        write_raw_record(&mut s, RecordType::EncryptedApp, 0, 0, &[1u8; 20]).unwrap();
        let (_, rec_type, _, _, _) = read_raw_record(&mut s, 256).unwrap();
        assert_eq!(rec_type, RecordType::HandshakeError);
    }

    srv.stop();
}

/// Spawns a single-connection TCP proxy that intercepts `IBFL0002` records and runs a caller hook.
fn spawn_record_proxy<F>(upstream: SocketAddr, hook: F) -> (SocketAddr, thread::JoinHandle<()>)
where
    F: FnOnce(TcpStream, TcpStream) + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = thread::spawn(move || {
        let (client_side, _) = listener.accept().unwrap();
        let server_side = TcpStream::connect(upstream).unwrap();
        client_side
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        server_side
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        hook(client_side, server_side);
    });
    (addr, handle)
}

fn forward_one_record(
    src: &mut TcpStream,
    dst: &mut TcpStream,
) -> Option<([u8; RECORD_HEADER_LEN], Vec<u8>)> {
    let (hdr, _, _, _, payload) = read_raw_record(src, 2 * 1024 * 1024).ok()?;
    dst.write_all(&hdr).ok()?;
    dst.write_all(&payload).ok()?;
    dst.flush().ok()?;
    Some((hdr, payload))
}

#[test]
fn replay_attack_is_rejected() {
    let dir = TempDir::new("ibfl2-replay");
    let src = sample_game_source(&dir.path().join("iphone"));
    let code = "908172";
    let srv = spawn_server(&src, code, 5);

    let (proxy_addr, proxy_handle) = spawn_record_proxy(srv.local_addr(), |mut c, mut s| {
        // Forward SPAKE2 handshake cleanly (3 records).
        forward_one_record(&mut c, &mut s); // PakeClientHello
        forward_one_record(&mut s, &mut c); // PakeServerHello
        forward_one_record(&mut c, &mut s); // PakeClientConfirm

        // Forward first encrypted LIST_REQ and capture it.
        let Some((hdr, payload)) = forward_one_record(&mut c, &mut s) else {
            return;
        };
        // Forward LIST_RESP back to client.
        forward_one_record(&mut s, &mut c);

        // Now intercept the client's second encrypted message and REPLAY the captured seq=0 record!
        let _ = read_raw_record(&mut c, 2 * 1024 * 1024);
        let _ = s.write_all(&hdr);
        let _ = s.write_all(&payload);
        let _ = s.flush();

        // Server must reject the replayed record and close without replying.
        let mut probe = [0u8; 32];
        let n = s.read(&mut probe).unwrap_or(0);
        assert_eq!(n, 0, "server must close connection on replayed AEAD record");
    });

    let mut client = PeerClient::connect(proxy_addr, code, PeerClientOptions::default()).unwrap();
    let (tid, items) = client.list_artifacts().unwrap();
    assert_eq!(tid, "0100CAFE00001000");
    assert_eq!(items.len(), 5);

    // Second request is swapped by proxy with a replay -> must fail cleanly.
    let err = client
        .list_artifacts()
        .expect_err("replayed frame must break the session");
    assert!(
        matches!(
            err,
            Error::Closed | Error::AuthenticationFailed(_) | Error::Io(_)
        ),
        "unexpected error: {err:?}"
    );

    proxy_handle.join().unwrap();
    srv.stop();
}

#[test]
fn tampered_ciphertext_and_tampered_header_are_rejected() {
    let dir = TempDir::new("ibfl2-tamper");
    let src = sample_game_source(&dir.path().join("iphone"));
    let code = "314159";
    let srv = spawn_server(&src, code, 5);

    // Case A: flip 1 bit in the encrypted payload of LIST_RESP.
    {
        let (proxy_addr, proxy_handle) = spawn_record_proxy(srv.local_addr(), |mut c, mut s| {
            forward_one_record(&mut c, &mut s);
            forward_one_record(&mut s, &mut c);
            forward_one_record(&mut c, &mut s);
            forward_one_record(&mut c, &mut s); // LIST_REQ

            if let Ok((hdr, _, _, _, mut payload)) = read_raw_record(&mut s, 2 * 1024 * 1024) {
                payload[0] ^= 0x01; // 1-bit flip in ciphertext
                let _ = c.write_all(&hdr);
                let _ = c.write_all(&payload);
                let _ = c.flush();
            }
        });

        let mut client =
            PeerClient::connect(proxy_addr, code, PeerClientOptions::default()).unwrap();
        let err = client
            .list_artifacts()
            .expect_err("tampered ciphertext must fail AEAD");
        assert!(
            matches!(err, Error::AuthenticationFailed(_)),
            "expected AuthenticationFailed, got {err:?}"
        );
        proxy_handle.join().unwrap();
    }

    // Case B: flip 1 bit in the outer header (`flags`), leaving ciphertext untouched (tests AAD binding).
    {
        let (proxy_addr, proxy_handle) = spawn_record_proxy(srv.local_addr(), |mut c, mut s| {
            forward_one_record(&mut c, &mut s);
            forward_one_record(&mut s, &mut c);
            forward_one_record(&mut c, &mut s);
            forward_one_record(&mut c, &mut s); // LIST_REQ

            if let Ok((mut hdr, _, _, _, payload)) = read_raw_record(&mut s, 2 * 1024 * 1024) {
                hdr[9] ^= 0x01; // tamper flags byte in AAD
                let _ = c.write_all(&hdr);
                let _ = c.write_all(&payload);
                let _ = c.flush();
            }
        });

        let mut client =
            PeerClient::connect(proxy_addr, code, PeerClientOptions::default()).unwrap();
        let err = client
            .list_artifacts()
            .expect_err("tampered header must fail AAD / flags check");
        assert!(
            matches!(err, Error::AuthenticationFailed(_)),
            "expected AuthenticationFailed, got {err:?}"
        );
        proxy_handle.join().unwrap();
    }

    srv.stop();
}

#[test]
fn mitm_modifying_pake_public_value_is_detected() {
    let dir = TempDir::new("ibfl2-mitm");
    let src = sample_game_source(&dir.path().join("iphone"));
    let code = "271828";
    let srv = spawn_server(&src, code, 5);

    let (proxy_addr, proxy_handle) = spawn_record_proxy(srv.local_addr(), |mut c, mut s| {
        // Intercept ClientHello and flip a bit in client_nonce (active MITM tampering with transcript).
        if let Ok((_, rec_type, flags, seq, mut payload)) = read_raw_record(&mut c, 256) {
            payload[40] ^= 0x80; // flip bit inside client_nonce
            let hdr = encode_record_header(rec_type, flags, seq, payload.len() as u32);
            let _ = s.write_all(&hdr);
            let _ = s.write_all(&payload);
            let _ = s.flush();
        }
        // Forward ServerHello unchanged; client's transcript hash won't match server's MAC!
        forward_one_record(&mut s, &mut c);
    });

    let err = PeerClient::connect(proxy_addr, code, PeerClientOptions::default())
        .expect_err("MITM tampering with handshake transcript must be detected");
    assert!(
        matches!(err, Error::AuthenticationFailed(_)),
        "expected AuthenticationFailed, got {err:?}"
    );
    proxy_handle.join().unwrap();
    srv.stop();
}

#[test]
fn nonexistent_source_root_still_indexes_safely() {
    let src = PeerGameSource {
        title_id: "0100000000000000".into(),
        built_slot_dir: Some(PathBuf::from("/nonexistent/ibfl2-slot")),
        shader_pack_dir: None,
        saves_dir: None,
    };
    let srv = spawn_server(&src, "111222", 5);
    let mut client =
        PeerClient::connect(srv.local_addr(), "111222", PeerClientOptions::default()).unwrap();
    let (tid, items) = client.list_artifacts().unwrap();
    assert_eq!(tid, "0100000000000000");
    assert!(items.is_empty());
    srv.stop();
}

/// Opens a connection that sends a well-formed `PakeClientHello` (a real guess of the code) and
/// never confirms it.
fn send_client_hello(addr: SocketAddr) -> TcpStream {
    let mut s = TcpStream::connect(addr).unwrap();
    let mut hello = curve25519_dalek::constants::RISTRETTO_BASEPOINT_COMPRESSED
        .to_bytes()
        .to_vec();
    hello.extend_from_slice(&[7u8; 16]);
    write_raw_record(&mut s, RecordType::PakeClientHello, 0, 0, &hello).unwrap();
    s
}

#[test]
fn guesses_in_flight_count_against_the_lockout() {
    // two connections that sent a ClientHello and did not finish the handshake hold the two
    // attempts: a third one, even with the right code, is refused instead of getting a parallel guess
    let dir = TempDir::new("ibfl2-in-flight");
    let src = sample_game_source(&dir.path().join("iphone"));
    let srv = spawn_server(&src, "123456", 2);
    let held: Vec<TcpStream> = (0..2)
        .map(|_| send_client_hello(srv.local_addr()))
        .collect();
    thread::sleep(Duration::from_millis(100));
    let third = PeerClient::connect(srv.local_addr(), "123456", PeerClientOptions::default())
        .expect_err("no third guess while two are in flight");
    assert!(matches!(third, Error::LockedOut), "got {third:?}");
    drop(held);
    srv.stop();
}

#[test]
fn empty_or_garbage_connections_do_not_lock_out_pairing() {
    // a port scan, idle sockets or a non-IBFL0002 client never test the code: they must not use up
    // the attempts of the real iPad
    let dir = TempDir::new("ibfl2-scan");
    let src = sample_game_source(&dir.path().join("iphone"));
    let srv = spawn_server(&src, "123456", 2);
    for _ in 0..6 {
        drop(TcpStream::connect(srv.local_addr()).unwrap());
    }
    for _ in 0..2 {
        let mut s = TcpStream::connect(srv.local_addr()).unwrap();
        let _ = s.write_all(b"GET / HTTP/1.0\r\n\r\n");
    }
    let idle: Vec<TcpStream> = (0..3)
        .map(|_| TcpStream::connect(srv.local_addr()).unwrap())
        .collect();
    thread::sleep(Duration::from_millis(100));
    let mut client = PeerClient::connect(srv.local_addr(), "123456", PeerClientOptions::default())
        .expect("the right code must still pair after empty connections");
    assert_eq!(client.list_artifacts().unwrap().1.len(), 5);
    assert_eq!(srv.failed_attempts(), 0);
    drop(idle);
    srv.stop();
}

/// A paired peer that misbehaves after the handshake: lists one 10-byte file, then runs `send`.
fn spawn_fake_peer<F>(code: &'static str, send: F) -> (SocketAddr, thread::JoinHandle<()>)
where
    F: FnOnce(&mut hc_forge_lan::SecureChannel, &mut TcpStream) + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut chan = hc_forge_lan::SecureChannel::handshake_server(&mut s, code).unwrap();
        let _list_req = chan.recv_encrypted(&mut s).unwrap();
        let mut resp = vec![2u8]; // OP_LIST_RESP
        resp.extend_from_slice(&4u16.to_le_bytes());
        resp.extend_from_slice(b"TID0");
        resp.extend_from_slice(&1u32.to_le_bytes());
        resp.push(3); // Saves
        resp.extend_from_slice(&8u16.to_le_bytes());
        resp.extend_from_slice(b"save.bin");
        resp.extend_from_slice(&10u64.to_le_bytes());
        resp.extend_from_slice(&[0u8; 32]);
        chan.send_encrypted(&mut s, &resp).unwrap();
        let _get_req = chan.recv_encrypted(&mut s).unwrap();
        send(&mut chan, &mut s);
    });
    (addr, handle)
}

fn file_data(n: usize) -> Vec<u8> {
    let mut m = vec![4u8]; // OP_FILE_DATA
    m.extend(std::iter::repeat_n(0xEEu8, n));
    m
}

#[test]
fn a_peer_sending_more_than_the_listed_size_is_stopped_and_leaves_no_part() {
    let dir = TempDir::new("ibfl2-oversize");
    let (addr, peer) = spawn_fake_peer("246810", |chan, s| {
        let _ = chan.send_encrypted(s, &file_data(4));
        // way past the 10 bytes listed: the iPad must stop at the first byte too many
        for _ in 0..64 {
            if chan.send_encrypted(s, &file_data(64 * 1024)).is_err() {
                break;
            }
        }
    });
    let mut client = PeerClient::connect(addr, "246810", PeerClientOptions::default()).unwrap();
    let dest = dir.path().join("ipad");
    let err = client
        .receive_all(&dest)
        .expect_err("oversized file must be refused");
    assert!(err.to_string().contains("more than the 10 bytes"), "{err}");
    drop(client);
    peer.join().unwrap();
    let saves = dest.join("saves");
    assert!(!saves.join(".save.bin.part").exists(), ".part left behind");
    assert!(!saves.join("save.bin").exists());
}

#[test]
fn a_transfer_cut_midway_leaves_no_part() {
    let dir = TempDir::new("ibfl2-cut");
    let (addr, peer) = spawn_fake_peer("135790", |chan, s| {
        let _ = chan.send_encrypted(s, &file_data(4));
        let _ = s.shutdown(std::net::Shutdown::Both);
    });
    let mut client = PeerClient::connect(addr, "135790", PeerClientOptions::default()).unwrap();
    let dest = dir.path().join("ipad");
    client
        .receive_all(&dest)
        .expect_err("a cut connection must fail");
    peer.join().unwrap();
    assert!(
        !dest.join("saves/.save.bin.part").exists(),
        ".part left behind"
    );
}
