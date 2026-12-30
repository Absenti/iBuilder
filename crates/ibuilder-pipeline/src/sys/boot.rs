//! Stage 5: dlopen the signed framework in THIS process and call the host's `dm_host_probe_boot`, with the ways to quit a game and the host-side half of the
//! live shaders. The guest runs inside this process and its SIGTERM ends it, so `boot` may never come back: the evidence is already in the logs on disk.
//!
//! The host's C entry points this file uses (all looked up with `dlsym`: an older host without one still boots, with a log line saying what is missing):
//! `dm_host_probe_boot(patched, modules, profile) -> int`, `dm_front_set_layer(layer)` (the game view's CAMetalLayer: without it the engine draws nothing),
//! `nvn_live_set(handler)` / `nvn_live_ready()` (live shaders), `dm_front_pad_create` / `dm_front_pad_layout` (the touch gamepad, looked up by the app's view),
//! `dm_lan_apply_saved_peers()` / `dm_lan_discovery_start()` (local multiplayer, engine-patches-next/0566).

use crate::adapters::{BootHost, BootRequest, BootResult};
use crate::ctx::View;
use crate::env::RealEnv;
use crate::live::LiveQueue;
use crate::log::Log;
use crate::sys::{self, fwload, redirect, vm};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicPtr, Ordering};
use std::sync::{Arc, Condvar, Mutex};

/// The game view's CAMetalLayer, from the managed side: handed to the host right after the framework is dlopen'd. The caller retains it (this crate has no CoreFoundation).
static GAME_LAYER: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
/// The app's file-system seam (`hyper_fs_ops_t`, contracts/hyper_abi.h seam 1), from the C ABI crate (`ibuilder_hyper_fs_ops`, registered at `ibuilder_create`): handed to the host's
/// `dm_romfs_set_fs_ops` right after the dlopen, so a DMROMFS2 image whose sidecar is DMSRC002 (an NCA RomFS mounted in place) can be read. Static for the whole process; null = none.
static FS_OPS: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
/// The dlopen handle of the host, once the framework has landed (the managed side may then ask it for the touch gamepad).
static HOST: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
/// A boot's number: its time limit is armed for it alone (a timer whose boot is no longer the current one stands down).
static BOOT_GEN: AtomicI32 = AtomicI32::new(0);
/// The low-ceiling case: the guest block is taken right after the dlopen, not at launch.
static RESERVE_LATER: AtomicBool = AtomicBool::new(false);
/// `early_init` took the reserve decision at launch (a build or a boot-only request was there). When it did not (the first boot right after a build made in this session), the boot
/// takes it after the dlopen, with the ceiling measured at launch ([`LAUNCH_CEILING`]): measured after a build and a 137 MB dlopen, the memory left would read lower and reserve a block a
/// high-ceiling device does not need.
static EARLY_INIT_DECIDED: AtomicBool = AtomicBool::new(false);
/// `sys::mem::available_bytes()` at launch, before anything of the app ran (0: not measured).
static LAUNCH_CEILING: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// The queue the host's `live_handler` callback talks to.
static LIVE: Mutex<Option<Arc<LiveQueue>>> = Mutex::new(None);
/// The boot under way, as the player's in-process quit sees it: the host's entry point runs on a thread of its own ([`run_probe_boot`]) and the chain's thread waits here for it to come
/// back OR for the quit to have torn the host down (the guest's main thread is then gone: the engine's teardown ends every guest thread with `pthread_exit`).
static BOOT_STATE: Mutex<BootState> = Mutex::new(BootState {
    active: false,
    returned: None,
    tearing: false,
    quit: false,
});
static BOOT_CV: Condvar = Condvar::new();
/// The host of this process was torn down by an in-process quit: its writable data still holds the last game's state, so it is never booted again in this process (a new launch of the app
/// boots it fresh). The app checks it first ([`host_torn_down`]) and tells the player; the boot refuses as well.
static TORN_DOWN: AtomicBool = AtomicBool::new(false);
/// The host's boot ended in this process without the player's quit, after the dlopen ([`host_spent_after_boot`]). Its image and writable data stay (dyld never
/// unloads a framework), so it is not booted again in this process ([`host_spent`]). Apart from [`TORN_DOWN`], which the app reads as « the player quit ».
static ENDED: AtomicBool = AtomicBool::new(false);
/// The last boot was refused because only a new process can boot: another build of the framework is already loaded in this process (sys::fwload), or this process's host is
/// spent ([`host_spent`]), or a build left this process too little address space ([`vm::needs_new_process`]). The app tells the player to close and reopen it.
static RELOAD_REFUSED: AtomicBool = AtomicBool::new(false);

/// A build ran in this process (`chain::run_chain`): its address space is in pieces, and a boot that finds less room than a new process has is refused ([`vm::needs_new_process`]).
static BUILT_HERE: AtomicBool = AtomicBool::new(false);

/// A build starts in this process (see [`BUILT_HERE`]).
pub fn note_build_in_process() {
    BUILT_HERE.store(true, Ordering::SeqCst);
}

/// Whether the app currently holds a signing certificate (.p12): -1 unknown, 0 absent, 1 present.
static HAS_SIGNING_CERT: AtomicI32 = AtomicI32::new(-1);
/// Tests: held by every writer of [`HAS_SIGNING_CERT`] (the assembler's stamp too) and by the test that reads it back, which the parallel test threads would race
#[cfg(test)]
pub(crate) static SIGNING_CERT_TEST_LOCK: Mutex<()> = Mutex::new(());

pub fn set_has_signing_cert(present: Option<bool>) {
    let v = match present {
        Some(true) => 1,
        Some(false) => 0,
        None => -1,
    };
    HAS_SIGNING_CERT.store(v, Ordering::SeqCst);
}

pub fn has_signing_cert() -> Option<bool> {
    match HAS_SIGNING_CERT.load(Ordering::SeqCst) {
        1 => Some(true),
        0 => Some(false),
        _ => None,
    }
}

/// True when the current process has JIT (`CS_DEBUGGED`) enabled on an iOS device (C-8.1.1).
/// Simulator and non-iOS hosts do not enforce device code-signing, so they return `true`.
pub fn process_has_jit() -> bool {
    #[cfg(all(target_os = "ios", not(target_abi = "sim")))]
    {
        const CS_OPS_STATUS: libc::c_uint = 0;
        const CS_DEBUGGED: u32 = 0x1000_0000;
        unsafe extern "C" {
            fn csops(
                pid: libc::pid_t,
                ops: libc::c_uint,
                useraddr: *mut libc::c_void,
                usersize: libc::size_t,
            ) -> libc::c_int;
        }
        let mut flags: u32 = 0;
        // SAFETY: `flags` is a valid 4-byte out buffer for `csops(CS_OPS_STATUS)`.
        let rc = unsafe {
            csops(
                libc::getpid(),
                CS_OPS_STATUS,
                (&mut flags as *mut u32).cast::<libc::c_void>(),
                std::mem::size_of::<u32>(),
            )
        };
        rc == 0 && (flags & CS_DEBUGGED) != 0
    }
    #[cfg(not(all(target_os = "ios", not(target_abi = "sim"))))]
    {
        true
    }
}

/// Pure check for C-8.1.1: a framework stamped `signature=adhoc-relaxed:jit` cannot be booted when JIT is not active.
pub fn jit_boot_refusal(requires_jit: bool, has_jit: bool) -> Option<&'static str> {
    if requires_jit && !has_jit {
        Some(
            "the framework was signed ad hoc under JIT (signature=adhoc-relaxed:jit) and JIT is not active in this process -- relaunch with JIT enabled (e.g. LiveContainer + JIT / StikDebug), or import your .p12 certificate in Settings > Certificate and sign it again",
        )
    } else {
        None
    }
}

/// The last boot was refused by sys::fwload (another build of the framework is loaded in this process) or because the host is spent ([`host_spent`]): only closing and reopening
/// the app lets it boot.
pub fn boot_refused_reload() -> bool {
    RELOAD_REFUSED.load(Ordering::SeqCst)
}

struct BootState {
    /// the host's entry point is running (on its own thread) and the chain's thread waits for it
    active: bool,
    /// what it returned, when it did
    returned: Option<c_int>,
    /// the player's quit started (the game asked to leave, then the host torn down, [`TORN_DOWN`]): a return that comes now does not end the wait, the teardown's end ([`Self::quit`]) does
    tearing: bool,
    /// the player's quit tore the host down: the wait ends without a return
    quit: bool,
}

/// How long the quit waits for a game that asked not to be ended at once (Horizon's own limit).
const EXIT_WAIT: std::time::Duration = std::time::Duration::from_secs(15);
/// The game left its exit request handling section after [`ask_game_to_leave`].
static EXIT_DONE: AtomicBool = AtomicBool::new(false);

/// Called by the engine on a guest thread: it takes no lock (the wait looks again every 100 ms should it miss this wake-up).
extern "C" fn exit_request_done() {
    EXIT_DONE.store(true, Ordering::SeqCst);
    BOOT_CV.notify_all();
}

/// Asks the game to leave, as Horizon does when the player closes it, and waits until it says it is done, its boot returns or `limit` passes: Kingdom Hearts II
/// Final Mix and The Wolf Among Us Remastered write their save only then. `request`: the host's `dm_oe_request_exit`, null for a host without it. False when
/// there is nothing to wait for: the game holds no exit lock.
///
/// # Safety
/// `request` must be null or the host's `int dm_oe_request_exit(void (*done)(void))`.
unsafe fn ask_game_to_leave(
    request: *mut c_void,
    limit: std::time::Duration,
    log: &dyn Log,
) -> bool {
    type RequestExit = unsafe extern "C" fn(extern "C" fn()) -> c_int;
    if request.is_null() {
        return false;
    }
    EXIT_DONE.store(false, Ordering::SeqCst);
    let t0 = std::time::Instant::now();
    // SAFETY: the caller's contract; `exit_request_done` lives as long as the process, a game that leaves after the limit still calls it.
    if unsafe { std::mem::transmute::<*mut c_void, RequestExit>(request)(exit_request_done) } == 0 {
        return false;
    }
    let mut st = BOOT_STATE.lock().unwrap_or_else(|e| e.into_inner());
    let end = loop {
        if EXIT_DONE.load(Ordering::SeqCst) {
            break "it is done with its save";
        }
        if st.returned.is_some() {
            break "it ended by itself";
        }
        let Some(left) = limit.checked_sub(t0.elapsed()).filter(|d| !d.is_zero()) else {
            break "[RED] it did not answer in time";
        };
        st = BOOT_CV
            .wait_timeout(st, left.min(std::time::Duration::from_millis(100)))
            .unwrap_or_else(|e| e.into_inner())
            .0;
    };
    drop(st);
    log.line(&format!(
        "[gameapp] quit: the game was asked to leave first (dm_oe_request_exit): {end}, {:.2} s",
        t0.elapsed().as_secs_f64()
    ));
    true
}

