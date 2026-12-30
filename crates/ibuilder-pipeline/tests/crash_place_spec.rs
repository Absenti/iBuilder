//! What a crash leaves in the log (`sys::signals`): the place of the fault, its callers, then the `received SIG` line the next launch reads. Each case runs in a copy of this test program, which
//! dies of it.
#![cfg(all(target_vendor = "apple", target_arch = "aarch64"))]

use ibuilder_pipeline::state::{PreviousRun, classify_previous_run_exit, last_run_line_of};
use ibuilder_pipeline::sys::signals::{install_signal_logger, watch_this_thread};
use std::os::fd::AsRawFd;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};

const CASE: &str = "IBNX_CRASH_CASE";
const LOG: &str = "IBNX_CRASH_LOG";

#[inline(never)]
fn reads_past_the_end(at: usize) -> u8 {
    // SAFETY: none: this is the fault under test.
    let v = unsafe { std::ptr::read_volatile(at as *const u8) };
    std::hint::black_box(v)
}

static OWNER: AtomicU32 = AtomicU32::new(0);
/// A runtime that owns the signal, as .NET's does: it ends the process with a code of its own.
extern "C" fn owner(_: libc::c_int) {
    // SAFETY: _exit is async-signal-safe.
    unsafe { libc::_exit(40 + OWNER.fetch_add(1, Ordering::SeqCst) as i32) }
}
/// One that repairs what it finds: the fault of another thread is its own business.
extern "C" fn repairs(_: libc::c_int, _: *mut libc::siginfo_t, context: *mut libc::c_void) {
    OWNER.fetch_add(1, Ordering::SeqCst);
    // SAFETY: skips the faulting instruction.
    unsafe {
        (*(*context.cast::<libc::ucontext_t>()).uc_mcontext)
            .__ss
            .__pc += 4
    };
}

static FOUND: OnceLock<libc::sigaction> = OnceLock::new();
/// .NET's own handler with a fault that is not managed code's (NativeAOT, `SIGSEGVHandler`): it calls the handler it found when the runtime started, and returns.
extern "C" fn gives_back(s: libc::c_int, i: *mut libc::siginfo_t, c: *mut libc::c_void) {
    let found = FOUND.get().unwrap();
    assert!(found.sa_flags & libc::SA_SIGINFO != 0);
    // SAFETY: the handler registered with SA_SIGINFO.
    unsafe {
        std::mem::transmute::<
            libc::sighandler_t,
            extern "C" fn(libc::c_int, *mut libc::siginfo_t, *mut libc::c_void),
        >(found.sa_sigaction)(s, i, c)
    }
}

/// Not a test of its own: what the copies run.
#[test]
fn child() {
    let Ok(case) = std::env::var(CASE) else {
        return;
    };
    let log = std::fs::File::create(std::env::var_os(LOG).unwrap()).unwrap();
    let on = |h: libc::sighandler_t, flags: libc::c_int| {
        for s in [libc::SIGSEGV, libc::SIGBUS] {
            // SAFETY: test handlers of the shape their flags say.
            unsafe {
                let mut a: libc::sigaction = std::mem::zeroed();
                a.sa_sigaction = h;
                a.sa_flags = flags;
                assert_eq!(libc::sigaction(s, &a, std::ptr::null_mut()), 0);
            }
        }
    };
    // the Rust runtime has its own handlers for the stack's guard page: gone, as in the app
    on(libc::SIG_DFL, 0);
    match case.as_str() {
        "plain" => {
            install_signal_logger(log.as_raw_fd());
            reads_past_the_end(0x2ff8_c0a0);
        }
        "abort" => {
            install_signal_logger(log.as_raw_fd());
            std::process::abort();
        }
        "owned" => {
            on(owner as extern "C" fn(libc::c_int) as usize, 0);
            install_signal_logger(log.as_raw_fd());
            let _watch = watch_this_thread().unwrap();
            reads_past_the_end(0x2ff8_c0a0);
        }
        "owned, not watched" => {
            on(owner as extern "C" fn(libc::c_int) as usize, 0);
            install_signal_logger(log.as_raw_fd());
            drop(watch_this_thread().unwrap());
            reads_past_the_end(0x2ff8_c0a0);
        }
        "another thread's" => {
            on(
                repairs as extern "C" fn(libc::c_int, *mut libc::siginfo_t, *mut libc::c_void)
                    as usize,
                libc::SA_SIGINFO,
            );
            install_signal_logger(log.as_raw_fd());
            let _watch = watch_this_thread().unwrap();
            assert!(watch_this_thread().is_none(), "one at a time");
            std::thread::spawn(|| reads_past_the_end(0x2ff8_c0a0))
                .join()
                .unwrap();
            // SAFETY: ends this copy at once.
            unsafe { libc::_exit(60 + OWNER.load(Ordering::SeqCst) as i32) }
        }
        // the translator opened after an earlier run: its runtime found this logger in place
        "given back" | "another thread's, given back" => {
            install_signal_logger(log.as_raw_fd());
            // SAFETY: reads the disposition only; the alarm ends a copy that would go round for ever.
            unsafe {
                libc::alarm(3);
                let mut a: libc::sigaction = std::mem::zeroed();
                libc::sigaction(libc::SIGSEGV, std::ptr::null(), &mut a);
                assert!(FOUND.set(a).is_ok());
            }
            on(
                gives_back as extern "C" fn(libc::c_int, *mut libc::siginfo_t, *mut libc::c_void)
                    as usize,
                libc::SA_SIGINFO,
            );
            install_signal_logger(log.as_raw_fd());
            let _watch = watch_this_thread().unwrap();
            if case == "given back" {
                reads_past_the_end(0x2ff8_c0a0);
            }
            let _ = std::thread::spawn(|| reads_past_the_end(0x2ff8_c0a0)).join();
        }
        _ => unreachable!(),
    }
    unreachable!("{case} did not end the process");
}

