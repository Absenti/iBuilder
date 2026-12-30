//! End to end against a REAL OpenSSH `sshd` (its own `sftp-server`), when one is given. Skipped (with a message) otherwise, so `cargo test --workspace` needs no server.
//!
//! A throwaway server on this Mac, nothing installed and nothing in the system's configuration:
//!
//! ```text
//! S=$(mktemp -d); cd $S; mkdir data
//! ssh-keygen -q -t ed25519 -N '' -f hostkey; ssh-keygen -q -t ed25519 -N '' -f userkey; cp userkey.pub authorized_keys
//! printf 'Port 22222\nListenAddress 127.0.0.1\nHostKey %s/hostkey\nPidFile %s/sshd.pid\nAuthorizedKeysFile %s/authorized_keys\nStrictModes no\nUsePAM no\nPasswordAuthentication no\nSubsystem sftp /usr/libexec/sftp-server\n' $S $S $S > sshd_config
//! /usr/sbin/sshd -D -e -f sshd_config &
//! IBUILDER_SFTP_TEST_ADDR=127.0.0.1:22222 IBUILDER_SFTP_TEST_USER=$USER IBUILDER_SFTP_TEST_KEY=$S/userkey IBUILDER_SFTP_TEST_DIR=$S/data \
//!   IBUILDER_SFTP_TEST_FP=$(ssh-keygen -lf $S/hostkey.pub | awk '{print $2}') cargo test --release -p ibuilder-sftp --test openssh -- --ignored --nocapture
//! ```

use ibuilder_sftp::{
    Auth, Connection, Error, Login, download, host_key, list, part_name, test, upload,
};
use std::fs;
use std::sync::atomic::{AtomicBool, Ordering};

const INSTALL: &str = "test-install";