/// Sends out the saves the game committed (5 s at most; at once when there is nothing to send).
///
/// # Safety
/// `flush` must be null or the host's `int save_sync_flush(int timeout_ms)`.
unsafe fn flush_saves(flush: *mut c_void) {
    if !flush.is_null() {
        // SAFETY: the caller's contract.
        unsafe {
            std::mem::transmute::<*mut c_void, extern "C" fn(c_int) -> c_int>(flush)(5000);
        }
    }
}

/// Held by a quit from its first look at the game to its end, so that a second one (a double tap, « quit » then « close the app ») waits instead of cutting short the save the first one is
/// waiting for. True once the SIGTERM was sent: the process is ending. Taken before [`BOOT_STATE`].
static QUIT: Mutex<bool> = Mutex::new(false);

/// The game is running in a whole host: not returned, not being quit.
fn game_running() -> bool {
    let st = BOOT_STATE.lock().unwrap_or_else(|e| e.into_inner());
    st.active && !st.tearing && !st.quit && st.returned.is_none() && !host_torn_down()
}

/// How long the boot's wait keeps waiting for the player's quit to finish its teardown once the guest's entry point returned during it (the teardown itself takes a few seconds:
/// the GPU drained, the guest's threads ended). Past it the boot ends anyway, as a quit, rather than hang the chain's thread on a teardown that never ends.
const TEARDOWN_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

pub fn set_game_layer(layer: *mut c_void) {
    GAME_LAYER.store(layer, Ordering::SeqCst);
}

pub fn game_layer() -> *mut c_void {
    GAME_LAYER.load(Ordering::SeqCst)
}

/// Register the `hyper_fs_ops_t` table the host gets before the boot (it must live for the whole process: the C ABI's is a `static`).
pub fn set_fs_ops(ops: *const c_void) {
    FS_OPS.store(ops as *mut c_void, Ordering::SeqCst);
}

pub fn fs_ops() -> *const c_void {
    FS_OPS.load(Ordering::SeqCst)
}

/// `dm_romfs_set_fs_ops(ops)` on the loaded host, through `lookup` (`host_symbol` in the boot; a test passes its own). A host without the symbol (older than
/// engine-patches/0550) is logged and the boot goes on: a game whose RomFS.img is a DMSRC002 descriptor then meets the host's own refusal, not a crash here.
/// Returns whether the host took the table.
///
/// # Safety
/// `ops` must be either null or a valid pointer to a `'static` `hyper_fs_ops_t` table as expected by `dm_romfs_set_fs_ops`.
pub unsafe fn register_fs_ops(
    lookup: &dyn Fn(&str) -> *mut c_void,
    ops: *const c_void,
    log: &dyn Log,
) -> bool {
    let set = lookup("dm_romfs_set_fs_ops");
    if set.is_null() {
        log.line("[gameapp] DirectArchive: this host has no dm_romfs_set_fs_ops (a host-prebuilt.dylib older than engine-patches/0550): no fs seam registered; a game whose RomFS.img is a DMSRC002 descriptor will be refused by the host (ENOSYS), a full RomFS.img reads as before");
        return false;
    }
    if ops.is_null() {
        log.line("[gameapp] DirectArchive: no hyper_fs_ops_t table in this process (the library was not created through ibuilder_create): no fs seam registered");
        return false;
    }
    // SAFETY: the host's `int dm_romfs_set_fs_ops(const hyper_fs_ops_t *ops)`; `ops` is the C ABI crate's static table, alive for the whole process.
    let r = unsafe { std::mem::transmute::<*mut c_void, SetFsOps>(set)(ops) };
    if r == 0 {
        log.line(&format!("[gameapp] DirectArchive: fs seam {ops:p} registered with the host (dm_romfs_set_fs_ops): an NCA RomFS descriptor (DMSRC002) is read through the app"));
        true
    } else {
        log.line(&format!("[gameapp] DirectArchive: dm_romfs_set_fs_ops refused the table ({r}): a DMSRC002 descriptor will be refused by the host"));
        false
    }
}

/// Local multiplayer (`DM_NETWORK=lan`, the game sheet's `lan_play` row): the typed peer addresses, then the Wi-Fi discovery (Bonjour). The engine would start
/// the discovery on the game's first socket; here iOS asks for local network access before the game is running. Any other `DM_NETWORK`: nothing. A host without
/// the functions (before 0566) is logged and the game plays alone. Returns whether the discovery was started.
///
/// # Safety
/// `lookup` must return null or the host's `void (void)` function of that name.
pub unsafe fn start_lan_play(
    lookup: &dyn Fn(&str) -> *mut c_void,
    network: Option<&str>,
    log: &dyn Log,
) -> bool {
    if network != Some("lan") {
        return false;
    }
    let (peers, start) = (
        lookup("dm_lan_apply_saved_peers"),
        lookup("dm_lan_discovery_start"),
    );
    if start.is_null() {
        log.line("[gameapp] multijoueur local demandé (DM_NETWORK=lan) mais cet hôte n'a pas dm_lan_discovery_start (antérieur à engine-patches-next/0566) : pas de découverte des autres joueurs");
        return false;
    }
    // SAFETY: the host's `void dm_lan_apply_saved_peers(void)` and `void dm_lan_discovery_start(void)` (dm/host/dm_lan_peers.h).
    unsafe {
        if !peers.is_null() {
            std::mem::transmute::<*mut c_void, extern "C" fn()>(peers)();
        }
        std::mem::transmute::<*mut c_void, extern "C" fn()>(start)();
    }
    log.line("[gameapp] multijoueur local : découverte des joueurs sur le Wi-Fi lancée (DM_NETWORK=lan, Bonjour _http._tcp)");
    true
}

/// The host's dlopen handle (null before the framework is loaded).
pub fn host_handle() -> *mut c_void {
    HOST.load(Ordering::Acquire)
}

/// A game is running in this process: the host is loaded and is not spent (torn down by an in-process quit, or its boot over: [`host_spent`]). The handle alone stays set after the quit (dyld never unloads the
/// framework), so the shader preparation and the OTA engine store, which asked only for the handle, stayed « une partie est en cours » until the app was closed (2026-12-07).
pub fn game_in_process() -> bool {
    !host_handle().is_null() && !host_spent()
}

/// `dlsym` on the loaded host; null when the host is not loaded, lacks the symbol, or was torn down by an in-process quit (its code stays mapped, but its state is gone: the app's
/// timers and bridges that look a symbol up, `ibuilder_host_symbol`, must find nothing to call then).
pub fn host_symbol(name: &str) -> *mut c_void {
    if host_torn_down() {
        return std::ptr::null_mut();
    }
    raw_host_symbol(name)
}

/// `dlsym` on the loaded host whatever its state: for the in-process quit itself, which resolves what it calls before it marks the host torn down.
fn raw_host_symbol(name: &str) -> *mut c_void {
    let h = host_handle();
    let Ok(c) = CString::new(name) else {
        return std::ptr::null_mut();
    };
    if h.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: `h` is a live handle from dlopen (never closed); `c` is NUL-terminated.
    unsafe { libc::dlsym(h, c.as_ptr()) }
}

/// The host's callback for a shader its library lacks (`nvn_live_set(handler)`): `int handler(key, ctl, nctl, code, ncode, stage, cap)`. Returns -1 refused, 0
/// not yet (ask again), 1 translated by this ask, 2 by an earlier one; `stage` receives the stage name for 1 and 2. A host that has
/// [`crate::live::TEXT_STAGE`] in `stage` asks for the Metal text of a shader it has as a converted library that Metal refused. A panic is caught and
/// answered -1: it must not unwind into the C caller.
///
/// # Safety
/// `key` is NULL or NUL-terminated, `ctl` / `code` are NULL or valid for `nctl` / `ncode` bytes, `stage` is NULL or writable for `cap` bytes, all for the
/// duration of the call.
pub unsafe extern "C" fn live_handler(
    key: *const c_char,
    ctl: *const c_void,
    nctl: u32,
    code: *const c_void,
    ncode: u32,
    stage: *mut c_char,
    cap: c_int,
) -> c_int {
    // SAFETY: the contract above is this function's.
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        live_handler_unguarded(key, ctl, nctl, code, ncode, stage, cap)
    }));
    r.unwrap_or(-1)
}

