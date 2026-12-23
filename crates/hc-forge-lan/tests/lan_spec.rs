//! Real integration test: one server thread bound on `0.0.0.0:0`, real TCP clients on
//! `127.0.0.1`, two 5 MiB games, a fault-injecting proxy that cuts the transfer in the middle, a
//! resumed download, SHA-256 comparison, and malformed frames refused by the server.
//!
//! Run with the output visible:
//!
//! ```text
//! cargo test -p hc-forge-lan --test lan_spec --release -- --nocapture
//! ```

use std::fs;
use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use hc_forge_lan::crc::crc32;
use hc_forge_lan::proto::{CAPS, Frame, GetRequest, Hello, Kind, MAX_FRAME_PAYLOAD};
use hc_forge_lan::server::DEFAULT_MAX_RANGE;
use hc_forge_lan::{Client, Server, ServerOptions, hex, sha256_file};

const MIB: usize = 1024 * 1024;
const GAME_SIZE: usize = 5 * MIB;
const GAME_A: &str = "0100AAAAAAAAAAAA";
const GAME_B: &str = "0100BBBBBBBBBBBB";

fn workdir() -> PathBuf {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let p = std::env::temp_dir().join(format!("hc-forge-lan-it-{}-{stamp}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    fs::create_dir_all(&p).unwrap();
    p
}

/// Deterministic, non-repeating bytes so a byte shifted by one is visible in the hash.
fn pattern(seed: u64, len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(len);
    let mut x = seed | 1;
    while out.len() < len {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        out.extend_from_slice(&x.to_le_bytes());
    }
    out.truncate(len);
    out
}

fn make_game(root: &Path, id: &str, name: &str, version: &str, bytes: &[u8]) {
    let dir = root.join(id);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("game.tsv"),
        format!("title_id\t{id}\nname\t{name}\nversion\t{version}\n"),
    )
    .unwrap();
    assert_eq!(bytes.len(), GAME_SIZE);
    fs::write(dir.join("framework"), bytes).unwrap();
}

/// A TCP proxy that forwards both ways and closes both sockets once `cut_after` bytes have been
/// sent server -> client. This is a real link cut: the client sees EOF in the middle of a frame.
fn spawn_cut_proxy(upstream: SocketAddr, cut_after: u64) -> (SocketAddr, thread::JoinHandle<u64>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = thread::spawn(move || {
        let (client, _) = listener.accept().unwrap();
        let server = TcpStream::connect(upstream).unwrap();
        client.set_nodelay(true).ok();
        server.set_nodelay(true).ok();
        let mut c2s_in = client.try_clone().unwrap();
        let mut c2s_out = server.try_clone().unwrap();
        let upstream_thread = thread::spawn(move || {
            let _ = std::io::copy(&mut c2s_in, &mut c2s_out);
            let _ = c2s_out.shutdown(Shutdown::Write);
        });

        let mut s2c_in = server.try_clone().unwrap();
        let mut s2c_out = client.try_clone().unwrap();
        let mut buf = [0u8; 32 * 1024];
        let mut forwarded = 0u64;
        loop {
            match s2c_in.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if s2c_out.write_all(&buf[..n]).is_err() {
                        break;
                    }
                    forwarded += n as u64;
                    if forwarded >= cut_after {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        let _ = client.shutdown(Shutdown::Both);
        let _ = server.shutdown(Shutdown::Both);
        let _ = upstream_thread.join();
        forwarded
    });
    (addr, handle)
}

fn raw_client(addr: SocketAddr) -> TcpStream {
    let s = TcpStream::connect(addr).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    s.set_write_timeout(Some(Duration::from_secs(2))).unwrap();
    s
}

fn header(kind: u8, version: u16, len: u32, crc: u32, magic: &[u8; 8]) -> [u8; 20] {
    let mut h = [0u8; 20];
    h[0..8].copy_from_slice(magic);
    h[8] = kind;
    h[9] = 0;
    h[10..12].copy_from_slice(&version.to_le_bytes());
    h[12..16].copy_from_slice(&len.to_le_bytes());
    h[16..20].copy_from_slice(&crc.to_le_bytes());
    h
}

/// Reads until the server closes. Returns (bytes read, elapsed).
fn read_until_close(mut s: TcpStream) -> (usize, Duration) {
    let start = Instant::now();
    let mut buf = [0u8; 4096];
    let mut total = 0;
    loop {
        match s.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => total += n,
            Err(_) => break,
        }
        if total > 64 * 1024 {
            break;
        }
    }
    (total, start.elapsed())
}

#[test]
fn lan_transfer_resume_and_malformed_refusal() {
    let tmp = workdir();
    let games = tmp.join("games");
    let dest = tmp.join("downloaded");
    fs::create_dir_all(&games).unwrap();

    let bytes_a = pattern(0xA5A5_0101, GAME_SIZE);
    let bytes_b = pattern(0x5A5A_0202, GAME_SIZE);
    make_game(&games, GAME_A, "Game Alpha", "1.0.0", &bytes_a);
    make_game(&games, GAME_B, "Game Beta", "2.1.0", &bytes_b);
    let sha_a = sha256_file(&games.join(GAME_A).join("framework")).unwrap();
    let sha_b = sha256_file(&games.join(GAME_B).join("framework")).unwrap();

    let opts = ServerOptions {
        server_name: "integration-mac".into(),
        server_version: "0.1.0-test".into(),
        verbose: true,
        ..Default::default()
    };
    let server = Server::bind_with_options(&games, "0.0.0.0:0".parse().unwrap(), opts).unwrap();
    let bound = server.local_addr();
    assert!(
        bound.ip().is_unspecified(),
        "production binding is 0.0.0.0, got {bound}"
    );
    let addr = format!("127.0.0.1:{}", bound.port());
    println!("1. server bound on {bound} (0.0.0.0, ephemeral port), reachable at {addr}");
    let handle = server.spawn().unwrap();

    // ---- LIST -------------------------------------------------------------------------------
    let mut client = Client::connect(&addr).unwrap();
    println!(
        "2. HELLO accepted: server {:?} v{}, client caps {:#x}",
        client.server().name,
        client.server().version,
        CAPS
    );
    let list = client.list().unwrap();
    assert_eq!(list.len(), 2, "LIST must announce exactly the two games");
    println!("   LIST -> {} games", list.len());
    for g in &list {
        println!(
            "   {}  v{}  {} bytes  {}  sha256={}",
            g.title_id,
            g.version,
            g.size,
            g.name,
            hex(g.sha256.unwrap())
        );
    }
    let a = list.iter().find(|g| g.title_id == GAME_A).unwrap();
    let b = list.iter().find(|g| g.title_id == GAME_B).unwrap();
    assert_eq!(a.size, GAME_SIZE as u64);
    assert_eq!(a.sha256, Some(sha_a));
    assert_eq!(b.size, GAME_SIZE as u64);
    assert_eq!(b.sha256, Some(sha_b));

    // ---- GET, cut in the middle, resume ------------------------------------------------------
    let (proxy_addr, proxy_thread) = spawn_cut_proxy(
        format!("127.0.0.1:{}", bound.port()).parse().unwrap(),
        2 * MIB as u64 + 384 * 1024,
    );
    let mut cut_client = Client::connect(&format!("{proxy_addr}")).unwrap();
    let err = cut_client.download(GAME_A, &dest).unwrap_err();
    let forwarded = proxy_thread.join().unwrap();
    println!(
        "3. cut proxy forwarded {forwarded} bytes server->client then closed; client error: {err}"
    );
    assert!(
        err.is_retryable(),
        "a cut link must be retryable, got {err:?}"
    );
    let part = dest.join(GAME_A).join("framework.part");
    let part_len = fs::metadata(&part).unwrap().len();
    println!("   partial file {} = {part_len} bytes", part.display());
    assert!(
        part_len > 0 && part_len < GAME_SIZE as u64,
        "part must be a real prefix"
    );
    assert!(
        !dest.join(GAME_A).join("framework").exists(),
        "no final name before verification"
    );
    assert_eq!(
        &bytes_a[..part_len as usize],
        &fs::read(&part).unwrap()[..],
        "the part is a byte-exact prefix"
    );

    let mut resume_client = Client::connect(&addr).unwrap();
    let report = resume_client.download(GAME_A, &dest).unwrap();
    println!(
        "4. resumed on a NEW connection at offset {part_len}: resumed_from={}, fetched={}, chunks={}",
        report.resumed_from, report.bytes_fetched, report.chunks
    );
    assert_eq!(
        report.resumed_from, part_len,
        "resume offset is the .part length"
    );
    assert_eq!(
        report.bytes_fetched,
        GAME_SIZE as u64 - part_len,
        "no byte fetched twice"
    );
    assert!(
        report.verified,
        "LIST announced a sha256, so the client must verify it"
    );
    assert!(!part.exists(), ".part was renamed");
    let got_a = fs::read(&report.path).unwrap();
    assert_eq!(got_a.len(), GAME_SIZE);
    assert_eq!(sha256_file(&report.path).unwrap(), sha_a);
    assert_eq!(got_a, bytes_a, "downloaded bytes equal the served file");
    println!(
        "   final {} = {} bytes, sha256 {} == LIST {}",
        report.path.display(),
        got_a.len(),
        hex(sha_a),
        hex(a.sha256.unwrap())
    );

    // ---- a part of another version of the file: fetched again from the start in the same call --
    fs::remove_file(&report.path).unwrap();
    fs::write(&part, vec![0x5Au8; MIB]).unwrap();
    let again = resume_client.download(GAME_A, &dest).unwrap();
    assert_eq!(again.resumed_from, 0);
    assert_eq!(fs::read(&again.path).unwrap(), bytes_a);

    // ---- second game, full 4 MiB chunking ----------------------------------------------------
    let report_b = resume_client.download(GAME_B, &dest).unwrap();
    println!(
        "5. game B downloaded fresh: resumed_from={}, fetched={}, chunks={} (5 MiB at 4 MiB/chunk)",
        report_b.resumed_from, report_b.bytes_fetched, report_b.chunks
    );
    assert_eq!(report_b.resumed_from, 0);
    assert_eq!(report_b.bytes_fetched, GAME_SIZE as u64);
    assert_eq!(report_b.chunks, 2, "5 MiB is two GETs: 4 MiB + 1 MiB");
    assert_eq!(sha256_file(&report_b.path).unwrap(), sha_b);
    assert_eq!(fs::read(&report_b.path).unwrap(), bytes_b);

    // ---- verify ------------------------------------------------------------------------------
    let v = resume_client.verify(GAME_B, &report_b.path).unwrap();
    println!(
        "6. verify({}) -> {} (actual {})",
        report_b.path.file_name().unwrap().to_string_lossy(),
        v.ok,
        hex(v.actual)
    );
    assert!(v.ok);
    let corrupt = tmp.join("corrupt.bin");
    let mut bad = bytes_b.clone();
    bad[GAME_SIZE / 2] ^= 0xFF;
    fs::write(&corrupt, &bad).unwrap();
    let v_bad = resume_client.verify(GAME_B, &corrupt).unwrap();
    println!(
        "   verify(corrupted copy) -> {} (expected mismatch)",
        v_bad.ok
    );
    assert!(!v_bad.ok, "a flipped byte must fail verification");

    // ---- GET ranges are exact ----------------------------------------------------------------
    let mut range_client = Client::connect(&addr).unwrap();
    range_client.list().unwrap();
    // Asked through the public frame API: bytes [1000, 1000+1234) of game A.
    let mut raw = raw_client(format!("127.0.0.1:{}", bound.port()).parse().unwrap());
    Frame::hello(&Hello {
        name: "range-test".into(),
        version: "0".into(),
        caps: CAPS,
    })
    .unwrap()
    .write_to(&mut raw)
    .unwrap();
    assert_eq!(Frame::read_from(&mut raw).unwrap().kind, Kind::HelloAck);
    Frame::get(&GetRequest {
        title_id: GAME_A.into(),
        offset: 1000,
        length: 1234,
    })
    .unwrap()
    .write_to(&mut raw)
    .unwrap();
    let mut collected = Vec::new();
    loop {
        let f = Frame::read_from(&mut raw).unwrap();
        match f.kind {
            Kind::Data => {
                let d = hc_forge_lan::proto::Data::decode(&f.payload).unwrap();
                assert_eq!(d.offset, 1000 + collected.len() as u64);
                collected.extend_from_slice(&d.bytes);
            }
            Kind::End => {
                let e = hc_forge_lan::proto::End::decode(&f.payload).unwrap();
                assert_eq!(e.bytes, 1234);
                assert!(!e.complete, "a 1234-byte range does not reach EOF");
                assert_eq!(e.total, GAME_SIZE as u64);
                break;
            }
            other => panic!("unexpected {}", other.as_str()),
        }
    }
    assert_eq!(collected, bytes_a[1000..2234]);
    println!(
        "7. GET offset=1000 length=1234 -> {} exact bytes, END.complete=false",
        collected.len()
    );

    // ---- malformed frames --------------------------------------------------------------------
    let up: SocketAddr = format!("127.0.0.1:{}", bound.port()).parse().unwrap();

    let mut s = raw_client(up);
    let bad_magic = header(Kind::List as u8, 1, 0, 0, b"XBFL0001");
    s.write_all(&bad_magic).unwrap();
    let (n, elapsed) = read_until_close(s);
    println!("8. bad magic       -> server closed after {n} reply bytes in {elapsed:?}");

    let mut s = raw_client(up);
    let payload = b"junk";
    let bad_crc = header(
        Kind::List as u8,
        1,
        payload.len() as u32,
        crc32(payload) ^ 0xFFFF_FFFF,
        &hc_forge_lan::MAGIC,
    );
    s.write_all(&bad_crc).unwrap();
    s.write_all(payload).unwrap();
    let (n, elapsed) = read_until_close(s);
    println!("   bad CRC32        -> server closed after {n} reply bytes in {elapsed:?}");

    let mut s = raw_client(up);
    let oversized = header(
        Kind::List as u8,
        1,
        (MAX_FRAME_PAYLOAD + 1) as u32,
        0,
        &hc_forge_lan::MAGIC,
    );
    s.write_all(&oversized).unwrap();
    let (n, elapsed) = read_until_close(s);
    println!(
        "   declared {}-byte payload (> {} cap) -> closed after {n} bytes in {elapsed:?} without waiting for it",
        MAX_FRAME_PAYLOAD + 1,
        MAX_FRAME_PAYLOAD
    );
    assert!(
        elapsed < Duration::from_secs(2),
        "the header alone must be enough to refuse"
    );

    // ---- server survived all three -----------------------------------------------------------
    let mut after = Client::connect(&addr).unwrap();
    let again = after.list().unwrap();
    println!(
        "9. after the malformed frames, a normal LIST still returns {} games",
        again.len()
    );
    assert_eq!(again.len(), 2);

    // ---- ping the server's own limits --------------------------------------------------------
    assert_eq!(DEFAULT_MAX_RANGE, 64 * MIB as u64);
    handle.join().unwrap();
    println!("10. server stopped cleanly");

    fs::remove_dir_all(&tmp).unwrap();
}
