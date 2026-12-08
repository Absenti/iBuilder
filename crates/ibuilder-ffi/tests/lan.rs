//! The LAN door of the app (`ibuilder_lan_list`, `ibuilder_lan_download`) against a real `hc-forge-lan` server on the
//! loopback interface: the list text the Swift side parses, a download whose bytes are checked, and the refusals
//! (a NULL address, a dead address) that never crash; the cancellable calls (`ibuilder_lan_list_cancellable`,
//! `ibuilder_lan_download_cancellable`) stop on their flag at any step and return `IBUILDER_E_CANCELLED`, and keep a real failure's own code.

use std::ffi::{CStr, CString};
use std::fs;
use std::os::raw::{c_char, c_int};
use std::time::{Duration, Instant};

use hc_forge_lan::Server;
use ibuilder_ffi::lan::{
    ibuilder_lan_download, ibuilder_lan_download_cancellable, ibuilder_lan_list,
    ibuilder_lan_list_cancellable,
};
use ibuilder_ffi::{E_CANCELLED, E_IO};

#[test]
fn lan_list_and_download_through_the_ffi() {
    let root = std::env::temp_dir().join(format!("ibuilder-ffi-lan-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let id = "0100ABCDEF012000";
    fs::create_dir_all(root.join(id)).unwrap();
    fs::write(
        root.join(id).join("game.tsv"),
        format!("title_id\t{id}\nname\tLAN Racer\nversion\t1.0.0\npayload\tgame.nsp\n"),
    )
    .unwrap();
    let bytes: Vec<u8> = (0..300_000u32)
        .map(|i| (i.wrapping_mul(2654435761) >> 13) as u8)
        .collect();
    fs::write(root.join(id).join("game.nsp"), &bytes).unwrap();

    let server = Server::bind(&root).expect("bind");
    let addr = CString::new(
        server
            .local_addr()
            .to_string()
            .replace("0.0.0.0", "127.0.0.1"),
    )
    .unwrap();
    let handle = server.spawn().expect("spawn");

    // the list: one line, five tab-separated fields
    let mut buf = vec![0 as c_char; 4096];
    let need = unsafe { ibuilder_lan_list(addr.as_ptr(), buf.as_mut_ptr(), buf.len() as i32) };
    assert!(need > 0, "list failed: {need}");
    let text = unsafe { CStr::from_ptr(buf.as_ptr()) }
        .to_str()
        .unwrap()
        .to_string();
    let fields: Vec<&str> = text.trim_end().split('\t').collect();
    assert_eq!(
        fields,
        vec![id, "LAN Racer", "1.0.0", "game.nsp", "300000"],
        "{text:?}"
    );
    // a too small buffer still reports the length the whole text needs
    let mut tiny = vec![0 as c_char; 8];
    let need2 = unsafe { ibuilder_lan_list(addr.as_ptr(), tiny.as_mut_ptr(), tiny.len() as i32) };
    assert_eq!(need2, need);

    // the download: resumable layout <dest>/<id>/<payload>, bytes identical
    let dest = root.join("out");
    let dest_c = CString::new(dest.to_str().unwrap()).unwrap();
    let id_c = CString::new(id).unwrap();
    let mut path = vec![0 as c_char; 4096];
    let rc = unsafe {
        ibuilder_lan_download(
            addr.as_ptr(),
            id_c.as_ptr(),
            dest_c.as_ptr(),
            path.as_mut_ptr(),
            path.len() as i32,
        )
    };
    assert_eq!(rc, 0);
    let got = unsafe { CStr::from_ptr(path.as_ptr()) }
        .to_str()
        .unwrap()
        .to_string();
    assert!(got.ends_with("0100ABCDEF012000/game.nsp"), "{got}");
    assert_eq!(fs::read(&got).unwrap(), bytes);

    // refusals
    assert_eq!(
        unsafe { ibuilder_lan_list(std::ptr::null(), buf.as_mut_ptr(), 16) },
        -1
    );
    let dead = CString::new("127.0.0.1:1").unwrap();
    assert_eq!(
        unsafe { ibuilder_lan_list(dead.as_ptr(), buf.as_mut_ptr(), 16) },
        -4
    );
    let unknown = CString::new("0100FFFFFFFFF000").unwrap();
    let rc = unsafe {
        ibuilder_lan_download(
            addr.as_ptr(),
            unknown.as_ptr(),
            dest_c.as_ptr(),
            path.as_mut_ptr(),
            16,
        )
    };
    assert_eq!(rc, -4, "an unknown game is an error, not a crash");

    handle.shutdown();
    let _ = handle.join();
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn the_cancelled_code_is_one_value_in_rust_and_in_the_header() {
    assert_eq!(E_CANCELLED, -6);
    assert_eq!(ibuilder_ffi::sftp::E_SFTP_CANCELLED, E_CANCELLED);
    let h = include_str!("../include/ibuilder.h");
    for name in ["IBUILDER_E_CANCELLED", "IBUILDER_E_SFTP_CANCELLED"] {
        let line = h
            .lines()
            .find(|l| l.starts_with(&format!("#define {name} ")))
            .unwrap_or_else(|| panic!("{name} is defined"));
        assert!(line.contains("(-6)"), "{line}");
    }
    assert!(h.contains(
        "int ibuilder_lan_list_cancellable(const char *addr, int *cancel, char *buf, int cap);"
    ));
}

/// A server that accepts and then says nothing (no HELLO_ACK): without a cancel, the call would wait for the 60 s read timeout
fn silent_server() -> (CString, std::thread::JoinHandle<()>) {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = CString::new(l.local_addr().unwrap().to_string()).unwrap();
    let h = std::thread::spawn(move || {
        if let Ok((mut s, _)) = l.accept() {
            let mut b = [0u8; 64];
            while let Ok(n) = std::io::Read::read(&mut s, &mut b) {
                if n == 0 {
                    break;
                }
            }
        }
    });
    (addr, h)
}

/// `f(cancel)` with `*cancel` set to 1 after 120 ms from another thread: its code and how long it took
fn cancelled_after_120ms(f: impl FnOnce(*mut c_int) -> c_int) -> (c_int, Duration) {
    let cancel = Box::new(0 as c_int);
    let p = Box::into_raw(cancel);
    let addr = p as usize;
    let flipper = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(120));
        // SAFETY: the box lives until after the join below
        unsafe { std::sync::atomic::AtomicI32::from_ptr(addr as *mut i32) }
            .store(1, std::sync::atomic::Ordering::Relaxed);
    });
    let t0 = Instant::now();
    let rc = f(p);
    let took = t0.elapsed();
    flipper.join().unwrap();
    // SAFETY: allocated above, no one else holds it now
    drop(unsafe { Box::from_raw(p) });
    (rc, took)
}