/// `live_handler` without the `catch_unwind`: for a caller that has its own guard AND wants the panic's message
/// (the guarded form above swallows the panic and leaves no trace).
///
/// # Safety
/// As [`live_handler`].
pub unsafe fn live_handler_unguarded(
    key: *const c_char,
    ctl: *const c_void,
    nctl: u32,
    code: *const c_void,
    ncode: u32,
    stage: *mut c_char,
    cap: c_int,
) -> c_int {
    if key.is_null() {
        return -1;
    }
    let Some(q) = LIVE.lock().ok().and_then(|g| g.clone()) else {
        return -1;
    };
    // SAFETY: the host passes a NUL-terminated key and buffers of the stated lengths that stay valid for the call.
    let (key, ctl, code) = unsafe {
        (
            CStr::from_ptr(key).to_string_lossy().into_owned(),
            if ctl.is_null() {
                &[][..]
            } else {
                std::slice::from_raw_parts(ctl as *const u8, nctl as usize)
            },
            if code.is_null() {
                &[][..]
            } else {
                std::slice::from_raw_parts(code as *const u8, ncode as usize)
            },
        )
    };
    let want = crate::live::TEXT_STAGE.as_bytes();
    // SAFETY: `stage` can be read for `cap` bytes, and no more than that is.
    let text = !stage.is_null()
        && usize::try_from(cap).is_ok_and(|n| n > want.len())
        && unsafe { std::slice::from_raw_parts(stage as *const u8, want.len() + 1) }
            == [want, &[0]].concat();
    let (r, st) = if text {
        q.handler_text(&key, ctl, code)
    } else {
        q.handler(&key, ctl, code)
    };
    if r > 0
        && !stage.is_null()
        && cap > 0
        && let Some(st) = st
    {
        let b = st.as_bytes();
        let n = b.len().min(cap as usize - 1);
        // SAFETY: `stage` has room for `cap` bytes; n + the terminator fit.
        unsafe {
            std::ptr::copy_nonoverlapping(b.as_ptr(), stage as *mut u8, n);
            *stage.add(n) = 0;
        }
    }
    r
}

/// Install (or clear) the queue the host's `live_handler` talks to: the boot does it, and a test of the C entry point does.
pub fn set_live(q: Option<Arc<LiveQueue>>) {
    *LIVE.lock().unwrap() = q;
}

/// Update the running `LiveQueue`'s shader mode atomically without mutating the process environment (`setenv`).
/// `Some(0)` = off, `Some(1)` = skip, `Some(2)` = pause, `None` = follow `DM_LIVE_SHADERS` from env.
pub fn set_live_mode(mode: Option<u8>) {
    if let Ok(g) = LIVE.lock()
        && let Some(q) = g.as_ref()
    {
        q.set_mode_override(mode);
    }
}

/// `consume_boot_request`: reaching the time limit IS the designed end of a boot, and the player's Quit is another: the request is honoured, so it goes.
fn consume_boot_request(docs: &Path, chain_log: &dyn Log, why: &str) {
    if std::fs::remove_file(docs.join(crate::layout::BOOT_ONLY)).is_ok() {
        chain_log.line(&format!(
            "[gameapp] Documents/gameapp.boot-only consumed: {why}, the designed end"
        ));
    }
}

/// The stage a boot ends with when the player cancelled the launch before the engine was loaded: the game did not run (0) and nothing failed (3, 4).
pub const STAGE_CANCELLED: i32 = 5;

/// The player's Quit while the game was still starting (`ibuilder_request_stop(2)`), looked at around the dlopen: the last points where the launch can end with no engine to tear down.
/// The request is consumed (nothing is left to retry by itself). A pause is not one: it only keeps stage 3 from ending. Later the engine is loaded and Quit is [`quit_game_in_process`]'s.
fn launch_cancelled(docs: &Path, log: &dyn Log, at: &str) -> bool {
    if crate::stop::requested() != crate::stop::CANCEL {
        return false;
    }
    log.line(&format!("[gameapp] stage 5 boot CANCELLED {at}: the player left while the game was starting; no game ran and this process can still boot one"));
    consume_boot_request(docs, log, "the player cancelled the launch");
    true
}

/// The in-process quit (`ibuilder_quit_game_in_process`): the player leaves the game and stays in the app. The host's own teardown
/// (`dm_host_teardown_for_shell`: audio, graphics, the guest's threads and its address space, in that order) runs on THIS thread, then the boot's wait ends as
/// if the host had returned. Returns false, having done nothing, when there is no boot under way, when a quit is already done, or when the host has no
/// teardown: the caller then takes [`quit_game`]'s way. Call it off the main thread: it waits up to 20 s for a game that must write its save
/// ([`ask_game_to_leave`]), then for the GPU and for the guest's threads.
pub fn quit_game_in_process(docs: &Path, chain_log: &dyn Log) -> bool {
    let closing = QUIT.lock().unwrap_or_else(|e| e.into_inner());
    if *closing {
        chain_log.line("[gameapp] in-process quit: the app is already closing with the game");
        return false;
    }
    // What the quit calls is resolved first: once the host is marked torn down, `host_symbol` answers null.
    let teardown = raw_host_symbol("dm_host_teardown_for_shell");
    let request_exit = raw_host_symbol("dm_oe_request_exit");
    let save_flush = raw_host_symbol("save_sync_flush");
    let lan_stop = raw_host_symbol("dm_lan_discovery_stop");
    let web_close = raw_host_symbol("front_web_close");
    {
        // The check and the mark under one lock: a second Quit (a double tap, the gear menu and the alert) finds the host already torn down and does nothing.
        let mut st = BOOT_STATE.lock().unwrap_or_else(|e| e.into_inner());
        if !st.active || st.tearing || st.quit || st.returned.is_some() || host_torn_down() {
            chain_log.line("[gameapp] in-process quit: no game is running in this process, nothing to tear down");
            return false;
        }
        if teardown.is_null() {
            chain_log.line("[gameapp] in-process quit: this host has no dm_host_teardown_for_shell (an older host): the app closes instead");
            return false;
        }
        // the boot's wait now ends with the teardown (`quit` below), even if the guest's entry point returns meanwhile
        st.tearing = true;
    }
    // SAFETY: both are the loaded host's or null, and the host is whole until the teardown below.
    unsafe {
        if ask_game_to_leave(request_exit, EXIT_WAIT, chain_log) {
            flush_saves(save_flush); // the app sent the saves out before this quit: the one the game wrote since goes too
        }
    }
    TORN_DOWN.store(true, Ordering::SeqCst);
    chain_log.line("[gameapp] the player ended the game: tearing the host down in this process (dm_host_teardown_for_shell), the app stays open (the CAUSE of this end, not a crash)");
    consume_boot_request(docs, chain_log, "the player ended the game");
    // The live-shader queue: a guest thread waiting in `live_handler` for a translation is let go, and the host finds no queue to ask any more (the boot's own `live.stop()` comes only
    // after the boot's wait ends, after the teardown).
    if let Some(q) = LIVE.lock().ok().and_then(|mut g| g.take()) {
        q.stop();
    }
    // Local multiplayer's Bonjour browser and advertiser (lan_discovery.m): `dm_net_teardown` does not stop them, and they would keep the game's title on the network.
    if !lan_stop.is_null() {
        // SAFETY: the host's `void dm_lan_discovery_stop(void)` (exported, idempotent: it stops what is running and returns).
        unsafe { std::mem::transmute::<*mut c_void, extern "C" fn()>(lan_stop)() };
    }
    let t0 = std::time::Instant::now();
    // SAFETY: the host's `void dm_host_teardown_for_shell(void)`, called from a thread that is not a guest thread (the engine parks and ends the guest's own).
    unsafe { std::mem::transmute::<*mut c_void, extern "C" fn()>(teardown)() };
    // The game's web page (3D All-Stars' menu): its view and its 60 Hz timer are the app's process's, and the guest thread that would have closed it is gone. Not before: the page's end is an
    // answer the game would act on.
    if !web_close.is_null() {
        // SAFETY: the host's `void front_web_close(void)` (it closes what is open, on the main queue).
        unsafe { std::mem::transmute::<*mut c_void, extern "C" fn()>(web_close)() };
    }
    chain_log.line(&format!(
        "[gameapp] in-process quit: host torn down in {:.2} s (guest threads ended, GPU work drained, guest address space released)",
        t0.elapsed().as_secs_f64()
    ));
    // The game's DM_* go: a build or a shader preparation that runs next in this process would take the last game's (its shader map, its pipeline policy) as already set.
    let restored = crate::env::restore_boot_env();
    chain_log.line(&format!("[gameapp] in-process quit: {restored} environment variable(s) the boot set are back to what they were"));
    let mut st = BOOT_STATE.lock().unwrap_or_else(|e| e.into_inner());
    st.quit = true;
    BOOT_CV.notify_all();
    true
}

/// A game ran in this process and its host was torn down by an in-process quit: no boot is possible until the app is opened again.
pub fn host_torn_down() -> bool {
    TORN_DOWN.load(Ordering::SeqCst)
}

/// The host of this process is spent: torn down by an in-process quit, or its boot ended after the dlopen (the entry point returned, or was never called). No boot is possible
/// until the app is opened again, and no game is running.
pub fn host_spent() -> bool {
    host_torn_down() || ENDED.load(Ordering::SeqCst)
}

/// Marks `h` as the loaded host while `mtl_pso_prebuild_tool()` runs (`game_in_process()` becomes
/// true, keeping `ShaderPrep` out of the environment and Metal compiler).
pub(crate) fn begin_host_for_prebuild(h: *mut c_void) {
    HOST.store(h, Ordering::Release);
}

/// Marks the loaded host spent after `mtl_pso_prebuild_tool()` returns: `host_spent()` becomes
/// true (so the next Play prompts to close and reopen the app and subsequent builds skip prebuild),
/// `game_in_process()` becomes false, and every environment variable committed for the tool
/// (including `DM_PSO_MANIFEST`) is restored.
pub(crate) fn finish_host_after_prebuild(log: &dyn Log, why: &str) {
    host_spent_after_boot(log, why);
}

/// The loaded host's boot ended without the player's quit: its entry point returned, or the boot stopped after the dlopen. dyld keeps the image and the last
/// game's state, so the host is spent as after [`quit_game_in_process`]: no second boot in this process, `game_in_process()` false, the live-shader queue let
/// go, local multiplayer's discovery stopped (it would keep announcing the game) and the boot's DM_* put back. Nothing when the player's quit already did it.
fn host_spent_after_boot(log: &dyn Log, why: &str) {
    let lan_stop = raw_host_symbol("dm_lan_discovery_stop");
    let web_close = raw_host_symbol("front_web_close");
    if host_torn_down() || ENDED.swap(true, Ordering::SeqCst) {
        return; // the in-process quit tore it down and did the rest
    }
    if let Some(q) = LIVE.lock().ok().and_then(|mut g| g.take()) {
        q.stop();
    }
    if !lan_stop.is_null() {
        // SAFETY: the host's `void dm_lan_discovery_stop(void)` (exported, idempotent: it stops what is running and returns).
        unsafe { std::mem::transmute::<*mut c_void, extern "C" fn()>(lan_stop)() };
    }
    if !web_close.is_null() {
        // SAFETY: the host's `void front_web_close(void)`: a page the game left open goes, nothing when there is none.
        unsafe { std::mem::transmute::<*mut c_void, extern "C" fn()>(web_close)() };
    }
    let restored = crate::env::restore_boot_env();
    log.line(&format!("[gameapp] the host's boot is over in this process ({why}): the host is spent, another game needs the app closed and opened again; {restored} environment variable(s) the boot set are back to what they were"));
}

