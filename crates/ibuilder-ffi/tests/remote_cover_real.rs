//! Remote covers on REAL game files, through the C door and a REAL OpenSSH `sshd`: the game is cloned (APFS `cp -c`, no copy) into a folder the throwaway sshd serves, and
//! `ibuilder_sftp_covers` reads its icon over SFTP without downloading it: a `.nsp` (the control NCA, decrypted with the real `prod.keys`), an `.xci`, a Switch 2 `.nup` (no
//! key). The icon is compared byte for byte with the one read from the local file, and the bytes read are compared with the budget (4 MiB) and with the file's size.
//!
//! Skipped (with a message) unless everything it needs is given; key material is never printed (only the path of the file is named).
//!
//! ```text
//! # the sshd of crates/ibuilder-sftp/tests/openssh.rs, then:
//! IBUILDER_SFTP_TEST_ADDR=127.0.0.1:22222 IBUILDER_SFTP_TEST_USER=$USER IBUILDER_SFTP_TEST_KEY=$S/userkey IBUILDER_SFTP_TEST_DIR=$S/data IBUILDER_SFTP_TEST_FP=... \
//! IBUILDER_COVER_KEYS=/path/prod.keys IBUILDER_COVER_NSP=/path/game.nsp IBUILDER_COVER_XCI=/path/game.xci IBUILDER_COVER_NUP=/path/game.nup \
//!   cargo test --release -p ibuilder-ffi --test all remote_cover_real:: -- --ignored --nocapture
//! ```

use std::ffi::CString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

fn last_error() -> String {
    let mut buf = vec![0 as std::os::raw::c_char; 2048];
    // SAFETY: a buffer of the capacity given.
    unsafe { ibuilder_ffi::ibuilder_last_error(buf.as_mut_ptr(), buf.len() as i32) };
    // SAFETY: NUL-terminated by the call.
    unsafe { std::ffi::CStr::from_ptr(buf.as_ptr()) }
        .to_string_lossy()
        .into_owned()
}

struct Door {
    host: CString,
    port: i32,
    user: CString,
    pem: CString,
    pin: CString,
    keys: Option<CString>,
    out: PathBuf,
}

impl Door {
    /// `ibuilder_sftp_covers` for one file; returns the result line's fields.
    fn cover(
        &self,
        key: &str,
        remote: &str,
        size: u64,
        ext: &str,
        with_keys: bool,
        budget: i64,
    ) -> Vec<String> {
        let items = CString::new(format!("{key}\t{remote}\t{size}\t{ext}\n")).unwrap();
        let kind = CString::new("key").unwrap();
        let out = CString::new(self.out.to_str().unwrap()).unwrap();
        let mut buf = vec![0 as std::os::raw::c_char; 8192];
        let keys = if with_keys {
            self.keys
                .as_ref()
                .map(|k| k.as_ptr())
                .unwrap_or(std::ptr::null())
        } else {
            std::ptr::null()
        };
        // SAFETY: NUL-terminated strings that outlive the call; a NULL passphrase and cancel; a buffer of the capacity given.
        let rc = unsafe {
            ibuilder_ffi::remote_cover::ibuilder_sftp_covers(
                self.host.as_ptr(),
                self.port,
                self.user.as_ptr(),
                kind.as_ptr(),
                self.pem.as_ptr(),
                std::ptr::null(),
                self.pin.as_ptr(),
                items.as_ptr(),
                keys,
                out.as_ptr(),
                budget,
                std::ptr::null_mut(),
                buf.as_mut_ptr(),
                buf.len() as i32,
            )
        };
        assert!(rc >= 0, "door failed: {rc}: {}", last_error());
        // SAFETY: the door NUL-terminates what it wrote.
        let text = unsafe { std::ffi::CStr::from_ptr(buf.as_ptr()) }
            .to_string_lossy()
            .into_owned();
        text.lines()
            .next()
            .unwrap_or("")
            .split('\t')
            .map(str::to_string)
            .collect()
    }
}

fn clone_into(src: &str, dir: &Path) -> (String, u64) {
    let name = Path::new(src)
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let dest = dir.join(&name);
    let _ = fs::remove_file(&dest);
    let st = Command::new("cp")
        .arg("-c")
        .arg(src)
        .arg(&dest)
        .status()
        .expect("cp");
    assert!(st.success(), "cp -c {src}");
    let size = fs::metadata(&dest).unwrap().len();
    (dest.to_string_lossy().into_owned(), size)
}

