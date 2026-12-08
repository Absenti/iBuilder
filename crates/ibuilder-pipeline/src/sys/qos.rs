//! Quality of service of the BUILD's worker threads.
//!
//! The chain runs in the app's process: the stages' rayon pools and scoped threads compete with the UI thread for the same cores. On Apple targets a build worker therefore
//! lowers its own QoS to `QOS_CLASS_UTILITY` at thread start, so the scheduler keeps the main thread's priority. This changes timing only, never a result.
//!
//! Only build workers call [`lower_worker_qos`], and only on their own thread (`pthread_set_qos_class_self_np`): the thread that calls `ibuilder_run_chain` and every thread
//! of the boot path (stage 5, the game's own threads) are never touched, so the game does not inherit a lowered class. `DM_BUILD_QOS=off` in the process environment turns it off.
//!
//! **Build mode** (the build screen's "Mode": Cool / Fast; `fast_build` in the app settings, default off = Cool). Fast leaves the workers at the class of the thread that runs the chain, as
//! before this module existed: the build runs on the performance cores again, faster and hotter, and the UI may lag. The FFI sets the mode from the setting at each run
//! ([`set_fast_build`], [`record_caller_class`]) and again when the player changes it during a build. A worker that started under one mode moves to the other at its next [`follow`]: the app's
//! translator and SPIRV-Cross callbacks call it before every call, so the shader translation (most of a build) follows within a shader; the other stages' workers keep the mode they
//! started with until the next build. [`follow`] never touches a thread that did not start as a build worker (the boot path, the game's threads, a live translation).

use std::cell::Cell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};

const QOS_CLASS_BACKGROUND: u32 = 0x09;
const QOS_CLASS_UTILITY: u32 = 0x11;
const QOS_CLASS_DEFAULT: u32 = 0x15;
const QOS_CLASS_USER_INITIATED: u32 = 0x19;

static FAST_BUILD: AtomicBool = AtomicBool::new(false);
static GENTLE_BUILD: AtomicBool = AtomicBool::new(false);
static THERMAL_STATE: AtomicU8 = AtomicU8::new(0);
/// the class a Fast worker gets when it moves from Cool (at least `QOS_CLASS_USER_INITIATED` so P-cores are used)
static FAST_CLASS: AtomicU32 = AtomicU32::new(QOS_CLASS_USER_INITIATED);

thread_local! {
    /// 0: not a build worker (never touched by `follow`), 1: a worker at utility/adaptive (Cool), 2: a worker at the fast class, 3: background (Gentle)
    static APPLIED: Cell<u8> = const { Cell::new(0) };
    static APPLIED_COOL_QOS: Cell<u32> = const { Cell::new(0) };
}

/// Updates the cached device thermal state (`0`=Nominal, `1`=Fair, `2`=Serious, `3`=Critical) for adaptive Cool QoS.
pub fn set_thermal_state(state: u8) {
    THERMAL_STATE.store(state.min(3), Ordering::Relaxed);
}

/// Number of physical performance cores (`hw.perflevel0.physicalcpu`) on Apple Silicon, falling back to `available_parallelism`.
pub fn perf_core_count() -> usize {
    static COUNT: OnceLock<usize> = OnceLock::new();
    *COUNT.get_or_init(|| {
        #[cfg(target_vendor = "apple")]
        {
            unsafe extern "C" {
                fn sysctlbyname(
                    name: *const std::ffi::c_char,
                    oldp: *mut std::ffi::c_void,
                    oldlenp: *mut usize,
                    newp: *const std::ffi::c_void,
                    newlen: usize,
                ) -> i32;
            }
            let mut val: u32 = 0;
            let mut len = std::mem::size_of::<u32>();
            let name = c"hw.perflevel0.physicalcpu";
            // SAFETY: stack buffer `val` and `len` are valid for `sysctlbyname`.
            let rc = unsafe {
                sysctlbyname(
                    name.as_ptr(),
                    (&mut val as *mut u32).cast(),
                    &mut len,
                    std::ptr::null(),
                    0,
                )
            };
            if rc == 0 && val > 0 {
                return val as usize;
            }
        }
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
    })
}

fn cool_qos_class() -> u32 {
    if cfg!(target_os = "macos") {
        QOS_CLASS_USER_INITIATED
    } else if THERMAL_STATE.load(Ordering::Relaxed) == 0 {
        QOS_CLASS_USER_INITIATED
    } else {
        QOS_CLASS_UTILITY
    }
}