/// The guest arguments given to `dm_host_probe_boot`: none, so the host reads the game profile's `game_args` (see `boot_framework`).
const GUEST_ARGS_FROM_PROFILE: &str = "";

/// What the host's entry point is called with, on the boot's own thread.
struct ProbeCall {
    boot: ProbeBoot,
    patched: CString,
    modules: CString,
    profile: CString,
}

extern "C" fn probe_thread_main(arg: *mut c_void) -> *mut c_void {
    // SAFETY: `arg` is the `Box<ProbeCall>` `run_probe_boot` leaked for this thread, read once here. If the in-process quit ends this thread inside the host (`pthread_exit`), the box leaks.
    let call = unsafe { Box::from_raw(arg as *mut ProbeCall) };
    // SAFETY: the host's `int dm_host_probe_boot(const char *patched, const char *modules, const char *profile)`, with NUL-terminated strings owned by `call`. The guest runs on this thread.
    let r = unsafe {
        (call.boot)(
            call.patched.as_ptr(),
            call.modules.as_ptr(),
            call.profile.as_ptr(),
        )
    };
    let mut st = BOOT_STATE.lock().unwrap_or_else(|e| e.into_inner());
    st.returned = Some(r);
    BOOT_CV.notify_all();
    std::ptr::null_mut()
}

/// How the host's entry point ended: `Returned(r)`, or `Quit` (the player's in-process quit tore the host down and ended the guest's thread).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProbeEnd {
    Returned(c_int),
    Quit,
}

/// `dm_host_probe_boot` on a thread of its own (64 MB of stack, as the engine's own iOS shell), waited for here. That thread is the guest's main thread: the
/// in-process quit ends every guest thread with `pthread_exit`, which must not happen to the chain's. When the thread cannot be started, the entry point runs
/// on this one (and the in-process quit is not offered).
fn run_probe_boot(call: ProbeCall, log: &dyn Log) -> ProbeEnd {
    {
        let mut st = BOOT_STATE.lock().unwrap_or_else(|e| e.into_inner());
        *st = BootState {
            active: false,
            returned: None,
            tearing: false,
            quit: false,
        };
    }
    let boot = call.boot;
    let arg = Box::into_raw(Box::new(call)) as *mut c_void;
    // SAFETY: plain pthread calls on a local attribute object; `probe_thread_main` takes ownership of `arg` when the thread starts.
    let started = unsafe {
        let mut attr: libc::pthread_attr_t = std::mem::zeroed();
        libc::pthread_attr_init(&mut attr);
        libc::pthread_attr_setstacksize(&mut attr, 64 << 20);
        let mut th: libc::pthread_t = std::mem::zeroed();
        let rc = libc::pthread_create(&mut th, &attr, probe_thread_main, arg);
        libc::pthread_attr_destroy(&mut attr);
        if rc == 0 {
            libc::pthread_detach(th);
        }
        rc
    };
    if started != 0 {
        log.line(&format!("[gameapp] the boot thread could not be started (pthread_create {started}): the guest runs on this thread, and Quit closes the app"));
        // SAFETY: the thread did not start, so `arg` is still ours.
        let call = unsafe { Box::from_raw(arg as *mut ProbeCall) };
        // SAFETY: as in `probe_thread_main`.
        let r = unsafe {
            boot(
                call.patched.as_ptr(),
                call.modules.as_ptr(),
                call.profile.as_ptr(),
            )
        };
        return ProbeEnd::Returned(r);
    }
    let mut st = BOOT_STATE.lock().unwrap_or_else(|e| e.into_inner());
    st.active = st.returned.is_none();
    // When the guest's entry point returns while the player's quit tears the host down (`tearing`), the wait goes on until the teardown is over (`quit`): the caller would
    // otherwise run the boot's end (the mounts closed, the output restored, back to Swift) concurrently with `dm_host_teardown_for_shell` and `restore_boot_env`.
    let mut returned_in_teardown: Option<std::time::Instant> = None;
    let mut gave_up = false;
    while !st.quit && (st.returned.is_none() || st.tearing) {
        if st.returned.is_none() {
            st = BOOT_CV.wait(st).unwrap_or_else(|e| e.into_inner());
            continue;
        }
        let since = *returned_in_teardown.get_or_insert_with(std::time::Instant::now);
        let Some(left) = TEARDOWN_WAIT.checked_sub(since.elapsed()) else {
            gave_up = true;
            break;
        };
        st = BOOT_CV
            .wait_timeout(st, left)
            .unwrap_or_else(|e| e.into_inner())
            .0;
    }
    st.active = false;
    let end = match st.returned {
        Some(r) if !st.tearing => ProbeEnd::Returned(r),
        _ => ProbeEnd::Quit,
    };
    drop(st);
    if gave_up {
        log.line(&format!("[gameapp] the host's entry point returned during the player's quit and its teardown is still not over after {} s: the boot ends anyway", TEARDOWN_WAIT.as_secs()));
    }
    end
}

/// The player's own way out of a game: SIGTERM to self, which the host answers with its graceful exit, with a line of its own so the next launch can tell a
/// player who left from a process that died. As in [`quit_game_in_process`], a game that writes its save when asked to leave is asked first: call it off the
/// main thread, it may wait 20 s, or for the quit already under way.
pub fn quit_game(docs: &Path, chain_log: &dyn Log) {
    // SAFETY: `host_symbol` answers null (no host, or one torn down) or the loaded host's function of that name.
    unsafe {
        quit_game_with(&QUIT, &host_symbol, docs, chain_log, || {
            libc::kill(libc::getpid(), libc::SIGTERM);
        })
    }
}

/// [`quit_game`] with the host and the signal as parameters (a test has neither).
///
/// # Safety
/// `lookup` must answer null or the host's function of that name.
unsafe fn quit_game_with(
    quit: &Mutex<bool>,
    lookup: &dyn Fn(&str) -> *mut c_void,
    docs: &Path,
    log: &dyn Log,
    signal: impl FnOnce(),
) {
    let mut closing = quit.lock().unwrap_or_else(|e| e.into_inner());
    if *closing {
        log.line(
            "[gameapp] the app is already closing with the game: this second quit does nothing",
        );
        return;
    }
    log.line("[gameapp] the player ended the game: sending SIGTERM to self (the CAUSE of this exit, not a crash)");
    consume_boot_request(docs, log, "the player ended the game");
    // looked at once the quit before this one is over: a host it tore down has no function left, one whose boot returned has no game to ask
    // SAFETY: the caller's contract.
    unsafe {
        if game_running() {
            ask_game_to_leave(lookup("dm_oe_request_exit"), EXIT_WAIT, log);
        }
        flush_saves(lookup("save_sync_flush")); // always: nothing sent the saves out before this way of quitting
    }
    *closing = true;
    signal();
}

/// The boot's time limit. It belongs to ONE boot (`BOOT_GEN`): a boot that returned first is not followed, `seconds` later, by a SIGTERM into an app that has nothing left to end. It wakes every
/// second to look instead of sleeping the limit in one call.
fn arm_time_limit(
    seconds: i64,
    generation: i32,
    docs: std::path::PathBuf,
    chain_log: Arc<dyn Log>,
) {
    arm_time_limit_with(seconds, generation, docs, chain_log, |body| {
        std::thread::Builder::new()
            .name("boot-time-limit".into())
            .spawn(body)
            .map(|_| ())
    });
}

/// [`arm_time_limit`] with the thread start as a parameter (a test cannot make a real spawn fail). When the timer thread cannot be started the guest runs with NO time limit and the log says so
/// (it used to be a comment: "the caller's log is not reachable here"; the same family as the earlier review's unchecked `pthread_create`, review r2 N6).
fn arm_time_limit_with(
    seconds: i64,
    generation: i32,
    docs: std::path::PathBuf,
    chain_log: Arc<dyn Log>,
    spawn: impl FnOnce(Box<dyn FnOnce() + Send + 'static>) -> std::io::Result<()>,
) {
    if seconds <= 0 {
        return;
    }
    let log = chain_log.clone(); // the thread owns `chain_log`; a failed start still has to be able to say so
    let body: Box<dyn FnOnce() + Send + 'static> = Box::new(move || {
        for s in 1..=seconds {
            std::thread::sleep(std::time::Duration::from_secs(1));
            if BOOT_GEN.load(Ordering::SeqCst) != generation {
                chain_log.line(&format!("[gameapp] boot time limit of {seconds} s disarmed at {s} s: the boot returned first, no SIGTERM is sent"));
                return;
            }
        }
        chain_log.line(&format!("[gameapp] boot time limit {seconds} s reached: sending SIGTERM to self (the CAUSE of this exit, not a crash)"));
        consume_boot_request(&docs, &*chain_log, "the boot ran to its time limit");
        // SAFETY: signalling this process.
        unsafe {
            libc::kill(libc::getpid(), libc::SIGTERM);
        }
    });
    if let Err(e) = spawn(body) {
        log.line(&format!("[gameapp] boot time limit of {seconds} s NOT ARMED: the timer thread could not be started ({e}); the guest runs with no time limit"));
    }
}

