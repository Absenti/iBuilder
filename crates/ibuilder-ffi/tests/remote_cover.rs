//! The cover of a game that is only on a source, read from the head of its file: on synthetic `.nsp` and `.xci` (a 30 MB container whose control NCA is sealed with test keys,
//! padded with a program NCA that must never be touched), through the same caching, budgeted reader the SFTP and LAN doors use. What each case must say: the icon and the title,
//! how little was fetched, `needs keys` without `prod.keys`, a plain failure with the wrong key, `over budget` when the budget is too small, no icon when the control carries none.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use hc_vfs::ctr::Ctr;
use hc_vfs::testgen::{self, Section};
use ibuilder_ffi::remote_cover::{
    Item, Outcome, Stats, cached, file_title_id, ibuilder_file_title_id, parse_items, read_cover,
    run_batch,
};

fn jpeg(n: usize) -> Vec<u8> {
    let mut v = vec![0xFF, 0xD8];
    v.extend((0..n).map(|i| (i.wrapping_mul(31) >> 3) as u8));
    v.extend([0xFF, 0xD9]);
    v
}

fn seal(_: usize, start: u64, buf: &mut [u8]) {
    Ctr::decrypt(&testgen::CONTENT_KEY, 0, start, buf)
}

/// A control NCA that carries `control.nacp` and (when given) `icon_AmericanEnglish.dat`.
fn control(icon: Option<&[u8]>) -> Vec<u8> {
    let mut files = vec![("control.nacp", vec![7u8; 0x4000])];
    if let Some(i) = icon {
        files.push(("icon_AmericanEnglish.dat", i.to_vec()));
        files.push(("icon_French.dat", b"FR".to_vec()));
    }
    let image = testgen::romfs(&files, &[]);
    let pad = 0x1000u64;
    let mut plain = vec![0u8; pad as usize];
    plain.extend_from_slice(&image);
    let sections = [
        Section {
            fs_type: 1,
            encryption: 3,
            upper: 0,
            ivfc: None,
            patch_info: None,
            compression: None,
            plain: testgen::pfs0(&[("control.cnmt", vec![0u8; 4])]),
        },
        Section {
            fs_type: 0,
            encryption: 3,
            upper: 0,
            ivfc: Some(testgen::ivfc(pad, image.len() as u64)),
            patch_info: None,
            compression: None,
            plain,
        },
    ];
    testgen::nca(2, &sections, &seal)
}

fn nsp(icon: Option<&[u8]>) -> Vec<u8> {
    testgen::pfs0(&[
        (
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.nca",
            vec![0x5A; 30_000_000],
        ), // the programme: never touched
        (
            "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb.cnmt.nca",
            vec![0x33; 4096],
        ), // a small NCA that is not readable
        ("cccccccccccccccccccccccccccccccc.nca", control(icon)),
        ("cccccccccccccccccccccccccccccccc.tik", vec![0u8; 0x2C0]),
    ])
}

fn xci(icon: Option<&[u8]>) -> Vec<u8> {
    testgen::xci(&[
        (
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.nca",
            vec![0x5A; 30_000_000],
        ),
        ("cccccccccccccccccccccccccccccccc.nca", control(icon)),
    ])
}

/// The reader over an in-memory file, counting nothing itself: the caching layer counts.
fn reader(file: Vec<u8>, budget: u64) -> (Box<dyn ibuilder_nup::ReadAt>, Arc<Stats>) {
    let file = Arc::new(file);
    let size = file.len() as u64;
    let (r, stats) = cached(
        size,
        budget,
        Box::new(move |off, len| {
            let end = (off as usize + len).min(file.len());
            Ok(file[off as usize..end].to_vec())
        }),
    );
    (Box::new(r), stats)
}

#[test]
fn nsp_and_xci_covers_without_the_program() {
    let keys = testgen::keys();
    let icon = jpeg(60_000);
    for (what, file, ext) in [
        ("nsp", nsp(Some(&icon)), "nsp"),
        ("xci", xci(Some(&icon)), "xci"),
    ] {
        let total = file.len();
        let (src, stats) = reader(file, 4 << 20);
        match read_cover(src, &stats, ext, Some(&keys)) {
            Outcome::Icon {
                jpeg: got,
                title_id,
            } => {
                assert!(got == icon, "{what}: the icon, byte for byte");
                assert_eq!(
                    title_id,
                    testgen::TITLE,
                    "{what}: the title the control NCA names"
                );
            }
            other => panic!("{what}: {other:?}"),
        }
        let fetched = stats.fetched.load(Ordering::Relaxed);
        assert!(
            fetched < 400_000,
            "{what}: {fetched} bytes fetched of {total}"
        );
        assert!(
            stats.requests.load(Ordering::Relaxed) <= 12,
            "{what}: {} requests",
            stats.requests.load(Ordering::Relaxed)
        );
        assert!(!stats.over_budget.load(Ordering::Relaxed));
    }
}