/// The build mode for the workers: Fast (`true`) or Cool. Process-wide, from any thread; running workers follow it at their next [`follow`].
pub fn set_fast_build(on: bool) {
    FAST_BUILD.store(on, Ordering::Relaxed);
}

/// `true` while the build mode is Fast.
pub fn fast_build() -> bool {
    FAST_BUILD.load(Ordering::Relaxed)
}

/// Gentle background build mode: workers run at `QOS_CLASS_BACKGROUND` (efficiency cores).
pub fn set_gentle_build(on: bool) {
    GENTLE_BUILD.store(on, Ordering::Relaxed);
}

/// `true` while gentle background build mode is active.
pub fn gentle_build() -> bool {
    GENTLE_BUILD.load(Ordering::Relaxed)
}

fn desired_mode() -> u8 {
    if gentle_build() {
        3
    } else if fast_build() {
        2
    } else {
        1
    }
}

static XLATE_OPTIMIZED: AtomicBool = AtomicBool::new(false);

/// Speed-up B9, kept here with the other per-run build switches (this file is outside the framework id): the app's "Optimized translator (experimental)" setting (`xlate_optimized`,
/// default off), set by the FFI at every run. `ibuilder_shaderbuild::jobs::XlateOpts::default()` reads it: the translator then runs without its DebugMode. Unlike the build mode it
/// changes outputs (it is in every shader's digest).
pub fn set_xlate_optimized(on: bool) {
    XLATE_OPTIMIZED.store(on, Ordering::Relaxed);
}

/// `true` while the optimized translator setting is on.
pub fn xlate_optimized() -> bool {
    XLATE_OPTIMIZED.load(Ordering::Relaxed)
}

/// Remember the calling thread's class (the thread that runs the chain) as the one a worker gets when it moves to Fast; a class below `QOS_CLASS_DEFAULT` (utility, background, none) counts
/// as `QOS_CLASS_DEFAULT`.
pub fn record_caller_class() {
    #[cfg(target_vendor = "apple")]
    {
        unsafe extern "C" {
            fn qos_class_self() -> u32;
        }
        // SAFETY: plain libSystem call, no arguments.
        let c = unsafe { qos_class_self() };
        FAST_CLASS.store(c.max(QOS_CLASS_USER_INITIATED), Ordering::Relaxed);
    }
}

#[cfg(target_vendor = "apple")]
fn set_self_class(class: u32) {
    // `qos_class_t` is an unsigned int (<sys/qos.h>). The call affects only the calling thread; a failure leaves the class as it was.
    unsafe extern "C" {
        fn pthread_set_qos_class_self_np(qos_class: u32, relative_priority: i32) -> i32;
    }
    // SAFETY: plain libSystem call with two integers, no pointers.
    unsafe {
        pthread_set_qos_class_self_np(class, 0);
    }
}

/// A build worker moves to the mode in effect if it changed since it last looked: called before each translator and SPIRV-Cross call (the app's callbacks, through the FFI). Cheap: one atomic
/// load and a thread-local compare when nothing changed. A thread that is not a build worker is left alone.
pub fn follow() {
    if !enabled() {
        return;
    }
    let want = desired_mode();
    let cool_q = if want == 1 { cool_qos_class() } else { 0 };
    APPLIED.with(|a| {
        let have = a.get();
        if have == 0 {
            return;
        }
        if have == want && (want != 1 || APPLIED_COOL_QOS.with(|c| c.get()) == cool_q) {
            return;
        }
        #[cfg(target_vendor = "apple")]
        set_self_class(match want {
            3 => QOS_CLASS_BACKGROUND,
            2 => FAST_CLASS.load(Ordering::Relaxed),
            _ => cool_q,
        });
        a.set(want);
        if want == 1 {
            APPLIED_COOL_QOS.with(|c| c.set(cool_q));
        }
    });
}

/// `false` when `DM_BUILD_QOS` is `off` / `0` / `false` / `no`; read once.
pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !matches!(
            std::env::var("DM_BUILD_QOS")
                .map(|v| v.trim().to_ascii_lowercase())
                .as_deref(),
            Ok("off" | "0" | "false" | "no")
        )
    })
}

/// The quality-of-service class a shader-preparation worker runs at (`prepare.rs`): the compile runs in Metal's compiler service at the QoS of the thread that asks (measured on macOS), so this is
/// what decides how much of the phone a preparation takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkerClass {
    /// `QOS_CLASS_BACKGROUND`: the efficiency cores, nothing taken from the UI or a build; the default.
    Background,
    /// `QOS_CLASS_UTILITY`: what a Cool build uses.
    Utility,
    /// `QOS_CLASS_DEFAULT`.
    Default,
}