/// `gameapp_as_reserve`: at the earliest point the app controls (a Mach-O initializer, before the managed runtime), decide whether this launch will boot and take the guest block now, later or
/// never. `docs` is `Documents`. Only on iOS unless `force`. Lines go to `Documents/gameapp.chain.log`, which the chain appends to later, so one file holds the whole launch.
pub fn early_init(docs: &Path, force: bool) {
    if !(force || cfg!(target_os = "ios")) {
        return;
    }
    LAUNCH_CEILING.store(sys::mem::available_bytes(), Ordering::SeqCst);
    let may_boot = docs.join(crate::layout::BOOT_ONLY).exists()
        || docs.join(crate::layout::FRAMEWORK_STAMP).exists();
    if !may_boot {
        return; // nothing to boot: leave the address space alone
    }
    let say = |s: &str| append_chain_log(docs, s);
    if let Some(c) = vm::census("at launch, before the .NET runtime") {
        say(&c);
    }
    let ceiling = sys::mem::available_bytes();
    EARLY_INIT_DECIDED.store(true, Ordering::SeqCst);
    match vm::reserve_decision(true, ceiling) {
        vm::ReserveWhen::SkippedHighCeiling => {
            say(&format!(
                "[gameapp] as-reserve: skipped -- this process may use {:.2} GB, so the engine keeps the guest pool in sparse files (measured at a 6132 MiB ceiling: nnMain) and a 5 GB block would only take the room the framework needs to dlopen",
                ceiling as f64 / 1_073_741_824.0
            ));
            if let Some(c) = vm::census("at launch, nothing reserved") {
                say(&c);
            }
        }
        vm::ReserveWhen::AfterDlopen => {
            RESERVE_LATER.store(true, Ordering::SeqCst);
            say(&format!(
                "[gameapp] as-reserve: deferred -- this process may use only {:.2} GB, so the 5 GB block is taken right AFTER the framework is dlopen'd: at launch first it left the 137 MB framework nowhere to land (vm_allocate(size=0x827CA000) failed with result=3, 1.50/1.00 GB holes)",
                ceiling as f64 / 1_073_741_824.0
            ));
        }
        vm::ReserveWhen::Never => {}
    }
}

/// [`crate::sys::imagegap::release_unused`] on the loaded framework.
fn release_image_gaps() -> u64 {
    let sym = host_symbol("dm_host_probe_boot");
    if sym.is_null() {
        return 0;
    }
    // SAFETY: an address inside the loaded framework; `info` is written by dladdr. The framework is linked at 0.
    unsafe {
        let mut info: libc::Dl_info = std::mem::zeroed();
        if libc::dladdr(sym, &mut info) == 0 {
            return 0;
        }
        crate::sys::imagegap::release_unused(info.dli_fbase)
    }
}

/// The engine host the next boot will use, as `Documents/engine/active` names it (`bundled` or a 64-hex sha256; anything else reads as `bundled`).
/// The slots, the history and the rollback are `hc-ota`'s (`hc_ota::host`); this file only needs the pointer and the marker.
fn active_host_id(docs: &Path) -> String {
    match std::fs::read_to_string(docs.join("engine").join("active")) {
        Ok(s) => {
            let s = s.trim();
            if s.len() == 64 && s.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f')) {
                s.to_string()
            } else {
                "bundled".to_string()
            }
        }
        Err(_) => "bundled".to_string(),
    }
}

/// What the next boot marker names instead of the active engine: `Some("previous")` when `boot_only` boots a framework with its own engine (`crate::previous_engine`), which is not the
/// active engine and must not be judged as it. `boot_only` sets it for each boot (None first).
static MARKER_HOST: Mutex<Option<&'static str>> = Mutex::new(None);

pub fn set_marker_host(host: Option<&'static str>) {
    *MARKER_HOST.lock().unwrap_or_else(|e| e.into_inner()) = host;
}

/// The marker's `host=`: the override when there is one, else the active engine.
fn marker_host(docs: &Path, over: Option<&'static str>) -> String {
    over.map_or_else(|| active_host_id(docs), str::to_string)
}

/// `Documents/engine/boot.marker`, written BEFORE the dlopen: which host this boot is about to run (`host=`), by which process (`pid=`). A game usually ends by
/// killing the process, so the NEXT launch reads this marker with `ibuilder_classify_previous_run_exit`'s verdict and confirms the host or counts a failed
/// start (`hc_ota::host::Store::reconcile`). Written aside and renamed.
pub fn host_marker_begin(docs: &Path) {
    let dir = docs.join("engine");
    let host = marker_host(docs, *MARKER_HOST.lock().unwrap_or_else(|e| e.into_inner()));
    let text = format!("host={host}\npid={}\n", std::process::id());
    let _ = hc_core::util::write_atomic(&dir.join("boot.marker"), text.as_bytes());
}

/// The boot did return (or could not start): `ended=` is the how (`returned`, `returned-error`, `dlopen-failed`, `no-entry-point`). Without this line the marker means "the process did
/// not come back".
pub fn host_marker_end(docs: &Path, how: &str) {
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .append(true)
        .open(docs.join("engine").join("boot.marker"))
    {
        let _ = writeln!(f, "ended={how}");
        let _ = f.sync_all();
    }
}

/// `as_say`: a line straight into `Documents/gameapp.chain.log` (append, one `open` per line: usable before anything is initialised).
pub fn append_chain_log(docs: &Path, line: &str) {
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(docs.join(crate::layout::CHAIN_LOG))
    {
        let _ = writeln!(f, "{line}");
    }
}

/// stage 5 by `dlopen`.
pub struct DlopenBoot {
    live: Arc<LiveQueue>,
}

impl DlopenBoot {
    pub fn new(live: Arc<LiveQueue>) -> DlopenBoot {
        DlopenBoot { live }
    }
}

type ProbeBoot = unsafe extern "C" fn(*const c_char, *const c_char, *const c_char) -> c_int;
type SetLayer = unsafe extern "C" fn(*mut c_void);
type SetFsOps = unsafe extern "C" fn(*const c_void) -> c_int;
type LiveHandler = unsafe extern "C" fn(
    *const c_char,
    *const c_void,
    u32,
    *const c_void,
    u32,
    *mut c_char,
    c_int,
) -> c_int;
type LiveSet = unsafe extern "C" fn(LiveHandler);
type LiveReady = unsafe extern "C" fn();

impl BootHost for DlopenBoot {
    fn boot(&self, req: &BootRequest<'_>, v: &View<'_>) -> BootResult {
        let generation = BOOT_GEN.fetch_add(1, Ordering::SeqCst) + 1; // this boot's number: its timer is armed for it alone
        arm_time_limit(
            req.seconds,
            generation,
            v.docs.root().to_path_buf(),
            v.chain_log.clone(),
        );
        let (stage, guest) = self.boot_framework(req, v);
        BOOT_GEN.fetch_add(1, Ordering::SeqCst); // the boot is over: its timer stands down
        BootResult { stage, guest }
    }
}

