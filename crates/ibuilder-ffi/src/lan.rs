//! Réseau local (HyperForge LAN): the app's door to `hc-forge-lan`'s client, for « Réglages › Sources ».
//!
//! Opt-in on the app side (nothing here runs unless the user typed an address and pressed a button) and
//! it talks to ONE address, the one it is given: no discovery, no multicast, no broadcast.  The protocol
//! (IBFL0001) has no authentication and no encryption: the app says so on screen.
//!
//! * [`ibuilder_lan_list_cancellable`] `HELLO` + `LIST`: one game per line, `title_id TAB name TAB version TAB payload TAB size`
//!   (tabs and line breaks inside a field are replaced by a blank).  Returns the length the whole text needs.
//! * [`ibuilder_lan_download_cancellable`] `HELLO` + `LIST` + `GET`s into `<dest>/<TitleID>/<payload>.part`, renamed once
//!   the SHA-256 of `LIST` matches; a part left by a cut connection is resumed.  The path of the finished file
//!   is copied into `out_path`.  Blocking: the caller runs it on a worker thread and reads the size of the
//!   `.part` to show progress.
//! * [`ibuilder_lan_list`] / [`ibuilder_lan_download`]: the same with no cancel flag.
//!
//! The cancel flag (an `int` the caller sets to non-zero from another thread) is honoured at every step: the name resolution and the
//! TCP connect, the `HELLO` exchange, `LIST`, every chunk and blocked read, and the hashes; the call then returns [`E_CANCELLED`].
//! A failure that is not the cancel's doing (a full disk, a hash mismatch, a file in the way) keeps its own code and message.

use std::os::raw::{c_char, c_int};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

use hc_forge_lan::{Client, ClientOptions};

use super::{E_BAD_ARG, E_CANCELLED, E_IO, E_PANIC, cstr, fill, guard, set_error};

/// The caller's `int *cancel` as the `AtomicBool` `hc-forge-lan` watches: a thread copies a non-zero value over (every [`hc_forge_lan::CANCEL_POLL`]) until the
/// bridge is dropped, which stops and joins it (a panic unwinding through the call drops it too), so `cancel` is never read after the call returns.
pub(crate) struct CancelBridge {
    flag: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl CancelBridge {
    /// # Safety
    /// `cancel` is NULL (never cancelled) or points to an `int`, 4-byte aligned, that stays valid until the bridge is dropped.
    pub(crate) unsafe fn new(cancel: *mut c_int) -> CancelBridge {
        let flag = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let mut handle = None;
        if !cancel.is_null() {
            // SAFETY: valid and aligned by contract; read atomically (the caller writes it from another thread).
            let set = unsafe { AtomicI32::from_ptr(cancel) }.load(Ordering::Relaxed) != 0;
            if set {
                flag.store(true, Ordering::Relaxed);
            } else {
                let addr = cancel as usize;
                let (f, st) = (Arc::clone(&flag), Arc::clone(&stop));
                handle = Some(std::thread::spawn(move || {
                    while !st.load(Ordering::Relaxed) {
                        // SAFETY: `cancel` stays valid until `drop` has joined this thread.
                        if unsafe { AtomicI32::from_ptr(addr as *mut i32) }.load(Ordering::Relaxed)
                            != 0
                        {
                            f.store(true, Ordering::Relaxed);
                            break;
                        }
                        std::thread::park_timeout(hc_forge_lan::CANCEL_POLL);
                    }
                }));
            }
        }
        CancelBridge { flag, stop, handle }
    }

    pub(crate) fn flag(&self) -> &AtomicBool {
        &self.flag
    }

    /// The flag itself, for a closure that outlives a borrow of the bridge (a cover transport): it is set, never cleared, while the bridge lives.
    pub(crate) fn shared(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.flag)
    }

    pub(crate) fn is_set(&self) -> bool {
        self.flag.load(Ordering::Relaxed)
    }
}

impl Drop for CancelBridge {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            h.thread().unpark();
            let _ = h.join();
        }
    }
}

const LIST_CANCELLED: &str = "liste réseau local annulée";
const DOWNLOAD_CANCELLED: &str = "téléchargement réseau local annulé";

/// The C code of a LAN failure, with `ibuilder_last_error()` set: [`E_CANCELLED`] for [`hc_forge_lan::Error::Cancelled`] (the client already told a cancel's own
/// transport failures from real ones), [`E_IO`] with the reason otherwise.
fn lan_error(addr: &str, cancelled: &str, e: hc_forge_lan::Error) -> c_int {
    match e {
        hc_forge_lan::Error::Cancelled => {
            set_error(cancelled);
            E_CANCELLED
        }
        e => {
            set_error(format!("réseau local {addr}: {e}"));
            E_IO
        }
    }
}

