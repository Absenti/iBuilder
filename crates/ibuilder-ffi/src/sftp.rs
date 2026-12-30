//! NAS (SFTP): the app's door to `ibuilder-sftp`, for « Réglages › Sources › NAS (SFTP) » (contract: `ibuilder.h`).
//!
//! It talks to ONE `host:port`, the one it is given. The server's key is read first without logging in ([`ibuilder_sftp_hostkey`]); every other call refuses a
//! server whose key is not the pinned fingerprint BEFORE the password or the key is used. The secret is read from the caller's buffers for the call, wiped when
//! it ends, and is in no error text. The calls block: the caller runs them on a worker thread.

use std::os::raw::{c_char, c_int};
use std::path::Path;
use std::sync::atomic::{AtomicI64, Ordering};

use ibuilder_sftp::{Auth, Error, Login};

use super::lan::CancelBridge;
use super::{E_BAD_ARG, E_IO, E_PANIC, cstr, cstr_secret, fill, guard, set_error};

pub const E_SFTP_HOSTKEY: c_int = -5;
/// The SFTP name of [`crate::E_CANCELLED`] (`IBUILDER_E_SFTP_CANCELLED`, kept for the callers that test it): the same value
pub const E_SFTP_CANCELLED: c_int = super::E_CANCELLED;
pub const E_SFTP_AUTH: c_int = -7;
/// `ibuilder_sftp_upload`: the server refuses to write there (read-only share, no right)
pub const E_SFTP_PERMISSION: c_int = -8;
/// Not enough room (on the server during upload, or on the device during download) or a quota
pub const E_SFTP_NOSPACE: c_int = -9;
/// The remote file does not exist (`SSH_FX_NO_SUCH_FILE`): retrying will not help
pub const E_SFTP_NOT_FOUND: c_int = -10;
/// The private key cannot be read or the server host key type is unsupported: retrying will not help
pub const E_SFTP_BAD_KEY: c_int = -11;

