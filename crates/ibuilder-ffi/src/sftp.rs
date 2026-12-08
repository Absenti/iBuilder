//! NAS (SFTP): the app's door to `ibuilder-sftp`, for « Réglages › Sources › NAS (SFTP) ».
//!
//! Opt-in on the app side (nothing here runs unless the user filled in a server and pressed a button) and it talks to ONE `host:port`, the one it is given.
//! The server's key is read first without logging in ([`ibuilder_sftp_hostkey`]); every other call refuses a server whose key is not the pinned fingerprint
//! BEFORE the password or the key is used. The secret (a password, or a private key and its passphrase) is read from the caller's buffers for the call, wiped
//! when it ends, and is in no error text. Blocking: the caller runs these on a worker thread.
//!
//! * [`ibuilder_sftp_hostkey`]  `SHA256:<base64> TAB <algorithm>`; returns the length the whole text needs.
//! * [`ibuilder_sftp_list`]     `root TAB <folder as the server names it>`, `note TAB <text>`, then `file TAB <path under the folder> TAB <size> TAB <full remote path>`.
//! * [`ibuilder_sftp_download`] `remote` into `part` (a `.part` file: continued if it is there); `cancel` points to an int the caller sets to 1 to stop it (the part stays).
//!
//! * [`ibuilder_sftp_upload`]   `local` to the remote path `remote` (folders created; sent to `<remote>.part`, renamed when whole; a part left by a cut connection is continued);
//!   `cancel` as for the download; `progress` is NULL or points to two `int64` the call keeps up to date (bytes done, bytes total).
//!
//! Results: 0, a length, or `IBUILDER_E_BAD_ARG`, `IBUILDER_E_IO`, `IBUILDER_E_SFTP_HOSTKEY` (the server shows another key than the pinned one: nothing was sent;
//! `ibuilder_last_error()` has both fingerprints), `IBUILDER_E_SFTP_AUTH` (login refused), `IBUILDER_E_SFTP_CANCELLED`.

use std::os::raw::{c_char, c_int};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, Ordering};

use ibuilder_sftp::{Auth, Error, Login};

use super::{E_BAD_ARG, E_IO, E_PANIC, cstr, fill, guard, set_error};

pub const E_SFTP_HOSTKEY: c_int = -5;
/// The SFTP name of [`crate::E_CANCELLED`] (`IBUILDER_E_SFTP_CANCELLED`, kept for the callers that test it): the same value
pub const E_SFTP_CANCELLED: c_int = super::E_CANCELLED;
pub const E_SFTP_AUTH: c_int = -7;
/// `ibuilder_sftp_upload`: the server refuses to write there (read-only share, no right)
pub const E_SFTP_PERMISSION: c_int = -8;
/// `ibuilder_sftp_upload`: not enough room on the server (or a quota)
pub const E_SFTP_NOSPACE: c_int = -9;

fn code(e: &Error) -> c_int {
    match e {
        Error::HostKeyChanged { .. } => E_SFTP_HOSTKEY,
        Error::Cancelled => E_SFTP_CANCELLED,
        Error::AuthFailed => E_SFTP_AUTH,
        Error::Permission(_) => E_SFTP_PERMISSION,
        Error::NoSpace { .. } => E_SFTP_NOSPACE,
        _ => E_IO,
    }
}

fn fail(host: &str, e: &Error) -> c_int {
    set_error(format!("NAS {host} : {e}"));
    code(e)
}

fn port_of(p: c_int) -> Option<u16> {
    u16::try_from(p).ok().filter(|p| *p != 0)
}

fn auth_of(kind: &str, secret: &str, passphrase: Option<&str>) -> Option<Auth> {
    match kind {
        "password" => Some(Auth::password(secret)),
        "key" => Some(Auth::key(secret, passphrase)),
        _ => None,
    }
}