#[test]
fn no_keys_wrong_keys_budget_and_no_icon() {
    let keys = testgen::keys();
    let icon = jpeg(60_000);

    // an .nsp without prod.keys: nothing is read at all
    let (src, stats) = reader(nsp(Some(&icon)), 4 << 20);
    assert_eq!(read_cover(src, &stats, "nsp", None), Outcome::NeedsKeys);
    assert_eq!(stats.fetched.load(Ordering::Relaxed), 0);

    // another header_key: no NCA is readable, said in words (and no key is in the text)
    let wrong = hc_keys::Keys::parse(&format!("{} = {}\n", "header_key", "ab".repeat(32))).unwrap();
    let (src, stats) = reader(nsp(Some(&icon)), 4 << 20);
    match read_cover(src, &stats, "nsp", Some(&wrong)) {
        Outcome::Failed(why) => {
            assert!(why.contains("header_key") && !why.contains("abab"), "{why}")
        }
        other => panic!("{other:?}"),
    }

    // a budget smaller than one block: over budget, flagged
    let (src, stats) = reader(nsp(Some(&icon)), 8 * 1024);
    assert_eq!(
        read_cover(src, &stats, "nsp", Some(&keys)),
        Outcome::OverBudget
    );
    assert!(stats.over_budget.load(Ordering::Relaxed));
    // a budget that holds the headers but not the control section
    let (src, stats) = reader(nsp(Some(&icon)), 100 * 1024);
    assert_eq!(
        read_cover(src, &stats, "nsp", Some(&keys)),
        Outcome::OverBudget
    );
    assert!(
        stats.fetched.load(Ordering::Relaxed) <= 100 * 1024,
        "the budget is never exceeded"
    );

    // a control NCA with no icon
    let (src, stats) = reader(nsp(None), 4 << 20);
    assert!(matches!(
        read_cover(src, &stats, "nsp", Some(&keys)),
        Outcome::NoIcon(_)
    ));

    // a file that is not a container
    let (src, stats) = reader(vec![0u8; 100_000], 4 << 20);
    assert!(matches!(
        read_cover(src, &stats, "nsp", Some(&keys)),
        Outcome::Failed(_)
    ));
    // a .nup that is not one
    let (src, stats) = reader(vec![0u8; 100_000], 4 << 20);
    assert!(matches!(
        read_cover(src, &stats, "nup", None),
        Outcome::Failed(_)
    ));
}