#[test]
#[ignore = "needs a throwaway sshd: see the header of this file"]
fn covers_of_real_games_over_a_real_sshd() {
    let (Some(addr), Some(user), Some(key), Some(dir), Some(fp), Some(keys)) = (
        env("IBUILDER_SFTP_TEST_ADDR"),
        env("IBUILDER_SFTP_TEST_USER"),
        env("IBUILDER_SFTP_TEST_KEY"),
        env("IBUILDER_SFTP_TEST_DIR"),
        env("IBUILDER_SFTP_TEST_FP"),
        env("IBUILDER_COVER_KEYS"),
    ) else {
        ibuilder_testkit::skip(
            "IBUILDER_SFTP_TEST_{ADDR,USER,KEY,DIR,FP} and IBUILDER_COVER_KEYS are not set (see the header of tests/remote_cover_real.rs)",
        );
        return;
    };
    let (nsp, xci, nup) = (
        env("IBUILDER_COVER_NSP"),
        env("IBUILDER_COVER_XCI"),
        env("IBUILDER_COVER_NUP"),
    );
    if nsp.is_none() && xci.is_none() && nup.is_none() {
        ibuilder_testkit::skip("none of IBUILDER_COVER_{NSP,XCI,NUP} is set");
        return;
    }
    let (host, port) = addr.rsplit_once(':').unwrap();
    let scratch = fs::canonicalize(&dir)
        .unwrap()
        .parent()
        .unwrap()
        .join("covers");
    let _ = fs::remove_dir_all(&scratch);
    fs::create_dir_all(&scratch).unwrap();
    let out = std::env::temp_dir().join(format!("ibuilder-remote-covers-{}", std::process::id()));
    let _ = fs::remove_dir_all(&out);
    let door = Door {
        host: CString::new(host).unwrap(),
        port: port.parse().unwrap(),
        user: CString::new(user).unwrap(),
        pem: CString::new(fs::read_to_string(&key).unwrap()).unwrap(),
        pin: CString::new(fp).unwrap(),
        keys: Some(CString::new(keys.clone()).unwrap()),
        out: out.clone(),
    };
    let parsed =
        hc_keys::Keys::parse(&fs::read_to_string(&keys).unwrap()).expect("prod.keys parses");
    const BUDGET: u64 = 4 << 20;

    let check = |label: &str, line: &[String], size: u64| -> u64 {
        let bytes: u64 = line[2].parse().unwrap();
        println!(
            "{label}: {} · {bytes} bytes read of {size} ({:.4} %) in {} requests · title {} {}",
            line[1],
            bytes as f64 * 100.0 / size as f64,
            line[3],
            line[4],
            line.get(5).cloned().unwrap_or_default()
        );
        assert!(bytes <= BUDGET, "{label}: the budget is {BUDGET}");
        assert!(
            bytes < size / 10 || size < 50_000_000,
            "{label}: the head, not the file"
        );
        bytes
    };

    if let Some(src) = nsp {
        let (remote, size) = clone_into(&src, &scratch);
        let line = door.cover("nsp", &remote, size, "nsp", true, 0);
        assert_eq!(line[1], "icon", "{line:?}");
        check("nsp", &line, size);
        // the oracle: the icon the build extracts from the local file (the control NCA of the chosen programme)
        let tmp = out.join("oracle-nsp");
        let opts = hc_vfs::extract::Options::default().without_romfs();
        hc_vfs::extract::extract_to_with(Path::new(&src), &parsed, &tmp, &opts)
            .expect("local extraction");
        assert!(
            fs::read(out.join("nsp.jpg")).unwrap() == fs::read(tmp.join("icon.jpg")).unwrap(),
            "the remote icon is the local icon, byte for byte"
        );
        // the same game without prod.keys: said so, nothing read
        let line = door.cover("nsp-nokeys", &remote, size, "nsp", false, 0);
        assert_eq!((line[1].as_str(), line[2].as_str()), ("keys", "0"));
        // a budget too small for even the headers: the generated cover is used, and the budget is kept
        let line = door.cover("nsp-tiny", &remote, size, "nsp", true, 20_000);
        assert_eq!(line[1], "budget", "{line:?}");
        assert!(line[2].parse::<u64>().unwrap() <= 20_000);
        let _ = fs::remove_file(&remote);
    }
    if let Some(src) = xci {
        let (remote, size) = clone_into(&src, &scratch);
        let line = door.cover("xci", &remote, size, "xci", true, 0);
        assert_eq!(line[1], "icon", "{line:?}");
        check("xci", &line, size);
        let jpeg = fs::read(out.join("xci.jpg")).unwrap();
        assert!(
            jpeg.len() > 10_000
                && jpeg[..2] == [0xFF, 0xD8]
                && jpeg[jpeg.len() - 2..] == [0xFF, 0xD9],
            "a whole JPEG"
        );
        let _ = fs::remove_file(&remote);
    }
    if let Some(src) = nup {
        let (remote, size) = clone_into(&src, &scratch);
        // no key is given to a .nup: none is needed
        let line = door.cover("nup", &remote, size, "nup", false, 0);
        assert_eq!(line[1], "icon", "{line:?}");
        check("nup", &line, size);
        let local = ibuilder_nup::application_icon(Path::new(&src)).expect("local icon");
        assert!(
            fs::read(out.join("nup.jpg")).unwrap()
                == local.icon.expect("the package carries an icon"),
            "the remote icon is the local icon, byte for byte"
        );
        let _ = fs::remove_file(&remote);
    }
    let _ = fs::remove_dir_all(&scratch);
    let _ = fs::remove_dir_all(&out);
}