struct RelayGuard {
    done: std::sync::Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl RelayGuard {
    fn spawn(cancel: *mut c_int, stop: &std::sync::Arc<AtomicBool>) -> Self {
        let done = std::sync::Arc::new(AtomicBool::new(false));
        let handle = (!cancel.is_null()).then(|| {
            let (stop, done) = (stop.clone(), done.clone());
            let addr = cancel as usize;
            std::thread::spawn(move || {
                // SAFETY: the caller keeps the int alive until this function returns, and RelayGuard::drop joins this thread before that.
                let flag = unsafe { AtomicI32::from_ptr(addr as *mut i32) };
                while !done.load(Ordering::Relaxed) {
                    if flag.load(Ordering::Relaxed) != 0 {
                        stop.store(true, Ordering::Relaxed);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
            })
        });
        Self { done, handle }
    }
}

impl Drop for RelayGuard {
    fn drop(&mut self) {
        self.done.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// # Safety
/// `host` is NUL-terminated; `buf` is NULL or valid for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_sftp_hostkey(
    host: *const c_char,
    port: c_int,
    buf: *mut c_char,
    cap: c_int,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: NUL-terminated by contract.
        let Some(host) = (unsafe { cstr(host) }) else {
            return E_BAD_ARG;
        };
        let Some(port) = port_of(port) else {
            return E_BAD_ARG;
        };
        if cap < 0 || (buf.is_null() && cap > 0) {
            return E_BAD_ARG;
        }
        match ibuilder_sftp::host_key(&host, port) {
            // SAFETY: `buf` is valid for `cap` bytes by contract.
            Ok(k) => unsafe { fill(buf, cap, &format!("{}\t{}", k.fingerprint, k.algorithm)) },
            Err(e) => fail(&host, &e),
        }
    })
}

/// # Safety
/// The strings are NUL-terminated (`passphrase` and `folder` may be NULL); `buf` is NULL or valid for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_sftp_list(
    host: *const c_char,
    port: c_int,
    user: *const c_char,
    auth_kind: *const c_char,
    secret: *const c_char,
    passphrase: *const c_char,
    pinned: *const c_char,
    folder: *const c_char,
    buf: *mut c_char,
    cap: c_int,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: NUL-terminated by contract.
        let (Some(host), Some(user), Some(kind), Some(secret), Some(pinned)) = (
            unsafe { cstr(host) },
            unsafe { cstr(user) },
            unsafe { cstr(auth_kind) },
            unsafe { cstr(secret) },
            unsafe { cstr(pinned) },
        ) else {
            return E_BAD_ARG;
        };
        // SAFETY: NULL or NUL-terminated by contract.
        let (passphrase, folder) = unsafe { (cstr(passphrase), cstr(folder)) };
        let (Some(port), Some(auth)) = (
            port_of(port),
            auth_of(&kind, &secret, passphrase.as_deref()),
        ) else {
            return E_BAD_ARG;
        };
        if cap < 0 || (buf.is_null() && cap > 0) {
            return E_BAD_ARG;
        }
        let login = Login {
            host: &host,
            port,
            user: &user,
            auth: &auth,
            pinned: &pinned,
        };
        match ibuilder_sftp::list(&login, folder.as_deref().unwrap_or("")) {
            Ok((entries, root, note)) => {
                let clean = |s: &str| s.replace(['\t', '\n', '\r'], " ");
                let mut out = format!("root\t{}\n", clean(&root));
                if let Some(n) = note {
                    out.push_str(&format!("note\t{}\n", clean(&n)));
                }
                for e in entries {
                    out.push_str(&format!(
                        "file\t{}\t{}\t{}\n",
                        clean(&e.rel),
                        e.size,
                        clean(&e.path)
                    ));
                }
                // SAFETY: `buf` is valid for `cap` bytes by contract.
                unsafe { fill(buf, cap, &out) }
            }
            Err(e) => fail(&host, &e),
        }
    })
}

/// # Safety
/// The strings are NUL-terminated (`passphrase` and `folder` may be NULL); `buf` is NULL or valid for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_sftp_list_dirs(
    host: *const c_char,
    port: c_int,
    user: *const c_char,
    auth_kind: *const c_char,
    secret: *const c_char,
    passphrase: *const c_char,
    pinned: *const c_char,
    folder: *const c_char,
    buf: *mut c_char,
    cap: c_int,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: NUL-terminated by contract.
        let (Some(host), Some(user), Some(kind), Some(secret), Some(pinned)) = (
            unsafe { cstr(host) },
            unsafe { cstr(user) },
            unsafe { cstr(auth_kind) },
            unsafe { cstr(secret) },
            unsafe { cstr(pinned) },
        ) else {
            return E_BAD_ARG;
        };
        // SAFETY: NULL or NUL-terminated by contract.
        let (passphrase, folder) = unsafe { (cstr(passphrase), cstr(folder)) };
        let (Some(port), Some(auth)) = (
            port_of(port),
            auth_of(&kind, &secret, passphrase.as_deref()),
        ) else {
            return E_BAD_ARG;
        };
        if cap < 0 || (buf.is_null() && cap > 0) {
            return E_BAD_ARG;
        }
        let login = Login {
            host: &host,
            port,
            user: &user,
            auth: &auth,
            pinned: &pinned,
        };
        match ibuilder_sftp::list_dirs(&login, folder.as_deref().unwrap_or("")) {
            Ok((dirs, root)) => {
                let clean = |s: &str| s.replace(['\t', '\n', '\r'], " ");
                let mut out = format!("root\t{}\n", clean(&root));
                for d in dirs {
                    out.push_str(&format!("dir\t{}\n", clean(&d)));
                }
                // SAFETY: `buf` is valid for `cap` bytes by contract.
                unsafe { fill(buf, cap, &out) }
            }
            Err(e) => fail(&host, &e),
        }
    })
}