/// A field of the TSV: no tab, no line break.
fn clean(s: &str) -> String {
    s.chars()
        .map(|c| {
            if matches!(c, '\t' | '\n' | '\r') {
                ' '
            } else {
                c
            }
        })
        .collect()
}

/// # Safety
/// `addr` is NUL-terminated (`host:port`); `buf` is NULL or valid for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_lan_list(
    addr: *const c_char,
    buf: *mut c_char,
    cap: c_int,
) -> c_int {
    // SAFETY: same contract as ibuilder_lan_list_cancellable with NULL cancel.
    unsafe { ibuilder_lan_list_cancellable(addr, std::ptr::null_mut(), buf, cap) }
}

/// # Safety
/// `addr` is NUL-terminated (`host:port`); `cancel` is NULL or points to an `int` valid for the call; `buf` is NULL or valid for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_lan_list_cancellable(
    addr: *const c_char,
    cancel: *mut c_int,
    buf: *mut c_char,
    cap: c_int,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: NUL-terminated by contract.
        let Some(addr) = (unsafe { cstr(addr) }) else {
            return E_BAD_ARG;
        };
        if cap < 0 || (buf.is_null() && cap > 0) {
            return E_BAD_ARG;
        }
        // SAFETY: `cancel` is NULL or valid for the call; the bridge is dropped before this returns.
        let bridge = unsafe { CancelBridge::new(cancel) };
        if bridge.is_set() {
            return lan_error(&addr, LIST_CANCELLED, hc_forge_lan::Error::Cancelled);
        }
        let games = Client::connect_with_cancel(&addr, &ClientOptions::default(), bridge.flag())
            .and_then(|mut c| c.list_with_cancel(bridge.flag()));
        drop(bridge);
        let games = match games {
            Ok(g) => g,
            Err(e) => return lan_error(&addr, LIST_CANCELLED, e),
        };
        let mut out = String::new();
        for g in games {
            out.push_str(&format!(
                "{}\t{}\t{}\t{}\t{}\n",
                clean(&g.title_id),
                clean(&g.name),
                clean(&g.version),
                clean(&g.payload_name),
                g.size
            ));
        }
        // SAFETY: `buf` is valid for `cap` bytes by contract.
        unsafe { fill(buf, cap, &out) }
    })
}

/// # Safety
/// `addr`, `title_id` and `dest_dir` are NUL-terminated; `out_path` is NULL or valid for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_lan_download(
    addr: *const c_char,
    title_id: *const c_char,
    dest_dir: *const c_char,
    out_path: *mut c_char,
    cap: c_int,
) -> c_int {
    // SAFETY: same contract as ibuilder_lan_download_cancellable with NULL cancel.
    unsafe {
        ibuilder_lan_download_cancellable(
            addr,
            title_id,
            dest_dir,
            std::ptr::null_mut(),
            out_path,
            cap,
        )
    }
}

/// # Safety
/// `addr`, `title_id` and `dest_dir` are NUL-terminated; `cancel` is NULL or points to an `int` valid for the call; `out_path` is NULL or valid for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_lan_download_cancellable(
    addr: *const c_char,
    title_id: *const c_char,
    dest_dir: *const c_char,
    cancel: *mut c_int,
    out_path: *mut c_char,
    cap: c_int,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: NUL-terminated by contract.
        let (Some(addr), Some(title_id), Some(dest)) =
            (unsafe { cstr(addr) }, unsafe { cstr(title_id) }, unsafe {
                cstr(dest_dir)
            })
        else {
            return E_BAD_ARG;
        };
        if cap < 0 || (out_path.is_null() && cap > 0) {
            return E_BAD_ARG;
        }
        // SAFETY: `cancel` is NULL or valid for the call; the bridge is dropped before this returns.
        let bridge = unsafe { CancelBridge::new(cancel) };
        if bridge.is_set() {
            return lan_error(&addr, DOWNLOAD_CANCELLED, hc_forge_lan::Error::Cancelled);
        }
        let report = Client::connect_with_cancel(&addr, &ClientOptions::default(), bridge.flag())
            .and_then(|mut c| c.download_with_cancel(&title_id, Path::new(&dest), bridge.flag()));
        drop(bridge);
        match report {
            Ok(r) => {
                // SAFETY: `out_path` is valid for `cap` bytes by contract.
                unsafe { fill(out_path, cap, &r.path.to_string_lossy()) };
                0
            }
            Err(e) => lan_error(&addr, DOWNLOAD_CANCELLED, e),
        }
    })
}