#[test]
fn a_cancel_stops_the_connect_of_the_list_and_of_the_download() {
    let dest = std::env::temp_dir().join(format!("ibuilder-ffi-lan-cancel-{}", std::process::id()));
    let dest_c = CString::new(dest.to_str().unwrap()).unwrap();
    let id = CString::new("0100ABCDEF012000").unwrap();
    let mut buf = vec![0 as c_char; 256];

    let (addr, server) = silent_server();
    let (rc, took) = cancelled_after_120ms(|c| unsafe {
        ibuilder_lan_list_cancellable(addr.as_ptr(), c, buf.as_mut_ptr(), buf.len() as i32)
    });
    assert_eq!(rc, E_CANCELLED);
    assert!(took < Duration::from_secs(2), "{took:?}");
    let _ = server.join();

    let (addr, server) = silent_server();
    let (rc, took) = cancelled_after_120ms(|c| unsafe {
        ibuilder_lan_download_cancellable(
            addr.as_ptr(),
            id.as_ptr(),
            dest_c.as_ptr(),
            c,
            buf.as_mut_ptr(),
            buf.len() as i32,
        )
    });
    assert_eq!(rc, E_CANCELLED);
    assert!(took < Duration::from_secs(2), "{took:?}");
    let _ = server.join();

    // a flag already set: nothing is even tried, whatever the address
    let mut set: c_int = 1;
    let dead = CString::new("127.0.0.1:1").unwrap();
    assert_eq!(
        unsafe { ibuilder_lan_list_cancellable(dead.as_ptr(), &mut set, buf.as_mut_ptr(), 16) },
        E_CANCELLED
    );
    assert_eq!(
        unsafe {
            ibuilder_lan_download_cancellable(
                dead.as_ptr(),
                id.as_ptr(),
                dest_c.as_ptr(),
                &mut set,
                buf.as_mut_ptr(),
                16,
            )
        },
        E_CANCELLED
    );
    // a flag that stays 0 changes nothing: a dead address is a failure, not a cancel
    let mut zero: c_int = 0;
    assert_eq!(
        unsafe { ibuilder_lan_list_cancellable(dead.as_ptr(), &mut zero, buf.as_mut_ptr(), 16) },
        E_IO
    );
    let _ = fs::remove_dir_all(&dest);
}

#[test]
fn a_real_failure_keeps_its_code_with_a_cancel_flag_given() {
    let root = std::env::temp_dir().join(format!("ibuilder-ffi-lan-real-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let id = "0100ABCDEF013000";
    fs::create_dir_all(root.join("games").join(id)).unwrap();
    fs::write(
        root.join("games").join(id).join("game.tsv"),
        format!("title_id\t{id}\nname\tX\nversion\t1\npayload\tgame.nsp\n"),
    )
    .unwrap();
    fs::write(
        root.join("games").join(id).join("game.nsp"),
        vec![5u8; 4096],
    )
    .unwrap();
    // a different file is already where the download would put its result
    let dest = root.join("out");
    fs::create_dir_all(dest.join(id)).unwrap();
    fs::write(dest.join(id).join("game.nsp"), b"not the same").unwrap();

    let server = Server::bind(root.join("games")).expect("bind");
    let addr = CString::new(
        server
            .local_addr()
            .to_string()
            .replace("0.0.0.0", "127.0.0.1"),
    )
    .unwrap();
    let handle = server.spawn().expect("spawn");
    let (dest_c, id_c) = (
        CString::new(dest.to_str().unwrap()).unwrap(),
        CString::new(id).unwrap(),
    );
    let mut buf = vec![0 as c_char; 512];
    let mut zero: c_int = 0;
    let rc = unsafe {
        ibuilder_lan_download_cancellable(
            addr.as_ptr(),
            id_c.as_ptr(),
            dest_c.as_ptr(),
            &mut zero,
            buf.as_mut_ptr(),
            buf.len() as i32,
        )
    };
    assert_eq!(rc, E_IO, "a file in the way is a failure, not a cancel");
    assert_eq!(
        fs::read(dest.join(id).join("game.nsp")).unwrap(),
        b"not the same",
        "never overwritten"
    );
    // and the list through the cancellable door, flag at 0, answers as the plain one
    let need = unsafe {
        ibuilder_lan_list_cancellable(addr.as_ptr(), &mut zero, buf.as_mut_ptr(), buf.len() as i32)
    };
    assert!(need > 0);
    handle.shutdown();
    let _ = handle.join();
    let _ = fs::remove_dir_all(&root);
}