fn code(e: &Error) -> c_int {
    match e {
        Error::HostKeyChanged { .. } => E_SFTP_HOSTKEY,
        Error::Cancelled => E_SFTP_CANCELLED,
        Error::AuthFailed => E_SFTP_AUTH,
        Error::Permission(_) => E_SFTP_PERMISSION,
        Error::NoSpace { .. } | Error::LocalNoSpace(_) => E_SFTP_NOSPACE,
        Error::NotFound(_) => E_SFTP_NOT_FOUND,
        Error::BadKey(_) | Error::HostKeyUnsupported => E_SFTP_BAD_KEY,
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

/// The server a call talks to and as whom, from the seven arguments every call but [`ibuilder_sftp_hostkey`] starts with.
pub(crate) struct Nas {
    pub(crate) host: String,
    port: u16,
    user: String,
    auth: Auth,
    pinned: String,
}

impl Nas {
    /// `None` (the caller's `E_BAD_ARG`) for a missing string (only `passphrase` may be), a bad port, an unknown `auth_kind`
    ///
    /// # Safety
    /// The strings are NULL or NUL-terminated.
    pub(crate) unsafe fn read(
        host: *const c_char,
        port: c_int,
        user: *const c_char,
        auth_kind: *const c_char,
        secret: *const c_char,
        passphrase: *const c_char,
        pinned: *const c_char,
    ) -> Option<Nas> {
        // SAFETY: the caller's contract.
        let (host, user, kind, pinned) =
            unsafe { (cstr(host)?, cstr(user)?, cstr(auth_kind)?, cstr(pinned)?) };
        // SAFETY: the caller's contract.
        let (secret, passphrase) = unsafe { (cstr_secret(secret)?, cstr_secret(passphrase)) };
        let auth = match kind.as_str() {
            "password" => Auth::password(&secret),
            "key" => Auth::key(&secret, passphrase.as_deref()),
            _ => return None,
        };
        Some(Nas {
            host,
            port: port_of(port)?,
            user,
            auth,
            pinned,
        })
    }

    pub(crate) fn login(&self) -> Login<'_> {
        Login {
            host: &self.host,
            port: self.port,
            user: &self.user,
            auth: &self.auth,
            pinned: &self.pinned,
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
/// The strings are NUL-terminated (`passphrase` and `folder` may be NULL); `cancel` is NULL or points to an `int` that stays valid for the call; `buf` is NULL or valid for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_sftp_list_cancellable(
    host: *const c_char,
    port: c_int,
    user: *const c_char,
    auth_kind: *const c_char,
    secret: *const c_char,
    passphrase: *const c_char,
    pinned: *const c_char,
    folder: *const c_char,
    cancel: *mut c_int,
    buf: *mut c_char,
    cap: c_int,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: NULL or NUL-terminated by contract.
        let Some(nas) =
            (unsafe { Nas::read(host, port, user, auth_kind, secret, passphrase, pinned) })
        else {
            return E_BAD_ARG;
        };
        // SAFETY: NULL or NUL-terminated by contract.
        let folder = unsafe { cstr(folder) };
        if cap < 0 || (buf.is_null() && cap > 0) {
            return E_BAD_ARG;
        }
        // SAFETY: NULL or an int valid for the call by contract.
        let bridge = unsafe { CancelBridge::new(cancel) };
        let listed =
            ibuilder_sftp::list_until(&nas.login(), folder.as_deref().unwrap_or(""), bridge.flag());
        match listed {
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
            Err(e) => fail(&nas.host, &e),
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
        // SAFETY: NULL or NUL-terminated by contract.
        let Some(nas) =
            (unsafe { Nas::read(host, port, user, auth_kind, secret, passphrase, pinned) })
        else {
            return E_BAD_ARG;
        };
        // SAFETY: NULL or NUL-terminated by contract.
        let folder = unsafe { cstr(folder) };
        if cap < 0 || (buf.is_null() && cap > 0) {
            return E_BAD_ARG;
        }
        match ibuilder_sftp::list_dirs(&nas.login(), folder.as_deref().unwrap_or("")) {
            Ok((dirs, root)) => {
                let clean = |s: &str| s.replace(['\t', '\n', '\r'], " ");
                let mut out = format!("root\t{}\n", clean(&root));
                for d in dirs {
                    out.push_str(&format!("dir\t{}\n", clean(&d)));
                }
                // SAFETY: `buf` is valid for `cap` bytes by contract.
                unsafe { fill(buf, cap, &out) }
            }
            Err(e) => fail(&nas.host, &e),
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
        // SAFETY: NULL or NUL-terminated by contract.
        let (Some(nas), Some(remote), Some(part)) = (
            unsafe { Nas::read(host, port, user, auth_kind, secret, passphrase, pinned) },
            unsafe { cstr(remote) },
            unsafe { cstr(part) },
        ) else {
            return E_BAD_ARG;
        };
        // SAFETY: NULL or an int valid for the call by contract.
        let bridge = unsafe { CancelBridge::new(cancel) };
        let mut stats = ibuilder_sftp::DownloadStats::default();
        let r = ibuilder_sftp::download_with_stats(
            &nas.login(),
            &remote,
            Path::new(&part),
            bridge.flag(),
            &mut |_, _| {},
            &mut stats,
        );
        LAST_STATS.with(|s| *s.borrow_mut() = stats.to_string());
        match r {
            Ok(_) => 0,
            Err(e) => fail(&nas.host, &e),
        }
    })
}

thread_local! {
    static LAST_STATS: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

/// What the last `ibuilder_sftp_download` of this thread did, whether it ended or was stopped: `from=<offset> bytes=<n> connect_ms= wait_ms= write_ms= replies= first= min= max= reprobes=`
/// (the sizes are the server's replies, in bytes). Returns the length the text needs.
///
/// # Safety
/// `buf` is NULL or valid for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_sftp_download_stats(buf: *mut c_char, cap: c_int) -> c_int {
    guard(0, || {
        let s = LAST_STATS.with(|s| s.borrow().clone());
        // SAFETY: the caller's contract.
        unsafe { fill(buf, cap, &s) }
    })
}

/// Sends `local` to `remote` (contract: `ibuilder.h`): the bytes go to `<remote>.<installation>.part`, renamed once whole; a part left by a cut connection or a
/// cancel is continued after its last 64 KB were checked against the local file. `cancel` is NULL or points to an `int` the caller sets to 1 to stop;
/// `progress` is NULL or points to two `int64`: bytes done, bytes total.
///
/// # Safety
/// The strings are NUL-terminated (`passphrase` may be NULL); `cancel` is NULL or points to an `int`, and `progress` is NULL or points to two `int64`, both
/// valid for the call.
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
    install: *const c_char,
    cancel: *mut c_int,
    progress: *mut i64,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: NULL or NUL-terminated by contract.
        let (Some(nas), Some(local), Some(remote), Some(install)) = (
            unsafe { Nas::read(host, port, user, auth_kind, secret, passphrase, pinned) },
            unsafe { cstr(local) },
            unsafe { cstr(remote) },
            unsafe { cstr(install) },
        ) else {
            return E_BAD_ARG;
        };
        // SAFETY: NULL or an int valid for the call by contract.
        let bridge = unsafe { CancelBridge::new(cancel) };
        let prog = (!progress.is_null()).then(|| {
            // SAFETY: two valid, aligned int64 for the call by contract; only read and written atomically.
            unsafe {
                (
                    AtomicI64::from_ptr(progress),
                    AtomicI64::from_ptr(progress.add(1)),
                )
            }
        });
        let r = ibuilder_sftp::upload(
            &nas.login(),
            Path::new(&local),
            &remote,
            &install,
            bridge.flag(),
            &mut |d, t| {
                if let Some((a, b)) = &prog {
                    a.store(d as i64, Ordering::Relaxed);
                    b.store(t as i64, Ordering::Relaxed);
                }
            },
        );
        match r {
            Ok(_) => 0,
            Err(e) => fail(&nas.host, &e),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;
    use std::sync::atomic::AtomicI32;

    /// A refresh cancelled while the NAS has accepted the connection and says nothing: the caller's int is heard and answered with the cancel's code.
    #[test]
    fn a_listing_is_cancelled_while_it_connects() {
        let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = silent.local_addr().unwrap().port();
        let c = |s: &str| CString::new(s).unwrap();
        let (h, u, k, s, p) = (
            c("127.0.0.1"),
            c("nas"),
            c("password"),
            c("x"),
            c("SHA256:x"),
        );
        let cancel = AtomicI32::new(0);
        let mut buf = [0 as c_char; 64];
        let t = std::time::Instant::now();
        let rc = std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(std::time::Duration::from_millis(200));
                cancel.store(1, Ordering::Relaxed);
            });
            // SAFETY: every pointer outlives the call; `cancel` is only written atomically.
            unsafe {
                ibuilder_sftp_list_cancellable(
                    h.as_ptr(),
                    port as c_int,
                    u.as_ptr(),
                    k.as_ptr(),
                    s.as_ptr(),
                    std::ptr::null(),
                    p.as_ptr(),
                    std::ptr::null(),
                    cancel.as_ptr(),
                    buf.as_mut_ptr(),
                    64,
                )
            }
        });
        assert_eq!(rc, E_SFTP_CANCELLED);
        assert!(t.elapsed().as_secs() < 5, "{:?}", t.elapsed());
    }

    #[test]
    fn non_retryable_sftp_errors_do_not_map_to_io() {
        assert_eq!(code(&Error::BadKey("bad".into())), E_SFTP_BAD_KEY);
        assert_eq!(code(&Error::HostKeyUnsupported), E_SFTP_BAD_KEY);
        assert_eq!(code(&Error::NotFound("gone".into())), E_SFTP_NOT_FOUND);
        assert_eq!(code(&Error::LocalNoSpace("full".into())), E_SFTP_NOSPACE);
        assert_ne!(code(&Error::BadKey("bad".into())), E_IO);
        assert_ne!(code(&Error::HostKeyUnsupported), E_IO);
        assert_ne!(code(&Error::NotFound("gone".into())), E_IO);
        assert_ne!(code(&Error::LocalNoSpace("full".into())), E_IO);
        assert_eq!(code(&Error::Io("reset".into())), E_IO);
    }
}