#[test]
#[ignore = "needs a throwaway sshd: see the header of this file"]
fn against_a_real_sshd() {
    let (Ok(addr), Ok(user), Ok(key), Ok(dir), Ok(fp)) = (
        std::env::var("IBUILDER_SFTP_TEST_ADDR"),
        std::env::var("IBUILDER_SFTP_TEST_USER"),
        std::env::var("IBUILDER_SFTP_TEST_KEY"),
        std::env::var("IBUILDER_SFTP_TEST_DIR"),
        std::env::var("IBUILDER_SFTP_TEST_FP"),
    ) else {
        ibuilder_testkit::skip(
            "IBUILDER_SFTP_TEST_{ADDR,USER,KEY,DIR,FP} are not set (a throwaway sshd: see the header of tests/openssh.rs)",
        );
        return;
    };
    let (host, port) = addr.rsplit_once(':').unwrap();
    let port: u16 = port.parse().unwrap();
    let pem = fs::read_to_string(&key).unwrap();
    let auth = Auth::key(&pem, None);
    let dir = std::path::PathBuf::from(&dir);

    // files the server will list: two at the top, one in a subfolder, one two levels down, one three levels down (not listed), a NAS system folder
    // (also one level down), a hidden file
    fs::create_dir_all(dir.join("Sub")).unwrap();
    fs::create_dir_all(dir.join("Sub").join("Deeper").join("Too Deep")).unwrap();
    fs::create_dir_all(dir.join("Sub").join("#recycle")).unwrap();
    fs::create_dir_all(dir.join("@eaDir")).unwrap();
    let big: Vec<u8> = (0..3_500_000u32)
        .map(|i| (i.wrapping_mul(2654435761) >> 11) as u8)
        .collect();
    fs::write(dir.join("Big Game [0100ABCDEF012000].nsp"), &big).unwrap();
    fs::write(
        dir.join("Sub").join("Inside [0100ABCDEF013000].xci"),
        b"xci-bytes",
    )
    .unwrap();
    fs::write(
        dir.join("Sub")
            .join("Deeper")
            .join("Two [0100ABCDEF014000].nsp"),
        b"two",
    )
    .unwrap();
    fs::write(
        dir.join("Sub")
            .join("Deeper")
            .join("Too Deep")
            .join("Three [0100ABCDEF015000].nsp"),
        b"three",
    )
    .unwrap();
    fs::write(dir.join("Sub").join("#recycle").join("old.nsp"), b"old").unwrap();
    fs::write(dir.join("@eaDir").join("thumb.nsp"), b"nas").unwrap();
    fs::write(dir.join(".hidden.nsp"), b"h").unwrap();

    // 1. the key is read without logging in, and is the one ssh-keygen prints
    let hk = host_key(host, port).expect("host key");
    assert_eq!(hk.fingerprint, fp);
    assert_eq!(hk.algorithm, "ssh-ed25519");

    // 2. a wrong pin is refused before the key is used
    let wrong = Login {
        host,
        port,
        user: &user,
        auth: &auth,
        pinned: "SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
    };
    match test(&wrong, dir.to_str().unwrap()) {
        Err(Error::HostKeyChanged { seen, pinned }) => {
            assert_eq!(seen, fp);
            assert!(pinned.starts_with("SHA256:AAAA"));
        }
        other => panic!("expected HostKeyChanged, got {other:?}"),
    }
    // no pin at all: refused too
    let none = Login {
        host,
        port,
        user: &user,
        auth: &auth,
        pinned: "",
    };
    assert!(matches!(
        test(&none, dir.to_str().unwrap()),
        Err(Error::Bad(_))
    ));

    // 3. login with the key, list two levels
    let login = Login {
        host,
        port,
        user: &user,
        auth: &auth,
        pinned: &fp,
    };
    let (entries, root, note) = list(&login, dir.to_str().unwrap()).expect("list");
    assert!(note.is_none());
    assert_eq!(root, fs::canonicalize(&dir).unwrap().to_str().unwrap());
    let rels: Vec<&str> = entries.iter().map(|e| e.rel.as_str()).collect();
    assert_eq!(
        rels,
        vec![
            "Big Game [0100ABCDEF012000].nsp",
            "Sub/Deeper/Two [0100ABCDEF014000].nsp",
            "Sub/Inside [0100ABCDEF013000].xci"
        ],
        "two levels down at most; hidden files and NAS folders are not listed"
    );
    assert_eq!(entries[0].size, big.len() as u64);
    assert_eq!(test(&login, dir.to_str().unwrap()).unwrap().0, 3);

    // 4. a wrong key is a refused login, not a crash
    let other = Auth::key(
        &fs::read_to_string(format!("{key}.pub")).unwrap_or_default(),
        None,
    );
    let bad = Login {
        host,
        port,
        user: &user,
        auth: &other,
        pinned: &fp,
    };
    assert!(matches!(
        test(&bad, dir.to_str().unwrap()),
        Err(Error::BadKey(_)) | Err(Error::AuthFailed)
    ));

    // 5. a cancel is honoured and leaves the part alone; a part left by a cut connection (the first 1.5 MB here) is continued, and the result is the server's file
    let part = dir.join("download.part");
    let _ = fs::remove_file(&part);
    let cancel = AtomicBool::new(true);
    let r = download(&login, &entries[0].path, &part, &cancel, &mut |_, _| {});
    assert!(matches!(r, Err(Error::Cancelled)), "{r:?}");
    assert_eq!(fs::metadata(&part).map(|m| m.len()).unwrap_or(0), 0);
    fs::write(&part, &big[..1_500_000]).unwrap();
    cancel.store(false, Ordering::Relaxed);
    let mut first_call = None;
    let mut last = (0, 0);
    let n = download(&login, &entries[0].path, &part, &cancel, &mut |d, t| {
        first_call.get_or_insert(d);
        last = (d, t)
    })
    .expect("resume");
    assert_eq!(
        first_call,
        Some(1_500_000),
        "it continued from the part, it did not start again"
    );
    assert_eq!(n, big.len() as u64);
    assert_eq!(last, (big.len() as u64, big.len() as u64));
    assert_eq!(
        fs::read(&part).unwrap(),
        big,
        "the resumed file is the server's file"
    );
    let _ = fs::remove_file(&part);
}

