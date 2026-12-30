//! The NAS door of the app (`ibuilder_sftp_*`): the refusals that never crash and never leak a secret (hermetic), and, when a real `sshd` is given
//! (`IBUILDER_SFTP_TEST_*`, see `crates/ibuilder-sftp/tests/openssh.rs` for how to start a throwaway one), the three calls the Swift side makes, through the C ABI.

use std::ffi::{CStr, CString};
use std::fs;
use std::os::raw::c_char;

use ibuilder_ffi::sftp::*;

fn c(s: &str) -> CString {
    CString::new(s).unwrap()
}

fn text(buf: &[c_char]) -> String {
    unsafe { CStr::from_ptr(buf.as_ptr()) }
        .to_str()
        .unwrap()
        .to_string()
}

fn last_error() -> String {
    let mut b = vec![0 as c_char; 2048];
    unsafe { ibuilder_ffi::ibuilder_last_error(b.as_mut_ptr(), b.len() as i32) };
    text(&b)
}

#[test]
fn refusals_never_leak_the_secret() {
    let (h, u, k, s, p, f) = (
        c("127.0.0.1"),
        c("nas"),
        c("password"),
        c("hunter2-very-secret"),
        c("SHA256:abc"),
        c("games"),
    );
    let mut buf = vec![0 as c_char; 512];
    // NULL arguments, a bad port, an unknown auth kind
    assert_eq!(
        unsafe { ibuilder_sftp_hostkey(std::ptr::null(), 22, buf.as_mut_ptr(), 512) },
        -1
    );
    assert_eq!(
        unsafe { ibuilder_sftp_hostkey(h.as_ptr(), 0, buf.as_mut_ptr(), 512) },
        -1
    );
    assert_eq!(
        unsafe { ibuilder_sftp_hostkey(h.as_ptr(), 70000, buf.as_mut_ptr(), 512) },
        -1
    );
    let bad_kind = c("token");
    assert_eq!(
        unsafe {
            ibuilder_sftp_list_cancellable(
                h.as_ptr(),
                22,
                u.as_ptr(),
                bad_kind.as_ptr(),
                s.as_ptr(),
                std::ptr::null(),
                p.as_ptr(),
                f.as_ptr(),
                std::ptr::null_mut(),
                buf.as_mut_ptr(),
                512,
            )
        },
        -1
    );
    // no pin: refused before any connection is tried
    let nopin = c("");
    let r = unsafe {
        ibuilder_sftp_list_cancellable(
            h.as_ptr(),
            1,
            u.as_ptr(),
            k.as_ptr(),
            s.as_ptr(),
            std::ptr::null(),
            nopin.as_ptr(),
            f.as_ptr(),
            std::ptr::null_mut(),
            buf.as_mut_ptr(),
            512,
        )
    };
    assert_eq!(r, -4);
    assert!(last_error().contains("clé du serveur"), "{}", last_error());
    // a closed port: an I/O error that names the host and never the secret
    let r = unsafe {
        ibuilder_sftp_list_cancellable(
            h.as_ptr(),
            1,
            u.as_ptr(),
            k.as_ptr(),
            s.as_ptr(),
            std::ptr::null(),
            p.as_ptr(),
            f.as_ptr(),
            std::ptr::null_mut(),
            buf.as_mut_ptr(),
            512,
        )
    };
    assert_eq!(r, -4);
    assert!(
        last_error().contains("127.0.0.1") && !last_error().contains("hunter2"),
        "{}",
        last_error()
    );
    let part = c(std::env::temp_dir()
        .join("ibuilder-ffi-sftp-never.part")
        .to_str()
        .unwrap());
    let rm = c("/x");
    let r = unsafe {
        ibuilder_sftp_download(
            h.as_ptr(),
            1,
            u.as_ptr(),
            k.as_ptr(),
            s.as_ptr(),
            std::ptr::null(),
            p.as_ptr(),
            rm.as_ptr(),
            part.as_ptr(),
            std::ptr::null_mut(),
        )
    };
    assert_eq!(r, -4);
}