/// (exit code, signal, the log)
fn run(case: &str) -> (Option<i32>, Option<i32>, String, PathBuf) {
    use std::os::unix::process::ExitStatusExt;
    let log = ibuilder_testkit::temp_dir().join(format!(
        "ibnx-crash-{}-{}.log",
        std::process::id(),
        case.replace([' ', ',', '\''], "-")
    ));
    let s = Command::new(std::env::current_exe().unwrap())
        .args(["child", "--exact", "--nocapture"])
        .env(CASE, case)
        .env(LOG, &log)
        .output()
        .unwrap()
        .status;
    let text = std::fs::read_to_string(&log).unwrap();
    (s.code(), s.signal(), text, log)
}

fn lines(t: &str) -> Vec<&str> {
    t.lines().filter(|l| !l.is_empty()).collect()
}

#[test]
fn a_fault_says_where_and_the_last_line_stays_the_one_the_next_launch_reads() {
    let (_, sig, text, log) = run("plain");
    assert!(
        matches!(sig, Some(libc::SIGSEGV | libc::SIGBUS)),
        "the system still sees the crash: {sig:?}"
    );
    let l = lines(&text);
    assert_eq!(l.len(), 3, "{text}");
    let exe = std::env::current_exe().unwrap();
    let exe = exe.file_name().unwrap().to_string_lossy();
    let me = &exe[..exe.len().min(48)];
    assert!(
        l[0].starts_with(&format!("[gameapp] crash at: {me}+0x"))
            && l[0].ends_with(", address 0x2ff8c0a0"),
        "{text}"
    );
    assert!(
        l[1].starts_with(&format!("[gameapp] crash called from: {me}+0x"))
            && l[1].matches('+').count() >= 3,
        "{text}"
    );
    assert!(!text.contains('/'), "no folder of the install: {text}");
    let last = last_run_line_of(&log);
    assert!(last.contains("received SIG"), "{last}");
    assert_eq!(
        classify_previous_run_exit(
            Some("stage 5/5: booting the guest (x)"),
            Some(&last),
            None,
            None
        ),
        PreviousRun::FaultInGuest
    );
}

#[test]
fn an_abort_names_its_callers() {
    let (_, sig, text, _) = run("abort");
    assert_eq!(sig, Some(libc::SIGABRT));
    let l = lines(&text);
    assert!(
        l[0].starts_with("[gameapp] crash at: libsystem_kernel.dylib+0x")
            && !l[0].contains("address"),
        "{text}"
    );
    assert!(l[2].contains("received SIGABRT"), "{text}");
}

#[test]
fn a_runtime_that_owns_the_signal_gets_it_after_the_log() {
    let (code, _, text, _) = run("owned");
    assert_eq!(code, Some(40), "its handler ran, once");
    assert_eq!(lines(&text).len(), 3, "{text}");
    assert!(lines(&text)[2].contains("received SIG"), "{text}");
    // the watch over, the signal is its own again
    let (code, _, text, _) = run("owned, not watched");
    assert_eq!((code, text.as_str()), (Some(40), ""));
}

#[test]
fn a_fault_of_another_thread_is_its_owners_alone() {
    let (code, _, text, _) = run("another thread's");
    assert_eq!((code, text.as_str()), (Some(61), ""));
}

/// The owner knows nothing of the fault and gives it to the handler it found, this one: the run ends there, said once. It went round for ever, a log line at each turn.
#[test]
fn a_fault_the_owner_gives_back_ends_the_run_and_is_said_once() {
    for case in ["given back", "another thread's, given back"] {
        let (code, sig, text, _) = run(case);
        assert!(
            matches!(sig, Some(libc::SIGSEGV | libc::SIGBUS)),
            "{case}: {code:?} {sig:?}, {} bytes of log",
            text.len()
        );
        let l = lines(&text);
        assert_eq!(l.len(), 3, "{case}: {text}");
        assert!(l[2].contains("received SIG"), "{case}: {text}");
    }
}