/// Upload and positioned reads against the real `sftp-server`: nested folders created, the part renamed (OpenSSH's posix-rename replaces an existing file at once),
/// a part continued, a folder the user may not write to named as such, and a cover-sized read inside its byte budget.
#[test]
#[ignore = "needs a throwaway sshd: see the header of this file"]
fn uploads_and_reads_against_a_real_sshd() {
    let (Ok(addr), Ok(user), Ok(key), Ok(dir), Ok(fp)) = (
        std::env::var("IBUILDER_SFTP_TEST_ADDR"),
        std::env::var("IBUILDER_SFTP_TEST_USER"),
        std::env::var("IBUILDER_SFTP_TEST_KEY"),
        std::env::var("IBUILDER_SFTP_TEST_DIR"),
        std::env::var("IBUILDER_SFTP_TEST_FP"),
    ) else {
        ibuilder_testkit::skip(
            "IBUILDER_SFTP_TEST_{ADDR,USER,KEY,DIR,FP} are not set (a throwaway sshd: see the header of tests/openssh.rs)",
        );
        return;
    };
    let (host, port) = addr.rsplit_once(':').unwrap();
    let port: u16 = port.parse().unwrap();
    let auth = Auth::key(&fs::read_to_string(&key).unwrap(), None);
    let login = Login {
        host,
        port,
        user: &user,
        auth: &auth,
        pinned: &fp,
    };
    let base = fs::canonicalize(&dir)
        .unwrap()
        .parent()
        .unwrap()
        .join("upload-test");
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(&base).unwrap();
    let local = base.join("local.bin");
    let big: Vec<u8> = (0..12_000_000u32)
        .map(|i| (i.wrapping_mul(2246822519) >> 7) as u8)
        .collect();
    fs::write(&local, &big).unwrap();
    let never = AtomicBool::new(false);
    let remote = format!("{}/NAS/Exports/Game.ipa", base.display());

    // a new file into folders that do not exist; the part is gone; progress ends at the total
    let mut last = (0, 0);
    assert_eq!(
        upload(&login, &local, &remote, INSTALL, &never, &mut |d, t| last =
            (d, t))
        .unwrap(),
        big.len() as u64
    );
    assert_eq!(last, (big.len() as u64, big.len() as u64));
    assert!(fs::read(&remote).unwrap() == big);
    assert!(!std::path::Path::new(&part_name(&remote, INSTALL)).exists());

    // the same name again with other bytes: replaced at once (posix-rename), never a window with no file
    let other: Vec<u8> = big.iter().map(|b| b.wrapping_add(1)).collect();
    fs::write(&local, &other).unwrap();
    upload(&login, &local, &remote, INSTALL, &never, &mut |_, _| {}).unwrap();
    assert!(fs::read(&remote).unwrap() == other);

    // a part left by a cut connection is continued
    let _ = fs::remove_file(&remote);
    fs::write(part_name(&remote, INSTALL), &other[..5_000_001]).unwrap();
    let mut first = None;
    upload(&login, &local, &remote, INSTALL, &never, &mut |d, _| {
        first.get_or_insert(d);
    })
    .unwrap();
    assert_eq!(first, Some(5_000_001));
    assert!(fs::read(&remote).unwrap() == other);

    // a cancel before the first byte leaves the existing file untouched
    let r = upload(
        &login,
        &local,
        &remote,
        INSTALL,
        &AtomicBool::new(true),
        &mut |_, _| {},
    );
    assert_eq!(r, Err(Error::Cancelled));
    assert!(fs::read(&remote).unwrap() == other);

    // a folder the user may not write to
    let ro = base.join("readonly");
    fs::create_dir_all(&ro).unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&ro, fs::Permissions::from_mode(0o555)).unwrap();
    }
    let e = upload(
        &login,
        &local,
        &format!("{}/Game.ipa", ro.display()),
        INSTALL,
        &never,
        &mut |_, _| {},
    )
    .unwrap_err();
    let e2 = upload(
        &login,
        &local,
        &format!("{}/sub/Game.ipa", ro.display()),
        INSTALL,
        &never,
        &mut |_, _| {},
    )
    .unwrap_err();
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&ro, fs::Permissions::from_mode(0o755)).unwrap();
    }
    assert!(matches!(e, Error::Permission(_)), "{e:?}");
    assert!(matches!(e2, Error::Permission(_)), "{e2:?}");
    assert!(e.to_string().contains("lecture seule"), "{e}");

    // positioned reads, one session, a budget
    let conn = Connection::open(&login).unwrap();
    let mut r = conn.reader(&remote, 2_000_000).unwrap();
    assert_eq!(r.size(), other.len() as u64);
    assert!(r.read_range(7_000_000, 4096).unwrap() == other[7_000_000..7_004_096]);
    assert!(r.read_range(0, 1_500_000).unwrap() == other[..1_500_000]);
    assert!(matches!(
        r.read_range(100, 600_000),
        Err(Error::Budget(2_000_000))
    ));
    assert_eq!(r.fetched(), 4096 + 1_500_000);
    drop(r);
    drop(conn);
    let _ = fs::remove_dir_all(&base);
}