impl DlopenBoot {
    fn boot_framework(&self, req: &BootRequest<'_>, v: &View<'_>) -> (i32, i32) {
        let log: &dyn Log = &**v.chain_log;
        if host_spent() {
            // its writable data still holds the last game: a second boot in this process would start from that, not from a fresh host
            log.line("[gameapp] stage 5 boot REFUSED: a game already ran in this process and its host is spent (torn down by the player's quit, or its boot already ended) -- close the app and open it again to play");
            RELOAD_REFUSED.store(true, Ordering::SeqCst); // the app's « ferme puis rouvre » (`ibuilder_boot_refused_reload`)
            crate::env::restore_boot_env(); // this refused boot's own variables (`run_boot`) do not stay in the process either
            return (3, -1);
        }
        if redirect::redirect_guest_output(&v.docs.guest_log()) {
            log.line("[gameapp] the guest's fd 1/2 now go to Documents/gameapp.guest.log (not the console's)");
        } else {
            log.line("[gameapp] could not open Documents/gameapp.guest.log: the guest's output has nowhere to go");
        }
        // The host reads its runtime profile once, at its first `dm_profile()` call, from DM_PROFILE; without the variable it keeps the compiled generic
        // profile for good and the guest dies after nnosInitialize. Anything after the dlopen can make that call (`dm_front_set_layer`, the touch pad's
        // lookups), so the host's variables are set BEFORE the framework is loaded.
        for k in ["PROBE_MODE", "DM_PROFILE", "DM_ROMFS"] {
            crate::env::note_before_boot(k); // put back after an in-process quit (env::restore_boot_env)
        }
        sys::setenv("PROBE_MODE", "boot");
        sys::setenv("DM_PROFILE", &req.profile.to_string_lossy());
        if !req.romfs.is_empty() {
            sys::setenv("DM_ROMFS", req.romfs);
        }
        log.line(&format!(
            "[gameapp] stage 5 boot: dlopen {}",
            req.framework.display()
        ));
        if cfg!(target_os = "ios") {
            // the framework is one 137 MB image with vmaddr 0: if it does not fit, the error is `vm_allocate(size=0x827CA000) failed with result=3` and nothing says how much room was left
            if let Some(c) = vm::census("before the dlopen") {
                log.line(&c);
            }
        }
        let Ok(path) = CString::new(req.framework.as_os_str().as_encoded_bytes()) else {
            log.line("[gameapp] dlopen FAILED: the framework path has a NUL");
            crate::env::restore_boot_env(); // the host never ran: the boot's variables go
            redirect::restore_output();
            return (3, -1);
        };
        // dyld returns an image already loaded at this path whatever the file holds now (sys::fwload): the Oodle decoder of the shader extraction loaded the framework of the game it
        // built, and a game built since would boot that one's code.
        RELOAD_REFUSED.store(false, Ordering::SeqCst);
        let fw_id = fwload::identify(req.framework, None);
        if let Some(id) = &fw_id
            && let Err(e) = fwload::check(id)
        {
            log.line(&format!("[gameapp] stage 5 boot REFUSED: {e}"));
            RELOAD_REFUSED.store(true, Ordering::SeqCst);
            crate::env::restore_boot_env(); // the host never ran: the boot's variables go
            redirect::restore_output();
            return (3, -1);
        }
        let docs_root = v.docs.root().to_path_buf();
        if launch_cancelled(&docs_root, log, "before the dlopen") {
            crate::env::restore_boot_env(); // the host never ran: the boot's variables go
            redirect::restore_output();
            return (STAGE_CANCELLED, -1);
        }
        // The marker the next launch judges this boot by (engine host OTA): before anything of the host can run.
        host_marker_begin(&docs_root);
        log.line(&format!(
            "[gameapp] engine host: {} (Documents/engine/boot.marker written)",
            active_host_id(&docs_root)
        ));
        if fwload::loads_on_ios_26(req.framework) == Some(false) {
            log.line("[gameapp] this framework was assembled before the fix for iOS 26 (its __objc_imageinfo is out of the file's reach): under iOS 26 the next line may be a crash inside dyld -- re-assemble the game's engine, or rebuild and export it again");
        }
        let watch = crate::sys::signals::watch_this_thread(); // a fault in there says where, whoever owns the signal
        // SAFETY: dlopen of a NUL-terminated path.
        let h = unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        drop(watch);
        if h.is_null() {
            host_marker_end(&docs_root, "dlopen-failed");
            let raw = dlerror_text();
            log.line(&format!("[gameapp] dlopen detail: {raw}"));
            let has_cert = if crate::markers::stamp_is_export_only(&v.docs.framework_stamp())
                || crate::markers::stamp_requires_jit(&v.docs.framework_stamp())
            {
                Some(false)
            } else {
                has_signing_cert()
            };
            let reason = fwload::dlopen_failure_reason_with_cert(&raw, has_cert);
            log.line(&format!("[gameapp] dlopen FAILED: {reason}"));
            // The raw dlerror on fd 2 (the guest log until `restore_output`): `markers::note_boot_result` reads the refusal ("file system sandbox blocked mmap()") from THERE, as the
            // C shim's `logln` (chain log + stderr) put it there. The chain log alone never reached it (review r5 P1 follow-up: in the Rust build the load-blocked record was never written).
            redirect::write_fd2(&format!("[gameapp] dlopen FAILED: {raw}"));
            crate::env::restore_boot_env(); // the host never ran: the boot's variables go
            redirect::restore_output();
            return (3, -1);
        }
        log.line("[gameapp] dlopen OK");
        if let Some(id) = fw_id {
            fwload::record(id);
        }
        // The dlopen takes seconds. HOST is not set yet and nothing of the engine was called: the image stays mapped (as after the Oodle decoder's load) and a later boot finds it as new.
        if launch_cancelled(&docs_root, log, "right after the dlopen") {
            let _ = std::fs::remove_file(docs_root.join("engine").join("boot.marker")); // the engine host was not tried: nothing to judge at the next launch
            crate::env::restore_boot_env();
            redirect::restore_output();
            return (STAGE_CANCELLED, -1);
        }
        // An engine from before 0790 finds no shader at all in a library whose sources are compressed: said here, before any of it has run. Asked of the handle
        // itself, before HOST is set: a refused engine is no game in this process (`game_in_process`), which would keep the player from the built-in engine the
        // message offers.
        let lookup = |name: &str| {
            CString::new(name).map_or(std::ptr::null_mut(), |c| {
                // SAFETY: `h` is the live handle dlopen has just returned; `c` is a NUL-terminated string that outlives the call.
                unsafe { libc::dlsym(h, c.as_ptr()) }
            })
        };
        if lookup("dm_lib_pack_version").is_null()
            && std::env::var_os("DM_MSL_DIR")
                .is_some_and(|d| crate::shaderpack::library_is_packed(Path::new(&d)))
        {
            log.line(
                "[gameapp] stage 5 boot REFUSED: les shaders de ce jeu sont compressés et le moteur choisi, plus ancien, ne sait pas les lire : reconstruis le jeu (rien n'est retraduit), ou reviens au moteur intégré (Réglages)",
            );
            let _ = std::fs::remove_file(docs_root.join("engine").join("boot.marker")); // the engine host was not tried: nothing to judge at the next launch
            crate::env::restore_boot_env();
            redirect::restore_output();
            return (3, -1);
        }
        HOST.store(h, Ordering::Release); // the managed side may now ask it for the touch gamepad
        let mut do_reserve = RESERVE_LATER.swap(false, Ordering::SeqCst);
        if !do_reserve
            && cfg!(target_os = "ios")
            && !EARLY_INIT_DECIDED.swap(true, Ordering::SeqCst)
        {
            // The first boot right after a build made in this session: at launch there was nothing to boot, so early_init decided nothing. The decision is taken now, with the
            // ceiling measured at launch (now it would read lower: the build and the dlopen used memory).
            let at_launch = LAUNCH_CEILING.load(Ordering::SeqCst);
            let ceiling = if at_launch > 0 {
                at_launch
            } else {
                sys::mem::available_bytes()
            };
            do_reserve = matches!(
                vm::reserve_decision(true, ceiling),
                vm::ReserveWhen::AfterDlopen
            );
            log.line(&format!(
                "[gameapp] as-reserve: first boot after a build in this session, ceiling {:.2} GB at launch: {}",
                ceiling as f64 / 1_073_741_824.0,
                if do_reserve { "the block goes in after the dlopen" } else { "no block" }
            ));
        }
        if do_reserve {
            // the low-ceiling case: the block goes in now that the framework has landed; what it sets is put back after an in-process quit (env::restore_boot_env)
            for k in [
                "DM_AS_AT",
                "DM_ALIAS_SIZE",
                "DM_AS_SIZE",
                "DM_AS_FRONT",
                "DM_AS_HEAP_AT",
                "DM_AS_HOLES",
            ] {
                crate::env::note_before_boot(k);
            }
            let env = RealEnv;
            let docs = v.docs.root().to_path_buf();
            // From here on this process boots this program or none (host_spent): what the image holds for nothing goes back first, so that Metal finds it.
            let freed = release_image_gaps();
            if freed > 0 {
                log.line(&format!(
                    "[gameapp] the framework held {:.2} GB of addresses this game does not use (the space before its __DATA): given back",
                    freed as f64 / 1_073_741_824.0
                ));
            }
            let short = vm::reserve_for_guest(
                req.patched,
                req.profile,
                &env,
                !host_symbol("dm_as_holes_version").is_null(), // engine-patches-next/0740
                &|s| append_chain_log(&docs, s),
            );
            if BUILT_HERE.load(Ordering::SeqCst)
                && let Some(why) = short
            {
                log.line(&format!("[gameapp] stage 5 boot REFUSED: {why}, after the build made in this process -- close the app and open it again to play (a new process has the room)"));
                vm::release_block();
                RELOAD_REFUSED.store(true, Ordering::SeqCst); // the app's « ferme puis rouvre », and its relaunch marker
                let _ = std::fs::remove_file(docs_root.join("engine").join("boot.marker")); // the engine host was not tried: nothing to judge at the next launch
                host_spent_after_boot(
                    log,
                    "it did not start: too little address space after a build",
                );
                redirect::restore_output();
                return (3, -1);
            }
        }
        // The window. The engine presents into front_metal_layer(), which the host answers from what dm_front_set_layer was given; with none, the engine reads "no window" and draws nothing, which is
        // how a game that ran and played its audio was never seen (device, 2026-11-17).
        let set_layer = host_symbol("dm_front_set_layer");
        let layer = game_layer();
        if !set_layer.is_null() && !layer.is_null() {
            // SAFETY: the host's `void dm_front_set_layer(void *layer)`.
            unsafe { std::mem::transmute::<*mut c_void, SetLayer>(set_layer)(layer) };
            log.line(&format!("[gameapp] the game layer {layer:p} was handed to the host: the engine has a window and presents into it"));
        } else {
            log.line(&format!(
                "[gameapp] no game layer handed to the host ({}): the guest runs with no window and nothing is drawn",
                if set_layer.is_null() { "this host has no dm_front_set_layer: an older host-prebuilt.dylib" } else { "the app created none" }
            ));
        }
        // DirectArchive for .nsp/.xci (engine-patches/0550): the app's file-system seam, before anything can open the game's RomFS image.
        // SAFETY: `fs_ops()` returns either null or the FFI crate's static `hyper_fs_ops_t` table.
        unsafe { register_fs_ops(&host_symbol, fs_ops(), log) };
        // Local multiplayer: the Wi-Fi discovery before the guest starts.
        // SAFETY: `host_symbol` returns null or the loaded host's function of that name.
        unsafe {
            start_lan_play(
                &host_symbol,
                std::env::var("DM_NETWORK").ok().as_deref(),
                log,
            )
        };
        // Shaders the game's library lacks, translated while it runs (paches/0008). A host without it draws without them, as before.
        let live_set = host_symbol("nvn_live_set");
        let live_ready = host_symbol("nvn_live_ready");
        set_live(Some(self.live.clone()));
        if !live_ready.is_null() {
            // SAFETY: the host's `void nvn_live_ready(void)`.
            let ready: LiveReady =
                unsafe { std::mem::transmute::<*mut c_void, LiveReady>(live_ready) };
            self.live.set_ready(Arc::new(move || unsafe { ready() }));
        }
        if !live_set.is_null()
            && !live_ready.is_null()
            && std::env::var_os("GAMEAPP_LIVE_THREAD").is_some()
        {
            // SAFETY: the host's `void nvn_live_set(handler)`; `live_handler` has the C signature it expects and lives for the whole process.
            unsafe { std::mem::transmute::<*mut c_void, LiveSet>(live_set)(live_handler) };
            log.line(&format!("[gameapp] shaders missing from the library: translated while the game runs (DM_LIVE_SHADERS={})", std::env::var("DM_LIVE_SHADERS").unwrap_or_else(|_| "pause".into())));
        } else {
            log.line(&format!(
                "[gameapp] shaders missing from the library are drawn without ({})",
                if live_set.is_null() {
                    "this host has no nvn_live_set: built without paches/0008"
                } else {
                    "the chain started no live translation thread"
                }
            ));
        }
        let boot = host_symbol("dm_host_probe_boot");
        if boot.is_null() {
            host_marker_end(&docs_root, "no-entry-point");
            log.line(&format!(
                "[gameapp] dlsym dm_host_probe_boot FAILED: {}",
                dlerror_text()
            ));
            host_spent_after_boot(log, "its entry point was not found");
            redirect::restore_output();
            return (4, -1);
        }
        log.line(&format!(
            "[gameapp] dm_host_probe_boot(patched=\"{}\", modules=\"{}\", profile=\"{}\")",
            req.patched.display(),
            req.modules,
            req.profile.display()
        ));
        // The entry's third argument is the guest's command line, not the profile: `dm_host_probe_boot` puts it after "--", and a "--" on the host's command line
        // replaces the profile's `game_args` (dm/host/main.c). The profile already reaches the host through DM_PROFILE (set above), so the argument stays empty and the
        // host takes the game's arguments from the profile (Horizon Chase 2's -SwitchVirtualAddressSpaceSize=3584: without it only 2 of its 5 NROs fit and it crashed).
        let (Ok(p), Ok(m), Ok(pr)) = (
            CString::new(req.patched.as_os_str().as_encoded_bytes()),
            CString::new(req.modules),
            CString::new(GUEST_ARGS_FROM_PROFILE),
        ) else {
            log.line("[gameapp] dm_host_probe_boot: an argument has a NUL");
            host_spent_after_boot(
                log,
                "its entry point could not be given the boot's arguments",
            );
            redirect::restore_output();
            return (4, -1);
        };
        // SAFETY: `boot` is the host's `int dm_host_probe_boot(const char *patched, const char *modules, const char *profile)`.
        let boot = unsafe { std::mem::transmute::<*mut c_void, ProbeBoot>(boot) };
        let end = run_probe_boot(
            ProbeCall {
                boot,
                patched: p,
                modules: m,
                profile: pr,
            },
            log,
        );
        host_marker_end(&docs_root, marker_end(end));
        let r = match end {
            ProbeEnd::Returned(r) => {
                log.line(&format!("[gameapp] dm_host_probe_boot returned {r}"));
                host_spent_after_boot(log, "its entry point returned");
                r
            }
            ProbeEnd::Quit => {
                log.line("[gameapp] the player quit the game: the host was torn down in this process and the boot ends here, back to the app");
                0
            }
        };
        redirect::restore_output();
        (0, r)
    }
}