/// # Safety
/// The strings are NUL-terminated (`passphrase` may be NULL); `cancel` is NULL or points to an `int` that stays valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_sftp_download(
    host: *const c_char,
    port: c_int,
    user: *const c_char,
    auth_kind: *const c_char,
    secret: *const c_char,
    passphrase: *const c_char,
    pinned: *const c_char,
    remote: *const c_char,
    part: *const c_char,
    cancel: *mut c_int,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: NUL-terminated by contract.
        let (
            Some(host),
            Some(user),
            Some(kind),
            Some(secret),
            Some(pinned),
            Some(remote),
            Some(part),
        ) = (
            unsafe { cstr(host) },
            unsafe { cstr(user) },
            unsafe { cstr(auth_kind) },
            unsafe { cstr(secret) },
            unsafe { cstr(pinned) },
            unsafe { cstr(remote) },
            unsafe { cstr(part) },
        )
        else {
            return E_BAD_ARG;
        };
        // SAFETY: NULL or NUL-terminated by contract.
        let passphrase = unsafe { cstr(passphrase) };
        let (Some(port), Some(auth)) = (
            port_of(port),
            auth_of(&kind, &secret, passphrase.as_deref()),
        ) else {
            return E_BAD_ARG;
        };
        let login = Login {
            host: &host,
            port,
            user: &user,
            auth: &auth,
            pinned: &pinned,
        };
        // The caller's flag is an int it sets from another thread; the library polls a bool, so a small relay thread copies it.
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let _relay = RelayGuard::spawn(cancel, &stop);
        let r = ibuilder_sftp::download(&login, &remote, Path::new(&part), &stop, &mut |_, _| {});
        drop(_relay);
        match r {
            Ok(_) => 0,
            Err(e) => fail(&host, &e),
        }
    })
}

/// Sends `local` to `remote` (a full remote path; the folders above it are created). The bytes go to `<remote>.part`, renamed once whole (the old file is replaced
/// only then); a part left by a cut connection or a cancel is continued after its last 64 KB were checked against the local file. `cancel` is NULL or points to an
/// `int` the caller sets to 1 to stop (the part stays); `progress` is NULL or points to two `int64`, updated about four times a second: bytes done, bytes total.
/// Returns 0, or `IBUILDER_E_SFTP_PERMISSION` (a read-only share), `IBUILDER_E_SFTP_NOSPACE` (full disk or quota), `IBUILDER_E_SFTP_CANCELLED`, `IBUILDER_E_SFTP_HOSTKEY`,
/// `IBUILDER_E_SFTP_AUTH`, `IBUILDER_E_IO`; `ibuilder_last_error()` says it in words.
///
/// # Safety
/// The strings are NUL-terminated (`passphrase` may be NULL); `cancel` is NULL or points to an `int`, and `progress` is NULL or points to two `int64`, both valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_sftp_upload(
    host: *const c_char,
    port: c_int,
    user: *const c_char,
    auth_kind: *const c_char,
    secret: *const c_char,
    passphrase: *const c_char,
    pinned: *const c_char,
    local: *const c_char,
    remote: *const c_char,
    cancel: *mut c_int,
    progress: *mut i64,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: NUL-terminated by contract.
        let (
            Some(host),
            Some(user),
            Some(kind),
            Some(secret),
            Some(pinned),
            Some(local),
            Some(remote),
        ) = (
            unsafe { cstr(host) },
            unsafe { cstr(user) },
            unsafe { cstr(auth_kind) },
            unsafe { cstr(secret) },
            unsafe { cstr(pinned) },
            unsafe { cstr(local) },
            unsafe { cstr(remote) },
        )
        else {
            return E_BAD_ARG;
        };
        // SAFETY: NULL or NUL-terminated by contract.
        let passphrase = unsafe { cstr(passphrase) };
        let (Some(port), Some(auth)) = (
            port_of(port),
            auth_of(&kind, &secret, passphrase.as_deref()),
        ) else {
            return E_BAD_ARG;
        };
        let login = Login {
            host: &host,
            port,
            user: &user,
            auth: &auth,
            pinned: &pinned,
        };
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let _relay = RelayGuard::spawn(cancel, &stop);
        let prog = (!progress.is_null()).then(|| {
            // SAFETY: two valid, aligned int64 for the call by contract; only read and written atomically.
            unsafe {
                (
                    AtomicI64::from_ptr(progress),
                    AtomicI64::from_ptr(progress.add(1)),
                )
            }
        });
        let r = ibuilder_sftp::upload(&login, Path::new(&local), &remote, &stop, &mut |d, t| {
            if let Some((a, b)) = &prog {
                a.store(d as i64, Ordering::Relaxed);
                b.store(t as i64, Ordering::Relaxed);
            }
        });
        drop(_relay);
        match r {
            Ok(_) => 0,
            Err(e) => fail(&host, &e),
        }
    })
}