#[test]
#[ignore = "needs a throwaway sshd: see the header of this file"]
fn through_the_c_abi_against_a_real_sshd() {
    let (Ok(addr), Ok(user), Ok(key), Ok(dir), Ok(fp)) = (
        std::env::var("IBUILDER_SFTP_TEST_ADDR"),
        std::env::var("IBUILDER_SFTP_TEST_USER"),
        std::env::var("IBUILDER_SFTP_TEST_KEY"),
        std::env::var("IBUILDER_SFTP_TEST_DIR"),
        std::env::var("IBUILDER_SFTP_TEST_FP"),
    ) else {
        ibuilder_testkit::skip(
            "IBUILDER_SFTP_TEST_{ADDR,USER,KEY,DIR,FP} are not set (a throwaway sshd: see crates/ibuilder-sftp/tests/openssh.rs)",
        );
        return;
    };
    let (host, port) = addr.rsplit_once(':').unwrap();
    let port: i32 = port.parse().unwrap();
    let dir = std::path::PathBuf::from(dir);
    fs::create_dir_all(dir.join("Sub")).unwrap();
    let big: Vec<u8> = (0..1_300_000u32)
        .map(|i| (i.wrapping_mul(2654435761) >> 7) as u8)
        .collect();
    fs::write(dir.join("Abi Game [0100ABCDEF014000].nsp"), &big).unwrap();
    fs::write(dir.join("Sub").join("Deep [0100ABCDEF015000].nsz"), b"deep").unwrap();

    let (h, u, kind, pem, pinned, folder) = (
        c(host),
        c(&user),
        c("key"),
        c(&fs::read_to_string(&key).unwrap()),
        c(&fp),
        c(dir.to_str().unwrap()),
    );
    let mut buf = vec![0 as c_char; 512];
    let need = unsafe { ibuilder_sftp_hostkey(h.as_ptr(), port, buf.as_mut_ptr(), 512) };
    assert!(need > 0, "{}", last_error());
    assert_eq!(text(&buf), format!("{fp}\tssh-ed25519"));

    // a wrong pin is its own code
    let wrong = c("SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA");
    let mut list = vec![0 as c_char; 8192];
    let r = unsafe {
        ibuilder_sftp_list_cancellable(
            h.as_ptr(),
            port,
            u.as_ptr(),
            kind.as_ptr(),
            pem.as_ptr(),
            std::ptr::null(),
            wrong.as_ptr(),
            folder.as_ptr(),
            std::ptr::null_mut(),
            list.as_mut_ptr(),
            8192,
        )
    };
    assert_eq!(r, E_SFTP_HOSTKEY, "{}", last_error());
    assert!(last_error().contains(&fp));

    let n = unsafe {
        ibuilder_sftp_list_cancellable(
            h.as_ptr(),
            port,
            u.as_ptr(),
            kind.as_ptr(),
            pem.as_ptr(),
            std::ptr::null(),
            pinned.as_ptr(),
            folder.as_ptr(),
            std::ptr::null_mut(),
            list.as_mut_ptr(),
            8192,
        )
    };
    assert!(n > 0, "{}", last_error());
    let out = text(&list);
    let files: Vec<Vec<&str>> = out
        .lines()
        .filter(|l| l.starts_with("file\t"))
        .map(|l| l.split('\t').collect())
        .collect();
    assert_eq!(files.len(), 2, "{out}");
    assert_eq!(files[0][1], "Abi Game [0100ABCDEF014000].nsp");
    assert_eq!(files[0][2], big.len().to_string());
    assert_eq!(files[1][1], "Sub/Deep [0100ABCDEF015000].nsz");
    assert!(out.starts_with("root\t"));

    // download, with a part already there, then a cancel
    let part = dir.join("abi.part");
    fs::write(&part, &big[..400_000]).unwrap();
    let (remote, partc) = (c(files[0][3]), c(part.to_str().unwrap()));
    let mut cancel: i32 = 0;
    let r = unsafe {
        ibuilder_sftp_download(
            h.as_ptr(),
            port,
            u.as_ptr(),
            kind.as_ptr(),
            pem.as_ptr(),
            std::ptr::null(),
            pinned.as_ptr(),
            remote.as_ptr(),
            partc.as_ptr(),
            &mut cancel,
        )
    };
    assert_eq!(r, 0, "{}", last_error());
    assert_eq!(fs::read(&part).unwrap(), big);
    fs::write(&part, b"").unwrap();
    let mut cancelled: i32 = 1;
    let r = unsafe {
        ibuilder_sftp_download(
            h.as_ptr(),
            port,
            u.as_ptr(),
            kind.as_ptr(),
            pem.as_ptr(),
            std::ptr::null(),
            pinned.as_ptr(),
            remote.as_ptr(),
            partc.as_ptr(),
            &mut cancelled,
        )
    };
    // the relay thread looks every 100 ms: a transfer this small may finish first; both are fine, an error is not
    assert!(r == 0 || r == E_SFTP_CANCELLED, "{r}: {}", last_error());
    let _ = fs::remove_file(&part);
}