/// The marker's `ended=` for a boot whose entry point came back: `returned` when the guest returned 0 or the player quit, `returned-error` when the entry point returned an error.
/// The next launch confirms a pending OTA host on `returned` only (`hc_ota::host::Store::reconcile`): an error return confirmed it as a clean end.
fn marker_end(end: ProbeEnd) -> &'static str {
    match end {
        ProbeEnd::Returned(0) | ProbeEnd::Quit => "returned",
        ProbeEnd::Returned(_) => "returned-error",
    }
}

fn dlerror_text() -> String {
    // SAFETY: dlerror returns NULL or a NUL-terminated string valid until the next dl* call on this thread.
    unsafe {
        let e = libc::dlerror();
        if e.is_null() {
            "(no message)".to_string()
        } else {
            CStr::from_ptr(e).to_string_lossy().into_owned()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::log::MemLog;

    /// A non-empty third argument makes `dm_host_probe_boot` add "--" and the host then ignores the profile's `game_args` (Horizon Chase 2 crashed for it).
    #[test]
    fn the_host_gets_no_guest_arguments_so_the_profile_game_args_apply() {
        assert!(GUEST_ARGS_FROM_PROFILE.is_empty());
        let src = include_str!("boot.rs");
        assert!(
            !src.contains(&["CString::new(req.profile", ".as_os_str()"].concat()),
            "the profile path must not be the guest's command line"
        );
    }

    /// The boot's wait is one per process: the tests that use it take turns.
    static PROBE_TESTS: Mutex<()> = Mutex::new(());
    static RELEASE: AtomicBool = AtomicBool::new(false);
    static SEEN_THREAD: AtomicBool = AtomicBool::new(false);

    unsafe extern "C" fn probe_returns_7(
        _: *const c_char,
        m: *const c_char,
        _: *const c_char,
    ) -> c_int {
        // SAFETY: the test passes NUL-terminated strings.
        let m = unsafe { CStr::from_ptr(m) }.to_string_lossy().into_owned();
        assert_eq!(m, "main sdk");
        SEEN_THREAD.store(std::thread::current().name().is_none(), Ordering::SeqCst); // a pthread of its own, not the test's named thread
        7
    }

    unsafe extern "C" fn probe_blocks(
        _: *const c_char,
        _: *const c_char,
        _: *const c_char,
    ) -> c_int {
        while !RELEASE.load(Ordering::SeqCst) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        1
    }

    fn call(boot: ProbeBoot) -> ProbeCall {
        ProbeCall {
            boot,
            patched: CString::new("/flat").unwrap(),
            modules: CString::new("main sdk").unwrap(),
            profile: CString::new("/profile.tsv").unwrap(),
        }
    }

    #[test]
    fn the_host_entry_point_runs_on_its_own_thread_and_its_return_comes_back() {
        let _g = PROBE_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let log = MemLog::new();
        assert_eq!(
            run_probe_boot(call(probe_returns_7), &*log),
            ProbeEnd::Returned(7)
        );
        assert!(
            SEEN_THREAD.load(Ordering::SeqCst),
            "dm_host_probe_boot ran on the caller's thread"
        );
        assert!(!BOOT_STATE.lock().unwrap().active, "the wait is over");
    }

    #[test]
    fn an_in_process_quit_ends_the_wait_without_a_return_and_needs_a_boot_under_way() {
        let _g = PROBE_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let log = MemLog::new();
        // no boot under way: nothing to tear down, the caller closes the app as before
        assert!(!quit_game_in_process(Path::new("/nonexistent"), &*log));
        assert!(log.text().contains("no game is running"), "{}", log.text());
        RELEASE.store(false, Ordering::SeqCst);
        let waiter = std::thread::spawn(|| run_probe_boot(call(probe_blocks), &*MemLog::new()));
        // what quit_game_in_process does once the host is torn down (the teardown itself needs a loaded host)
        loop {
            let mut st = BOOT_STATE.lock().unwrap();
            if st.active {
                st.quit = true;
                BOOT_CV.notify_all();
                break;
            }
            drop(st);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert_eq!(waiter.join().unwrap(), ProbeEnd::Quit);
        RELEASE.store(true, Ordering::SeqCst); // the stand-in guest thread ends (the real one is ended by the engine's teardown)
        // and writes its return before the next test's boot resets the state
        while BOOT_STATE.lock().unwrap().returned.is_none() {
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    static ASKED: AtomicI32 = AtomicI32::new(0);
    unsafe extern "C" fn no_exit_lock(_: extern "C" fn()) -> c_int {
        ASKED.fetch_add(1, Ordering::SeqCst);
        0
    }
    unsafe extern "C" fn leaves_soon(done: extern "C" fn()) -> c_int {
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(30));
            done();
        });
        1
    }
    unsafe extern "C" fn leaves_at_once(done: extern "C" fn()) -> c_int {
        done(); // a guest thread that leaves the section before the host's function returns
        1
    }
    unsafe extern "C" fn never_leaves(_: extern "C" fn()) -> c_int {
        1
    }

    /// C2-C-2.1: a game that writes its save when it is asked to leave is waited for, and only that one.
    #[test]
    fn a_game_that_saves_on_exit_is_asked_and_waited_for() {
        use std::time::{Duration, Instant};
        let _g = PROBE_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        BOOT_STATE.lock().unwrap().returned = None;
        let ask = |f: *mut c_void, limit: Duration| {
            let (log, t0) = (MemLog::new(), Instant::now());
            // SAFETY: null, or one of the stand-ins above, of `dm_oe_request_exit`'s type.
            let waited = unsafe { ask_game_to_leave(f, limit, &*log) };
            (waited, log.text(), t0.elapsed())
        };
        let long = Duration::from_secs(60);
        // a host without the function, a game that holds no exit lock: on at once, with nothing to say
        assert!(!ask(std::ptr::null_mut(), long).0);
        let (waited, text, _) = ask(no_exit_lock as *mut c_void, long);
        assert!(!waited && text.is_empty() && ASKED.load(Ordering::SeqCst) == 1);
        for f in [leaves_soon as *mut c_void, leaves_at_once as *mut c_void] {
            let (waited, text, took) = ask(f, long);
            assert!(waited && text.contains("done with its save"), "{text}");
            assert!(took < Duration::from_secs(30), "{took:?}");
        }
        let (waited, text, _) = ask(never_leaves as *mut c_void, Duration::from_millis(150));
        assert!(waited && text.contains("did not answer in time"), "{text}");
        // its boot returned instead (the game ended itself on the request)
        BOOT_STATE.lock().unwrap().returned = Some(0);
        let (waited, text, _) = ask(never_leaves as *mut c_void, long);
        assert!(waited && text.contains("ended by itself"), "{text}");
        BOOT_STATE.lock().unwrap().returned = None;
    }

    static QUIT_CALLS: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
    unsafe extern "C" fn asked_then_leaves(done: extern "C" fn()) -> c_int {
        QUIT_CALLS.lock().unwrap().push("ask");
        // SAFETY: as the engine calls it.
        unsafe { leaves_soon(done) }
    }
    extern "C" fn fake_flush(ms: c_int) -> c_int {
        assert_eq!(ms, 5000);
        std::thread::sleep(std::time::Duration::from_millis(30));
        QUIT_CALLS.lock().unwrap().push("flush");
        1
    }

    /// Two quits at once: the second one reset the first one's wait, skipped the save's sending and signalled in the middle of it.
    #[test]
    fn one_quit_at_a_time_and_the_saves_always_go() {
        let _g = PROBE_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let host = |n: &str| match n {
            "dm_oe_request_exit" => asked_then_leaves as *mut c_void,
            "save_sync_flush" => fake_flush as *mut c_void,
            _ => panic!("{n}"),
        };
        let state = |active: bool, tearing: bool, returned: Option<c_int>| {
            *BOOT_STATE.lock().unwrap() = BootState {
                active,
                returned,
                tearing,
                quit: false,
            };
        };
        let quit = |once: &Mutex<bool>| {
            // SAFETY: `host` answers stand-ins of the host functions' types.
            unsafe {
                quit_game_with(
                    once,
                    &host,
                    Path::new("/nonexistent"),
                    &*MemLog::new(),
                    || QUIT_CALLS.lock().unwrap().push("signal"),
                )
            }
        };
        let calls = || std::mem::take(&mut *QUIT_CALLS.lock().unwrap());
        state(true, false, None);
        let once = Mutex::new(false);
        std::thread::scope(|s| {
            for _ in 0..3 {
                s.spawn(|| quit(&once));
            }
        });
        assert_eq!(calls(), ["ask", "flush", "signal"]);
        // a game that ended by itself, or one the in-app quit is on, is not asked; its saves still go
        for (active, tearing, returned) in [(false, false, Some(0)), (true, true, None)] {
            state(active, tearing, returned);
            quit(&Mutex::new(false));
            assert_eq!(calls(), ["flush", "signal"]);
        }
        // the in-app quit does nothing to a process that is ending
        state(true, false, None);
        *QUIT.lock().unwrap() = true;
        let log = MemLog::new();
        assert!(!quit_game_in_process(Path::new("/nonexistent"), &*log));
        assert!(log.text().contains("already closing"), "{}", log.text());
        *QUIT.lock().unwrap() = false;
        state(false, false, None);
    }

    #[test]
    fn a_return_during_the_quit_s_teardown_waits_for_the_teardown_to_end() {
        let _g = PROBE_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        RELEASE.store(false, Ordering::SeqCst);
        let waiter = std::thread::spawn(|| run_probe_boot(call(probe_blocks), &*MemLog::new()));
        // what quit_game_in_process does under the lock when it marks the host torn down (the teardown itself needs a loaded host)
        loop {
            let mut st = BOOT_STATE.lock().unwrap();
            if st.active {
                st.tearing = true;
                break;
            }
            drop(st);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        // the guest's entry point returns while the teardown runs
        RELEASE.store(true, Ordering::SeqCst);
        while BOOT_STATE.lock().unwrap().returned.is_none() {
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(
            !waiter.is_finished(),
            "the boot ended while the player's quit was still tearing the host down"
        );
        // the teardown is over
        {
            let mut st = BOOT_STATE.lock().unwrap();
            st.quit = true;
            BOOT_CV.notify_all();
        }
        assert_eq!(waiter.join().unwrap(), ProbeEnd::Quit);
        assert!(!BOOT_STATE.lock().unwrap().active, "the wait is over");
    }

    static SEEN: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
    unsafe extern "C" fn fake_set_fs_ops(ops: *const c_void) -> c_int {
        SEEN.store(ops as *mut c_void, Ordering::SeqCst);
        0
    }

    #[test]
    fn the_fs_seam_is_handed_to_a_host_that_has_the_symbol_and_skipped_otherwise() {
        let table = 0x1234usize as *const c_void;
        let log = MemLog::new();
        let none = |_: &str| std::ptr::null_mut();
        // SAFETY: `none` returns null so `table` is never dereferenced by `fake_set_fs_ops`, and `fake_set_fs_ops` only records the pointer address.
        unsafe {
            assert!(!register_fs_ops(&none, table, &*log));
            assert!(
                log.text().contains("no dm_romfs_set_fs_ops") && log.text().contains("ENOSYS"),
                "{}",
                log.text()
            );
            let log = MemLog::new();
            let host = |n: &str| {
                assert_eq!(n, "dm_romfs_set_fs_ops");
                fake_set_fs_ops as *mut c_void
            };
            assert!(register_fs_ops(&host, table, &*log));
            assert_eq!(SEEN.load(Ordering::SeqCst) as usize, 0x1234);
            assert!(
                log.text().contains("registered with the host"),
                "{}",
                log.text()
            );
            let log = MemLog::new();
            assert!(!register_fs_ops(&host, std::ptr::null(), &*log));
            assert!(
                log.text().contains("no hyper_fs_ops_t table"),
                "{}",
                log.text()
            );
        }
    }

    static LAN_CALLS: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
    extern "C" fn fake_peers() {
        LAN_CALLS.lock().unwrap().push("peers");
    }
    extern "C" fn fake_start() {
        LAN_CALLS.lock().unwrap().push("start");
    }

    #[test]
    fn lan_play_starts_the_discovery_only_for_lan_and_only_on_a_host_that_has_it() {
        let host = |n: &str| match n {
            "dm_lan_apply_saved_peers" => fake_peers as *mut c_void,
            "dm_lan_discovery_start" => fake_start as *mut c_void,
            _ => std::ptr::null_mut(),
        };
        let none = |_: &str| std::ptr::null_mut();
        // SAFETY: the lookups return null or `extern "C" fn()` stand-ins.
        unsafe {
            for net in [None, Some("off"), Some("online"), Some("LAN"), Some("")] {
                let log = MemLog::new();
                assert!(!start_lan_play(&host, net, &*log), "{net:?}");
                assert!(log.text().is_empty(), "{net:?}: {}", log.text());
            }
            assert!(LAN_CALLS.lock().unwrap().is_empty());
            let log = MemLog::new();
            assert!(!start_lan_play(&none, Some("lan"), &*log));
            assert!(log.text().contains("0566"), "{}", log.text());
            assert!(LAN_CALLS.lock().unwrap().is_empty());
            let log = MemLog::new();
            assert!(start_lan_play(&host, Some("lan"), &*log));
            // the typed peers first, as the engine's front end does
            assert_eq!(*LAN_CALLS.lock().unwrap(), vec!["peers", "start"]);
            assert!(log.text().contains("découverte"), "{}", log.text());
        }
    }

    #[test]
    fn the_boot_marker_names_the_active_host_and_ends_only_when_the_boot_returns() {
        let d = std::env::temp_dir().join(format!("boot-marker-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        // no pointer: the bundled host
        host_marker_begin(&d);
        let m = std::fs::read_to_string(d.join("engine/boot.marker")).unwrap();
        assert!(m.starts_with("host=bundled\npid="), "{m}");
        assert!(
            !m.contains("ended="),
            "a marker with no end means the process did not come back"
        );
        // a pointer to an OTA host (64 hex), and a pointer that is not one
        let sha = "ab".repeat(32);
        std::fs::write(d.join("engine/active"), format!("{sha}\n")).unwrap();
        host_marker_begin(&d);
        host_marker_end(&d, "returned");
        let m = std::fs::read_to_string(d.join("engine/boot.marker")).unwrap();
        assert!(
            m.starts_with(&format!("host={sha}\n")) && m.trim_end().ends_with("ended=returned"),
            "{m}"
        );
        // a framework booted with its own engine: the marker names it, not the active OTA engine
        assert_eq!(
            marker_host(&d, Some(crate::previous_engine::PREVIOUS_ENGINE_MARKER)),
            "previous"
        );
        assert_eq!(marker_host(&d, None), sha);
        std::fs::write(d.join("engine/active"), "../../etc/passwd\n").unwrap();
        // A blocking directory at the legacy fixed temp name `.boot.marker.tmp` must not prevent host_marker_begin from writing atomically.
        std::fs::create_dir_all(d.join("engine/.boot.marker.tmp")).unwrap();
        host_marker_begin(&d);
        assert!(
            std::fs::read_to_string(d.join("engine/boot.marker"))
                .unwrap()
                .starts_with("host=bundled\n")
        );
        assert!(hc_core::util::stray_temps(&d.join("engine"), "boot.marker").is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_boot_whose_entry_point_returned_an_error_does_not_end_the_marker_as_a_clean_return() {
        assert_eq!(marker_end(ProbeEnd::Returned(0)), "returned");
        assert_eq!(marker_end(ProbeEnd::Quit), "returned");
        assert_eq!(marker_end(ProbeEnd::Returned(7)), "returned-error");
        assert_eq!(marker_end(ProbeEnd::Returned(-1)), "returned-error");
    }

    #[test]
    fn a_time_limit_whose_thread_cannot_start_says_so() {
        let log = MemLog::new();
        arm_time_limit_with(45, 7, std::env::temp_dir(), log.clone(), |_body| {
            Err(std::io::Error::other("no threads left"))
        });
        let text = log.text();
        assert!(
            text.contains("boot time limit of 45 s NOT ARMED")
                && text.contains("no threads left")
                && text.contains("no time limit"),
            "{text}"
        );
    }

    #[test]
    fn a_time_limit_that_starts_says_nothing_and_none_is_armed_for_zero_seconds() {
        let log = MemLog::new();
        let started = std::cell::Cell::new(false);
        arm_time_limit_with(0, 1, std::env::temp_dir(), log.clone(), |_body| {
            started.set(true);
            Ok(())
        });
        assert!(
            !started.get() && log.lines().is_empty(),
            "no limit asked for: no thread"
        );
        arm_time_limit_with(30, 1, std::env::temp_dir(), log.clone(), |_body| {
            started.set(true);
            Ok(()) // the body is dropped, not run: nothing is signalled
        });
        assert!(started.get() && log.lines().is_empty(), "{:?}", log.lines());
    }

    #[test]
    fn has_signing_cert_round_trips_and_drives_dlopen_reason() {
        let _guard = SIGNING_CERT_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let prev = has_signing_cert();
        set_has_signing_cert(Some(false));
        assert_eq!(has_signing_cert(), Some(false));
        let no_cert =
            fwload::dlopen_failure_reason_with_cert("code signature invalid", has_signing_cert());
        assert!(no_cert.contains("no signing certificate (.p12) is imported"));
        assert!(no_cert.contains("relaunch with JIT enabled"));

        set_has_signing_cert(Some(true));
        assert_eq!(has_signing_cert(), Some(true));
        let wrong_cert =
            fwload::dlopen_failure_reason_with_cert("code signature invalid", has_signing_cert());
        assert!(wrong_cert.contains("does not match the one this app was installed with"));
        assert!(!wrong_cert.contains("no signing certificate"));

        set_has_signing_cert(None);
        assert_eq!(has_signing_cert(), None);
        set_has_signing_cert(prev);
    }
}