impl WorkerClass {
    /// 0 background, 1 utility, anything else default.
    pub fn from_code(c: i32) -> WorkerClass {
        match c {
            0 => WorkerClass::Background,
            1 => WorkerClass::Utility,
            _ => WorkerClass::Default,
        }
    }
}

/// Sets the calling thread's class (a no-op off Apple targets).
pub fn set_worker_class(class: WorkerClass) {
    #[cfg(target_vendor = "apple")]
    set_self_class(match class {
        WorkerClass::Background => 0x09,
        WorkerClass::Utility => QOS_CLASS_UTILITY,
        WorkerClass::Default => QOS_CLASS_DEFAULT,
    });
    #[cfg(not(target_vendor = "apple"))]
    let _ = class;
}

/// A build worker's first call (on its own thread): Cool lowers the class to utility, Fast leaves the class it inherited (that of the thread that runs the chain). Apple targets only, unless
/// switched off (`DM_BUILD_QOS=off`); a no-op elsewhere. The thread is a build worker from then on: it follows the mode ([`follow`]).
pub fn lower_worker_qos() {
    if !enabled() {
        return;
    }
    let want = desired_mode();
    let cool_q = if want == 1 { cool_qos_class() } else { 0 };
    #[cfg(target_vendor = "apple")]
    match want {
        3 => set_self_class(QOS_CLASS_BACKGROUND),
        1 => set_self_class(cool_q),
        _ => {}
    }
    APPLIED.with(|a| a.set(want));
    if want == 1 {
        APPLIED_COOL_QOS.with(|c| c.set(cool_q));
    }
}

/// The one log line per stage (`None` when off or not an Apple target), for the stage that starts the worker threads.
pub fn log_line(stage: u32) -> Option<String> {
    (cfg!(target_vendor = "apple") && enabled()).then(|| {
        if gentle_build() {
            format!("stage {stage}: worker threads at background QoS (build mode Gentle: efficiency cores only)")
        } else if fast_build() {
            format!("stage {stage}: worker threads at the caller's QoS (build mode Fast: faster and hotter, the UI may lag)")
        } else {
            let cls = if cool_qos_class() == QOS_CLASS_USER_INITIATED {
                "adaptive user-initiated QoS"
            } else {
                "utility QoS"
            };
            format!("stage {stage}: worker threads at {cls} (build mode Cool: P-cores when cool, utility when warm)")
        }
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn lowering_the_class_never_panics_and_is_repeatable() {
        super::lower_worker_qos();
        super::lower_worker_qos();
        assert_eq!(
            super::log_line(3).is_some(),
            cfg!(target_vendor = "apple") && super::enabled()
        );
    }

    #[test]
    fn a_worker_follows_the_mode_and_other_threads_are_left_alone() {
        use super::*;
        // a thread that never started as a build worker: follow() leaves it (the boot path, a live translation)
        std::thread::spawn(|| {
            set_fast_build(true);
            follow();
            assert_eq!(APPLIED.with(|a| a.get()), 0);
        })
        .join()
        .unwrap();
        record_caller_class();
        assert!(FAST_CLASS.load(Ordering::Relaxed) >= QOS_CLASS_DEFAULT);
        std::thread::spawn(|| {
            set_fast_build(false);
            lower_worker_qos();
            let on = enabled();
            assert_eq!(APPLIED.with(|a| a.get()), if on { 1 } else { 0 });
            set_fast_build(true);
            follow();
            assert_eq!(APPLIED.with(|a| a.get()), if on { 2 } else { 0 });
            if let Some(l) = log_line(3) {
                assert!(l.contains("Fast"), "{l}");
            }
            set_fast_build(false);
            follow();
            assert_eq!(APPLIED.with(|a| a.get()), if on { 1 } else { 0 });
            if let Some(l) = log_line(3) {
                assert!(l.contains("Cool"), "{l}");
            }
            set_gentle_build(true);
            follow();
            assert_eq!(APPLIED.with(|a| a.get()), if on { 3 } else { 0 });
            if let Some(l) = log_line(3) {
                assert!(l.contains("Gentle"), "{l}");
            }
            set_gentle_build(false);
            follow();
            assert_eq!(APPLIED.with(|a| a.get()), if on { 1 } else { 0 });
        })
        .join()
        .unwrap();
    }
}