/// `ibuilder_sftp_upload` through the C door against the real sshd: progress through the two int64, a cancel through the int, a read-only folder named by its code, and the
/// keys of the console refused by name.
#[test]
#[ignore = "needs a throwaway sshd: see the header of this file"]
fn upload_door_against_a_real_sshd() {
    let (Some(addr), Some(user), Some(key), Some(dir), Some(fp)) = (
        env("IBUILDER_SFTP_TEST_ADDR"),
        env("IBUILDER_SFTP_TEST_USER"),
        env("IBUILDER_SFTP_TEST_KEY"),
        env("IBUILDER_SFTP_TEST_DIR"),
        env("IBUILDER_SFTP_TEST_FP"),
    ) else {
        ibuilder_testkit::skip(
            "IBUILDER_SFTP_TEST_{ADDR,USER,KEY,DIR,FP} are not set (see the header of tests/remote_cover_real.rs)",
        );
        return;
    };
    let (host, port) = addr.rsplit_once(':').unwrap();
    let base = fs::canonicalize(&dir)
        .unwrap()
        .parent()
        .unwrap()
        .join("upload-door");
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(&base).unwrap();
    let local = base.join("Export.ipa");
    let bytes: Vec<u8> = (0..6_000_000u32)
        .map(|i| (i.wrapping_mul(2654435761) >> 9) as u8)
        .collect();
    fs::write(&local, &bytes).unwrap();
    let c = |s: &str| CString::new(s).unwrap();
    let (host, user, kind, pem, pin) = (
        c(host),
        c(&user),
        c("key"),
        c(&fs::read_to_string(&key).unwrap()),
        c(&fp),
    );
    let upload = |from: &Path, to: &str, cancel: *mut i32, progress: *mut i64| -> i32 {
        let (from, to) = (c(from.to_str().unwrap()), c(to));
        // SAFETY: NUL-terminated strings that outlive the call; `cancel` and `progress` are NULL or valid for the call.
        unsafe {
            ibuilder_ffi::sftp::ibuilder_sftp_upload(
                host.as_ptr(),
                port.parse().unwrap(),
                user.as_ptr(),
                kind.as_ptr(),
                pem.as_ptr(),
                std::ptr::null(),
                pin.as_ptr(),
                from.as_ptr(),
                to.as_ptr(),
                c"test".as_ptr(),
                cancel,
                progress,
            )
        }
    };
    let remote = format!("{}/NAS/Exports/Export.ipa", base.display());
    let mut progress = [0i64; 2];
    assert_eq!(
        upload(&local, &remote, std::ptr::null_mut(), progress.as_mut_ptr()),
        0,
        "{}",
        last_error()
    );
    assert_eq!(
        progress,
        [bytes.len() as i64, bytes.len() as i64],
        "done and total"
    );
    assert!(fs::read(&remote).unwrap() == bytes);
    // a cancel set before the call: the code, and the existing file stays
    let mut cancel = 1i32;
    assert_eq!(
        upload(&local, &remote, &mut cancel, std::ptr::null_mut()),
        ibuilder_ffi::sftp::E_SFTP_CANCELLED
    );
    assert!(fs::read(&remote).unwrap() == bytes);
    // a folder the user may not write to
    let ro = base.join("ro");
    fs::create_dir_all(&ro).unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&ro, fs::Permissions::from_mode(0o555)).unwrap();
    }
    let rc = upload(
        &local,
        &format!("{}/Export.ipa", ro.display()),
        std::ptr::null_mut(),
        std::ptr::null_mut(),
    );
    let words = last_error();
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&ro, fs::Permissions::from_mode(0o755)).unwrap();
    }
    assert_eq!(rc, ibuilder_ffi::sftp::E_SFTP_PERMISSION);
    assert!(words.contains("lecture seule"), "{words}");
    // the keys of the console never leave
    let secret = base.join("prod.keys");
    fs::write(&secret, b"not really keys").unwrap();
    assert_eq!(
        upload(
            &secret,
            &format!("{}/prod.keys", base.display()),
            std::ptr::null_mut(),
            std::ptr::null_mut()
        ),
        ibuilder_ffi::E_IO
    );
    assert!(last_error().contains("ne part jamais"), "{}", last_error());
    let part = ibuilder_sftp::part_name(&base.join("prod.keys").to_string_lossy(), "test");
    assert!(!Path::new(&part).exists());
    let _ = fs::remove_dir_all(&base);
}