#[test]
fn a_batch_writes_covers_and_says_what_happened() {
    let dir: PathBuf =
        std::env::temp_dir().join(format!("ibuilder-cover-batch-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let keys = testgen::keys();
    let icon = jpeg(50_000);
    let files = [
        ("good", nsp(Some(&icon))),
        ("noicon", nsp(None)),
        ("gone", nsp(Some(&icon))),
    ];
    let items = parse_items(
        "good\t/g.nsp\t0\tnsp\nnoicon\t/n.nsp\t0\tNSP\ngone\t/x.nsp\t0\tnsp\n../evil\t/e.nsp\t0\tnsp\nshort\tline\n",
    );
    assert_eq!(
        items.len(),
        3,
        "a key that is a path, and a short line, are dropped"
    );
    type BoxFetch = Box<dyn FnMut(u64, usize) -> std::io::Result<Vec<u8>> + Send>;
    let mut open = |it: &Item| -> Result<(BoxFetch, u64), String> {
        let f = match it.key.as_str() {
            "good" => files[0].1.clone(),
            "noicon" => files[1].1.clone(),
            _ => return Err("SFTP : No such file".into()),
        };
        let size = f.len() as u64;
        Ok((
            Box::new(move |off, len| {
                Ok(f[off as usize..(off as usize + len).min(f.len())].to_vec())
            }),
            size,
        ))
    };
    let text = run_batch(&items, Some(&keys), &dir, 4 << 20, &|| false, &mut open);
    let lines: Vec<Vec<&str>> = text.lines().map(|l| l.split('\t').collect()).collect();
    assert_eq!(lines.len(), 3, "{text}");
    assert_eq!((lines[0][0], lines[0][1]), ("good", "icon"));
    assert_eq!(lines[0][4], format!("{:016X}", testgen::TITLE));
    assert_eq!((lines[1][0], lines[1][1]), ("noicon", "none"));
    assert_eq!((lines[2][0], lines[2][1]), ("gone", "failed"));
    assert!(lines[2][5].contains("No such file"));
    assert!(std::fs::read(dir.join("good.jpg")).unwrap() == icon);
    assert!(!dir.join("noicon.jpg").exists() && !dir.join("gone.jpg").exists());
    assert!(
        std::fs::read_dir(&dir).unwrap().all(|e| !e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .ends_with(".tmp")),
        "no temporary file is left"
    );

    // without prod.keys an .nsp costs no connection at all
    let mut never_open =
        |_: &Item| -> Result<(BoxFetch, u64), String> { panic!("no transport needed") };
    let text = run_batch(&items, None, &dir, 4 << 20, &|| false, &mut never_open);
    assert_eq!(text.lines().count(), 3);
    assert!(
        text.lines().all(|l| l.split('\t').nth(1) == Some("keys")),
        "{text}"
    );

    // a cancel between games stops the pass
    let text = run_batch(&items, Some(&keys), &dir, 4 << 20, &|| true, &mut open);
    assert!(text.is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn remote_exefs_prebuild_downloads_only_exefs() {
    let dir: PathBuf =
        std::env::temp_dir().join(format!("ibuilder-remote-exefs-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let keys = testgen::keys();
    let rom = testgen::romfs(&[("big.bin", vec![0x77u8; 256 * 1024])], &[]);
    let nsp_bytes = testgen::pfs0(&[(
        "00000000000000000000000000000000.nca",
        testgen::program_nca(testgen::exefs(b"NSO0_MAIN"), &rom),
    )]);
    let size = nsp_bytes.len() as u64;
    let fetch: ibuilder_ffi::remote_cover::Fetch = Box::new(move |off, len| {
        Ok(nsp_bytes[off as usize..(off as usize + len).min(nsp_bytes.len())].to_vec())
    });
    let rep =
        ibuilder_ffi::remote_cover::fetch_remote_exefs(size, "nsp", &keys, &dir, 1 << 20, fetch)
            .unwrap();
    assert!(rep.files.contains(&"main".to_string()));
    assert!(rep.bytes_fetched < size);
    assert!(dir.join("ExeFS/main").is_file());
    let _ = std::fs::remove_dir_all(&dir);
}

/// The LAN door: a real HyperForge server on loopback serves a 30 MB `.nsp`; `ibuilder_lan_covers` reads its icon with ranged `GET`s and writes the cover.
#[test]
fn lan_door_reads_a_cover_with_ranged_gets() {
    use std::ffi::{CStr, CString};
    let root = std::env::temp_dir().join(format!("ibuilder-cover-lan-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let id = "0100AAAAAAAAAAAA";
    let game = root.join("games").join(id);
    std::fs::create_dir_all(&game).unwrap();
    std::fs::write(
        game.join("game.tsv"),
        format!("title_id\t{id}\nname\tLan Game\nversion\t1.0\npayload\tLan Game.nsp\n"),
    )
    .unwrap();
    let icon = jpeg(40_000);
    let file = nsp(Some(&icon));
    std::fs::write(game.join("Lan Game.nsp"), &file).unwrap();
    let keys_file = root.join("keys.txt");
    std::fs::write(&keys_file, testgen::keys_text()).unwrap();

    let server = hc_forge_lan::Server::bind(root.join("games")).unwrap();
    let addr = format!("127.0.0.1:{}", server.local_addr().port());
    let handle = server.spawn().unwrap();

    let call = |keys: Option<&std::path::Path>| -> (i32, String) {
        let c = |s: &str| CString::new(s).unwrap();
        let (a, items, out) = (
            c(&addr),
            c(&format!("lan\t{id}\t{}\tnsp\n", file.len())),
            c(root.join("out").to_str().unwrap()),
        );
        let keys_c = keys.map(|k| c(k.to_str().unwrap()));
        let mut buf = vec![0 as std::os::raw::c_char; 4096];
        // SAFETY: NUL-terminated strings that outlive the call; NULL cancel; a buffer of the capacity given.
        let rc = unsafe {
            ibuilder_ffi::remote_cover::ibuilder_lan_covers(
                a.as_ptr(),
                items.as_ptr(),
                keys_c
                    .as_ref()
                    .map(|k| k.as_ptr())
                    .unwrap_or(std::ptr::null()),
                out.as_ptr(),
                0,
                std::ptr::null_mut(),
                buf.as_mut_ptr(),
                buf.len() as i32,
            )
        };
        // SAFETY: NUL-terminated by the call.
        (
            rc,
            unsafe { CStr::from_ptr(buf.as_ptr()) }
                .to_string_lossy()
                .into_owned(),
        )
    };
    let (rc, text) = call(Some(&keys_file));
    assert!(rc >= 0, "{rc}");
    let f: Vec<&str> = text.lines().next().unwrap().split('\t').collect();
    assert_eq!((f[0], f[1]), ("lan", "icon"), "{text}");
    assert!(
        f[2].parse::<u64>().unwrap() < 400_000,
        "the head, not the 30 MB: {text}"
    );
    assert!(std::fs::read(root.join("out/lan.jpg")).unwrap() == icon);
    // without prod.keys: said so, no connection needed
    let (rc, text) = call(None);
    assert!(rc >= 0);
    assert!(text.starts_with("lan\tkeys\t0\t"), "{text}");
    handle.join().unwrap();
    let _ = std::fs::remove_dir_all(&root);
}

/// A cancel that comes while a game is being read: the read stops, the game has no line (it is read again later), the pass ends, and what came before stays.
#[test]
fn a_cancel_mid_game_keeps_what_came_before_and_reports_nothing_for_the_game() {
    use std::sync::atomic::AtomicBool;
    let dir: PathBuf =
        std::env::temp_dir().join(format!("ibuilder-cover-midcancel-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let keys = testgen::keys();
    let icon = jpeg(30_000);
    let good = nsp(Some(&icon));
    let items = parse_items("good\t/g.nsp\t0\tnsp\ncut\t/c.nsp\t0\tnsp\nlater\t/l.nsp\t0\tnsp\n");
    let flag = Arc::new(AtomicBool::new(false));
    type BoxFetch = Box<dyn FnMut(u64, usize) -> std::io::Result<Vec<u8>> + Send>;
    let mut opened = Vec::new();
    let f2 = flag.clone();
    let mut open = |it: &Item| -> Result<(BoxFetch, u64), String> {
        opened.push(it.key.clone());
        let f = good.clone();
        let size = f.len() as u64;
        let cut = it.key == "cut";
        let flag = f2.clone();
        Ok((
            Box::new(move |off, len| {
                if cut {
                    // the transport stops under the cancel, as the LAN read does
                    flag.store(true, Ordering::Relaxed);
                    return Err(std::io::Error::other("lecture annulée"));
                }
                Ok(f[off as usize..(off as usize + len).min(f.len())].to_vec())
            }),
            size,
        ))
    };
    let text = run_batch(
        &items,
        Some(&keys),
        &dir,
        4 << 20,
        &|| flag.load(Ordering::Relaxed),
        &mut open,
    );
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 1, "{text}");
    assert!(lines[0].starts_with("good\ticon\t"), "{text}");
    assert!(std::fs::read(dir.join("good.jpg")).unwrap() == icon);
    assert!(!dir.join("cut.jpg").exists() && !dir.join("later.jpg").exists());
    assert_eq!(
        opened,
        ["good", "cut"],
        "nothing after the cancel is opened"
    );

    // a real failure without a cancel is still reported
    let mut failing = |_: &Item| -> Result<(BoxFetch, u64), String> {
        Ok((
            Box::new(|_, _| Err(std::io::Error::other("connexion perdue"))),
            1 << 20,
        ))
    };
    let text = run_batch(
        &items[..1],
        Some(&keys),
        &dir,
        4 << 20,
        &|| false,
        &mut failing,
    );
    assert!(text.starts_with("good\tfailed\t"), "{text}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The LAN door against a server that answers the first game, then stalls half-way through a ranged `GET` of the second: once the cancel flag is set the call returns
/// within well under the 60 s read timeout, with the first game's line and cover, nothing for the stalled game, and no request for the third.
#[test]
fn lan_door_cancel_stops_a_range_stalled_mid_response() {
    use hc_forge_lan::proto::{CAPS, End, Frame, GetRequest, Hello, Kind};
    use std::ffi::{CStr, CString};
    use std::sync::atomic::AtomicI32;
    use std::time::{Duration, Instant};

    const GOOD: &str = "0100AAAAAAAAAAAA";
    const STALL: &str = "0100BBBBBBBBBBBB";
    const LATER: &str = "0100CCCCCCCCCCCC";
    let root =
        std::env::temp_dir().join(format!("ibuilder-cover-lan-stall-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let out = root.join("out");
    let keys_file = root.join("keys.txt");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(&keys_file, testgen::keys_text()).unwrap();
    let icon = jpeg(30_000);
    let file = Arc::new(nsp(Some(&icon)));
    let size = file.len();

    let cancel = Arc::new(AtomicI32::new(0));
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (srv_file, srv_cancel) = (file.clone(), cancel.clone());
    let server = std::thread::spawn(move || -> (Vec<String>, Option<Instant>) {
        let (mut s, _) = listener.accept().unwrap();
        let hello = Frame::read_from(&mut s).unwrap();
        assert_eq!(hello.kind, Kind::Hello);
        Frame::hello_ack(&Hello {
            name: "stalling".into(),
            version: "1".into(),
            caps: CAPS,
        })
        .unwrap()
        .write_to(&mut s)
        .unwrap();
        let mut asked = Vec::new();
        let mut cancelled_at = None;
        while let Ok(f) = Frame::read_from(&mut s) {
            assert_eq!(f.kind, Kind::Get);
            let req = GetRequest::decode(&f.payload).unwrap();
            asked.push(req.title_id.clone());
            let start = req.offset as usize;
            let end = (start + req.length as usize).min(srv_file.len());
            if req.title_id == STALL {
                // the first DATA frame of the range, then nothing: the client is blocked inside the response
                Frame::data(req.offset, &srv_file[start..start + 1024])
                    .unwrap()
                    .write_to(&mut s)
                    .unwrap();
                std::thread::sleep(Duration::from_millis(150));
                srv_cancel.store(1, Ordering::Relaxed);
                cancelled_at = Some(Instant::now());
                // hold the connection until the client shuts it down
                let mut buf = [0u8; 64];
                while let Ok(n) = std::io::Read::read(&mut s, &mut buf) {
                    if n == 0 {
                        break;
                    }
                }
                break;
            }
            let mut at = start;
            while at < end {
                let n = (end - at).min(256 * 1024);
                Frame::data(at as u64, &srv_file[at..at + n])
                    .unwrap()
                    .write_to(&mut s)
                    .unwrap();
                at += n;
            }
            Frame::end(&End {
                complete: end == srv_file.len(),
                eof: end == srv_file.len(),
                bytes: (end - start) as u64,
                total: srv_file.len() as u64,
                sha256: None,
            })
            .unwrap()
            .write_to(&mut s)
            .unwrap();
        }
        (asked, cancelled_at)
    });

    let c = |s: &str| CString::new(s).unwrap();
    let (a, items, out_c, keys_c) = (
        c(&addr.to_string()),
        c(&format!(
            "good\t{GOOD}\t{size}\tnsp\nstall\t{STALL}\t{size}\tnsp\nlater\t{LATER}\t{size}\tnsp\n"
        )),
        c(out.to_str().unwrap()),
        c(keys_file.to_str().unwrap()),
    );
    let mut buf = vec![0 as std::os::raw::c_char; 4096];
    // SAFETY: NUL-terminated strings and a cancel int that outlive the call; a buffer of the capacity given.
    let rc = unsafe {
        ibuilder_ffi::remote_cover::ibuilder_lan_covers(
            a.as_ptr(),
            items.as_ptr(),
            keys_c.as_ptr(),
            out_c.as_ptr(),
            0,
            cancel.as_ptr(),
            buf.as_mut_ptr(),
            buf.len() as i32,
        )
    };
    let returned = Instant::now();
    let (asked, cancelled_at) = server.join().unwrap();
    // SAFETY: NUL-terminated by the call.
    let text = unsafe { CStr::from_ptr(buf.as_ptr()) }
        .to_string_lossy()
        .into_owned();
    let cancelled_at = cancelled_at.expect("the server stalled the second game");
    let lag = returned.saturating_duration_since(cancelled_at);
    assert!(
        lag < Duration::from_secs(2),
        "the call waited {lag:?} after the cancel (the read timeout is 60 s)"
    );
    assert!(rc >= 0, "a cancel is not an error code: {rc}");
    assert_eq!(rc as usize, text.len(), "{text}");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(
        lines.len(),
        1,
        "only the game finished before the cancel: {text}"
    );
    assert!(lines[0].starts_with("good\ticon\t"), "{text}");
    assert!(
        std::fs::read(out.join("good.jpg")).unwrap() == icon,
        "the cover written before stays"
    );
    assert!(!out.join("stall.jpg").exists() && !out.join("later.jpg").exists());
    assert!(asked.iter().any(|t| t == GOOD) && asked.iter().any(|t| t == STALL));
    assert!(
        !asked.iter().any(|t| t == LATER),
        "no request after the cancel: {asked:?}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

fn keys_with_titlekek() -> (hc_keys::Keys, [u8; 16]) {
    let mk0 = [0x33u8; 16];
    let tsrc = [0x44u8; 16];
    let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
    let text = format!(
        "{}{} = {}\n{} = {}\n",
        testgen::keys_text(),
        "master_key_00",
        hex(&mk0),
        "titlekek_source",
        hex(&tsrc),
    );
    let keys = hc_keys::Keys::parse(&text).unwrap();
    let tkek = keys.titlekek(0).unwrap();
    (keys, tkek)
}

fn patch_nca_header(nca: &mut [u8], f: impl FnOnce(&mut [u8])) {
    let xts = hc_vfs::xts::Xts::new(&testgen::HEADER_KEY);
    let hdr = &mut nca[..hc_vfs::nca::HEADER_LEN];
    xts.decrypt(0, hdr);
    f(hdr);
    xts.encrypt(0, hdr);
}

fn make_ticket(enc_title_key: [u8; 16], personalized: bool) -> Vec<u8> {
    let mut t = vec![0u8; 0x2C0];
    // Real eShop tickets carry the ASCII issuer string at 0x140 ("Root-CA..."), so t[0x141] is 'o'
    // (0x6f), while TitleKeyType sits at 0x281 (0x140 signature + 0x141 body offset, C2-G-1.8).
    let issuer = b"Root-CA00000003-XS00000020";
    t[0x140..0x140 + issuer.len()].copy_from_slice(issuer);
    t[0x180..0x190].copy_from_slice(&enc_title_key);
    t[0x281] = u8::from(personalized);
    t
}

fn control_with_key(icon: &[u8], key: [u8; 16], rights_id: [u8; 16]) -> Vec<u8> {
    let files = vec![
        ("control.nacp", vec![7u8; 0x4000]),
        ("icon_AmericanEnglish.dat", icon.to_vec()),
    ];
    let image = testgen::romfs(&files, &[]);
    let pad = 0x1000u64;
    let mut plain = vec![0u8; pad as usize];
    plain.extend_from_slice(&image);
    let sections = [
        Section {
            fs_type: 1,
            encryption: 3,
            upper: 0,
            ivfc: None,
            patch_info: None,
            compression: None,
            plain: testgen::pfs0(&[("control.cnmt", vec![0u8; 4])]),
        },
        Section {
            fs_type: 0,
            encryption: 3,
            upper: 0,
            ivfc: Some(testgen::ivfc(pad, image.len() as u64)),
            patch_info: None,
            compression: None,
            plain,
        },
    ];
    let mut nca = testgen::nca(2, &sections, &|_, start, buf| {
        Ctr::decrypt(&key, 0, start, buf);
    });
    patch_nca_header(&mut nca, |hdr| {
        hdr[0x230..0x240].copy_from_slice(&rights_id);
    });
    nca
}

fn program_with_key(
    main_bytes: &[u8],
    key: [u8; 16],
    rights_id: [u8; 16],
    title_id: u64,
    generation: u8,
) -> Vec<u8> {
    let rom = testgen::romfs(&[("data.bin", vec![0x55u8; 8 * 1024])], &[]);
    let pad = 0x1000u64;
    let mut plain = vec![0u8; pad as usize];
    plain.extend_from_slice(&rom);
    let sections = [
        Section {
            fs_type: 1,
            encryption: 3,
            upper: 0,
            ivfc: None,
            patch_info: None,
            compression: None,
            plain: testgen::exefs(main_bytes),
        },
        Section {
            fs_type: 0,
            encryption: 3,
            upper: 0,
            ivfc: Some(testgen::ivfc(pad, rom.len() as u64)),
            patch_info: None,
            compression: None,
            plain,
        },
    ];
    let mut nca = testgen::nca(0, &sections, &|_, start, buf| {
        Ctr::decrypt(&key, 0, start, buf);
    });
    patch_nca_header(&mut nca, |hdr| {
        hdr[0x206] = generation;
        hdr[0x220] = generation;
        hdr[0x210..0x218].copy_from_slice(&title_id.to_le_bytes());
        hdr[0x230..0x240].copy_from_slice(&rights_id);
    });
    nca
}

#[test]
fn multi_ticket_cover_and_exefs_match_rights_id() {
    let (keys, tkek) = keys_with_titlekek();
    let enc_good = [0x9Au8; 16];
    let enc_decoy = [0x11u8; 16];
    let good_key = hc_keys::aes_kek(&tkek, &enc_good);

    let rights_decoy: [u8; 16] = [
        0x01, 0x00, 0xAA, 0xAA, 0x00, 0x00, 0x00, 0x00, 0, 0, 0, 0, 0, 0, 0, 1,
    ];
    let rights_good: [u8; 16] = [
        0x01, 0x00, 0xBB, 0xBB, 0x00, 0x00, 0x00, 0x00, 0, 0, 0, 0, 0, 0, 0, 2,
    ];
    let decoy_tik_name = "0100aaaa000000000000000000000001.tik";
    let good_tik_name = "0100bbbb000000000000000000000002.tik";

    let icon = jpeg(12_000);
    let ctrl = control_with_key(&icon, good_key, rights_good);
    let prog = program_with_key(
        b"NSO0_MATCHED_TIK",
        good_key,
        rights_good,
        testgen::TITLE,
        1,
    );

    // Put the decoy ticket BEFORE the real ticket: matching by rights id must skip the decoy.
    let container = testgen::pfs0(&[
        (decoy_tik_name, make_ticket(enc_decoy, false)),
        (good_tik_name, make_ticket(enc_good, false)),
        ("control.nca", ctrl),
        ("program.nca", prog),
    ]);

    // 1. Cover succeeds with the second (matching) ticket.
    let (src, stats) = reader(container.clone(), 4 << 20);
    match read_cover(src, &stats, "nsp", Some(&keys)) {
        Outcome::Icon { jpeg: got, .. } => assert_eq!(got, icon),
        other => panic!("expected Icon using matching ticket, got {other:?}"),
    }

    // 2. Remote ExeFS also selects the matching ticket.
    let dir = std::env::temp_dir().join(format!("ibuilder-multi-tik-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let size = container.len() as u64;
    let c2 = container.clone();
    let fetch: ibuilder_ffi::remote_cover::Fetch =
        Box::new(move |off, len| Ok(c2[off as usize..(off as usize + len).min(c2.len())].to_vec()));
    let rep =
        ibuilder_ffi::remote_cover::fetch_remote_exefs(size, "nsp", &keys, &dir, 1 << 20, fetch)
            .expect("fetch_remote_exefs should pick matching ticket");
    assert!(rep.files.contains(&"main".to_string()));
    assert_eq!(
        std::fs::read(dir.join("ExeFS/main")).unwrap(),
        b"NSO0_MATCHED_TIK"
    );
    let _ = std::fs::remove_dir_all(&dir);

    // 3. Two tickets where NEITHER matches rights_id must NOT fall back to an arbitrary ticket.
    let unmatched = testgen::pfs0(&[
        (decoy_tik_name, make_ticket(enc_decoy, false)),
        (
            "0100cccc000000000000000000000003.tik",
            make_ticket(enc_good, false),
        ),
        (
            "control.nca",
            control_with_key(&icon, good_key, rights_decoy.map(|b| b ^ 0xFF)),
        ),
    ]);
    let (src, stats) = reader(unmatched, 4 << 20);
    match read_cover(src, &stats, "nsp", Some(&keys)) {
        Outcome::NoIcon(msg) => assert!(msg.contains("sans ticket"), "{msg}"),
        other => panic!("expected NoIcon for unmatched multi-ticket, got {other:?}"),
    }
}

#[test]
fn remote_exefs_refuses_personalized_ticket() {
    let (keys, tkek) = keys_with_titlekek();
    let enc = [0x55u8; 16];
    let key = hc_keys::aes_kek(&tkek, &enc);
    let rights: [u8; 16] = [
        0x01, 0x00, 0xDD, 0xDD, 0x00, 0x00, 0x00, 0x00, 0, 0, 0, 0, 0, 0, 0, 4,
    ];
    let prog = program_with_key(b"NSO0_PERS", key, rights, testgen::TITLE, 1);
    let container = testgen::pfs0(&[
        (
            "0100dddd000000000000000000000004.tik",
            make_ticket(enc, true),
        ),
        ("program.nca", prog),
    ]);
    let dir = std::env::temp_dir().join(format!("ibuilder-pers-tik-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let size = container.len() as u64;
    let fetch: ibuilder_ffi::remote_cover::Fetch = Box::new(move |off, len| {
        Ok(container[off as usize..(off as usize + len).min(container.len())].to_vec())
    });
    let err =
        ibuilder_ffi::remote_cover::fetch_remote_exefs(size, "nsp", &keys, &dir, 1 << 20, fetch)
            .expect_err("personalized ticket must be refused");
    assert!(err.contains("personnalisé"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn remote_exefs_prefers_update_and_skips_empty_program_nca() {
    let keys = testgen::keys();
    let rom = testgen::romfs(&[("data.bin", vec![0x44u8; 4 * 1024])], &[]);
    let pad = 0x1000u64;
    let mut plain = vec![0u8; pad as usize];
    plain.extend_from_slice(&rom);

    // Program NCA 1 (listed FIRST): has ONLY a RomFS section, no ExeFS PartitionFS.
    let empty_exefs_prog = testgen::nca(
        0,
        &[Section {
            fs_type: 0,
            encryption: 3,
            upper: 0,
            ivfc: Some(testgen::ivfc(pad, rom.len() as u64)),
            patch_info: None,
            compression: None,
            plain: plain.clone(),
        }],
        &seal,
    );

    // Program NCA 2 (base, title_id ...000): older ExeFS.
    let base_prog = program_with_key(
        b"NSO0_OLD_BASE",
        testgen::CONTENT_KEY,
        [0u8; 16],
        0x0100_0000_0000_1000,
        1,
    );

    // Program NCA 3 (update, title_id ...800): newer ExeFS.
    let update_prog = program_with_key(
        b"NSO0_NEW_UPDATE",
        testgen::CONTENT_KEY,
        [0u8; 16],
        0x0100_0000_0000_1800,
        1,
    );

    let container = testgen::pfs0(&[
        ("01_empty.nca", empty_exefs_prog),
        ("02_base.nca", base_prog),
        ("03_update.nca", update_prog),
    ]);
    let dir = std::env::temp_dir().join(format!("ibuilder-multi-prog-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let size = container.len() as u64;
    let fetch: ibuilder_ffi::remote_cover::Fetch = Box::new(move |off, len| {
        Ok(container[off as usize..(off as usize + len).min(container.len())].to_vec())
    });
    let rep =
        ibuilder_ffi::remote_cover::fetch_remote_exefs(size, "nsp", &keys, &dir, 1 << 20, fetch)
            .expect("should pick update Program NCA over empty/base Program NCAs");
    assert_eq!(rep.title_id, 0x0100_0000_0000_1800);
    assert_eq!(
        std::fs::read(dir.join("ExeFS/main")).unwrap(),
        b"NSO0_NEW_UPDATE"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn read_cover_and_arch_detects_arm32_and_arm64() {
    let keys = testgen::keys();
    let icon = jpeg(8_000);
    let ctrl = control_with_key(&icon, testgen::CONTENT_KEY, [0u8; 16]);
    // a `main` NSO header whose module id starts with 0xa7 0xb8 ... (the 16 bytes a game table's `build` row holds)
    let mut nso = vec![0u8; 0x100];
    nso[0..4].copy_from_slice(b"NSO0");
    for (i, b) in nso[0x40..0x60].iter_mut().enumerate() {
        *b = 0xa7u8.wrapping_add((i as u8).wrapping_mul(0x11));
    }
    let want_build: String = nso[0x40..0x50].iter().map(|b| format!("{b:02x}")).collect();
    let make_prog = |is_64bit: bool| {
        let mut npdm = vec![0u8; 0x80];
        npdm[0..4].copy_from_slice(b"META");
        npdm[0x0C] = if is_64bit { 1 } else { 0 };
        let sections = [Section {
            fs_type: 1,
            encryption: 3,
            upper: 0,
            ivfc: None,
            patch_info: None,
            compression: None,
            plain: testgen::pfs0(&[("main", nso.clone()), ("main.npdm", npdm)]),
        }];
        testgen::nca(0, &sections, &|_, start, buf| {
            Ctr::decrypt(&testgen::CONTENT_KEY, 0, start, buf);
        })
    };

    let nsp32 = testgen::pfs0(&[
        ("control.nca", ctrl.clone()),
        ("program.nca", make_prog(false)),
    ]);
    let (src32, stats32) = reader(nsp32, 4 << 20);
    let (out32, arch32) =
        ibuilder_ffi::remote_cover::read_cover_and_arch(src32, &stats32, "nsp", Some(&keys));
    assert!(matches!(out32, Outcome::Icon { .. }));
    assert_eq!(arch32, Some("arm32"));
    let (src32b, stats32b) = reader(
        testgen::pfs0(&[
            ("control.nca", ctrl.clone()),
            ("program.nca", make_prog(false)),
        ]),
        4 << 20,
    );
    let (_, arch32b, build32) = ibuilder_ffi::remote_cover::read_cover_arch_and_build(
        src32b,
        &stats32b,
        "nsp",
        Some(&keys),
    );
    assert_eq!(arch32b, Some("arm32"));
    assert_eq!(build32.as_deref(), Some(want_build.as_str()));

    let nsp64 = testgen::pfs0(&[
        ("control.nca", ctrl.clone()),
        ("program.nca", make_prog(true)),
    ]);
    let (src64, stats64) = reader(nsp64, 4 << 20);
    let (out64, arch64) =
        ibuilder_ffi::remote_cover::read_cover_and_arch(src64, &stats64, "nsp", Some(&keys));
    assert!(matches!(out64, Outcome::Icon { .. }));
    assert_eq!(arch64, Some("arm64"));
    let (src64b, stats64b) = reader(
        testgen::pfs0(&[
            ("control.nca", ctrl.clone()),
            ("program.nca", make_prog(true)),
        ]),
        4 << 20,
    );
    let (_, _, build64) = ibuilder_ffi::remote_cover::read_cover_arch_and_build(
        src64b,
        &stats64b,
        "nsp",
        Some(&keys),
    );
    assert_eq!(
        build64, None,
        "the build id is read only for a 32-bit program"
    );

    // Mixed container with an uninspected compressed `.ncz` patch must not falsely report `"arm32"`.
    let mixed = testgen::pfs0(&[
        ("control.nca", ctrl),
        ("program.nca", make_prog(false)),
        ("patch.ncz", vec![0u8; 0x4000]),
    ]);
    let (src_mixed, stats_mixed) = reader(mixed, 4 << 20);
    let (out_mixed, arch_mixed) = ibuilder_ffi::remote_cover::read_cover_and_arch(
        src_mixed,
        &stats_mixed,
        "nsz",
        Some(&keys),
    );
    assert!(matches!(out_mixed, Outcome::Icon { .. }));
    assert_eq!(arch_mixed, None);
}

// ---- the title a file is, whatever its name says ----------------------------------------------------------------------------------------------------

const GAME: u64 = 0x0100_5350_1297_4000;
const UPDATE: u64 = GAME | 0x800;

/// A content meta NCA of `id` under a file name.
fn meta(n: u8, id: u64) -> (String, Vec<u8>) {
    let kind = match id & 0xFFF {
        0 => 0x80,
        0x800 => 0x81,
        _ => 0x82,
    };
    (
        format!("{}.cnmt.nca", format!("{n:02x}").repeat(16)),
        testgen::meta_nca(kind, id, 0x10000, (kind != 0x80).then_some(GAME), &[]),
    )
}

/// A ticket named after the rights id of `id` (its content is not looked at).
fn tik(id: u64) -> (String, Vec<u8>) {
    (format!("{id:016x}000000000000000a.tik"), vec![0u8; 0x2C0])
}

fn title(files: &[(String, Vec<u8>)], keys: Option<&hc_keys::Keys>) -> Option<u64> {
    let (src, _) = reader(testgen::pfs0_owned(files), 4 << 20);
    file_title_id(&*src, keys)
}

#[test]
fn a_file_says_which_title_it_is() {
    let keys = testgen::keys();
    let keys = Some(&keys);
    let dlc = |n: u64| GAME + 0x1000 + n;
    // « Hades.nsp » and « Hades v589824.nsp »
    assert_eq!(title(&[meta(1, GAME), tik(GAME)], keys), Some(GAME));
    assert_eq!(title(&[meta(1, UPDATE), tik(UPDATE)], keys), Some(UPDATE));
    // a game that also holds its update and a DLC is the game; an update beside DLC the update; DLC alone their first
    let all = [
        meta(1, UPDATE),
        meta(2, dlc(2)),
        meta(3, GAME),
        meta(4, UPDATE),
    ];
    assert_eq!(title(&all, keys), Some(GAME));
    assert_eq!(title(&all[..2], keys), Some(UPDATE));
    assert_eq!(
        title(&[meta(1, dlc(7)), meta(2, dlc(2))], keys),
        Some(dlc(2))
    );
    // several games, updates of two games, DLC of two games: the file does not stand for one title
    let other = 0x0100_0000_1000_0000;
    assert_eq!(title(&[meta(1, GAME), meta(2, other)], keys), None);
    assert_eq!(
        title(&[meta(1, UPDATE), meta(2, other | 0x800)], keys),
        None
    );
    assert_eq!(
        title(&[meta(1, dlc(1)), meta(2, other + 0x1001)], keys),
        None
    );
    // a meta that cannot be read may be the game's: no answer
    let bad = ("ee.cnmt.nca".to_string(), vec![0x33; 4096]);
    assert_eq!(title(&[meta(1, UPDATE), bad, tik(UPDATE)], keys), None);
    // more metas than are looked at, no meta at all, not a container
    let many: Vec<_> = (1..=65).map(|n| meta(n, dlc(n.into()))).collect();
    assert_eq!(title(&many, keys), None);
    assert_eq!(title(&many[..64], keys), Some(dlc(1)));
    assert_eq!(title(&[tik(GAME)], keys), None);
    let (src, _) = reader(vec![0u8; 100_000], 4 << 20);
    assert_eq!(file_title_id(&*src, keys), None);
    // an .xci, by its secure partition
    let (name, nca) = meta(1, GAME);
    let (src, _) = reader(testgen::xci(&[(name.as_str(), nca)]), 4 << 20);
    assert_eq!(file_title_id(&*src, keys), Some(GAME));
}

#[test]
fn without_keys_the_ticket_says_it_when_it_cannot_be_another_title() {
    assert_eq!(title(&[meta(1, GAME), tik(GAME)], None), Some(GAME));
    assert_eq!(title(&[meta(1, UPDATE), tik(UPDATE)], None), Some(UPDATE));
    // a game from a cartridge has no ticket: beside its update, the only ticket is the update's
    assert_eq!(
        title(&[meta(1, GAME), meta(2, UPDATE), tik(UPDATE)], None),
        None
    );
    assert_eq!(title(&[meta(1, GAME)], None), None);
    assert_eq!(title(&[meta(1, GAME), tik(GAME), tik(UPDATE)], None), None);
    let odd = ("ticket.tik".to_string(), vec![0u8; 0x2C0]);
    assert_eq!(title(&[meta(1, GAME), odd], None), None);
}

#[test]
fn a_batch_gives_the_title_even_when_the_cover_fails() {
    let dir = std::env::temp_dir().join(format!("ibuilder-title-batch-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    // the header key alone: no cover, as with keys older than the game
    let head_only: String = testgen::keys_text()
        .lines()
        .filter(|l| l.starts_with("header_key"))
        .map(|l| format!("{l}\n"))
        .collect();
    let head_only = hc_keys::Keys::parse(&head_only).unwrap();
    let icon = jpeg(20_000);
    let file = |id: u64| {
        let (name, nca) = meta(1, id);
        testgen::pfs0(&[
            ("cccccccccccccccccccccccccccccccc.nca", control(Some(&icon))),
            (name.as_str(), nca),
        ])
    };
    let items = parse_items("game\t/Hades.nsp\t0\tnsp\nupdate\t/Hades v589824.nsp\t0\tnsp\n");
    let run = |keys: &hc_keys::Keys| -> Vec<Vec<String>> {
        let mut open = |it: &Item| {
            let f = file(if it.key == "game" { GAME } else { UPDATE });
            let size = f.len() as u64;
            let fetch: ibuilder_ffi::remote_cover::Fetch = Box::new(move |off, len| {
                Ok(f[off as usize..(off as usize + len).min(f.len())].to_vec())
            });
            Ok((fetch, size))
        };
        run_batch(&items, Some(keys), &dir, 4 << 20, &|| false, &mut open)
            .lines()
            .map(|l| l.split('\t').map(String::from).collect())
            .collect()
    };
    // C2-C-1.18: missing KAEK on an NCA without rights_id returns "failed" (retryable once prod.keys is updated) instead of permanent "none".
    for (keys, status) in [(testgen::keys(), "icon"), (head_only, "failed")] {
        let lines = run(&keys);
        assert_eq!(lines.len(), 2);
        for (l, id) in lines.iter().zip([GAME, UPDATE]) {
            assert_eq!(l.len(), 9, "{l:?}");
            assert_eq!(l[1], status, "{l:?}");
            assert_eq!(l[8], format!("{id:016X}"), "{l:?}");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_local_door_reads_the_title_of_a_file() {
    use std::ffi::CString;
    let dir = std::env::temp_dir().join(format!("ibuilder-title-door-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let c = |p: &std::path::Path| CString::new(p.to_str().unwrap()).unwrap();
    let (game, bare, keys) = (dir.join("a.nsp"), dir.join("b.nsp"), dir.join("k"));
    std::fs::write(&game, testgen::pfs0_owned(&[meta(1, UPDATE)])).unwrap();
    std::fs::write(&bare, testgen::pfs0(&[("x.nca", vec![0u8; 64])])).unwrap();
    std::fs::write(&keys, testgen::keys_text()).unwrap();
    let ask = |p: &std::path::Path, k: Option<&std::path::Path>| {
        let (p, k) = (c(p), k.map(c));
        let mut id = 0u64;
        // SAFETY: NUL-terminated strings and a valid `id`.
        let rc = unsafe {
            ibuilder_file_title_id(
                p.as_ptr(),
                k.as_ref().map_or(std::ptr::null(), |k| k.as_ptr()),
                &mut id,
            )
        };
        (rc, id)
    };
    assert_eq!(ask(&game, Some(&keys)), (1, UPDATE));
    assert_eq!(ask(&game, None), (0, 0), "no ticket, no keys");
    assert_eq!(ask(&bare, Some(&keys)), (0, 0));
    assert!(ask(&dir.join("gone.nsp"), Some(&keys)).0 < 0);
    let _ = std::fs::remove_dir_all(&dir);
}
