//! A signal-driven exit leaves a cause in the log. iOS reclaims a process in ways that all look like "the app closed by itself". A handler for the fatal signals the host does NOT own (it installs
//! its own SIGTERM handler for the graceful shutdown, docs/PIPELINE-IOS.md 6.4) writes one final line through `write(2)`, which is async-signal-safe, and then re-raises so the system still sees
//! the crash as a crash. So the next "it closed by itself" arrives with a signal name instead of a guess; `state::classify_previous_run` reads this line (`received SIG`).

use std::sync::atomic::{AtomicI32, Ordering};

static LOG_FD: AtomicI32 = AtomicI32::new(-1);

const SIGS: [libc::c_int; 6] = [
    libc::SIGABRT,
    libc::SIGBUS,
    libc::SIGFPE,
    libc::SIGILL,
    libc::SIGSEGV,
    libc::SIGTRAP,
];

pub fn signal_name(sig: libc::c_int) -> &'static str {
    match sig {
        libc::SIGABRT => "SIGABRT",
        libc::SIGBUS => "SIGBUS",
        libc::SIGFPE => "SIGFPE",
        libc::SIGILL => "SIGILL",
        libc::SIGSEGV => "SIGSEGV",
        libc::SIGTRAP => "SIGTRAP",
        _ => "SIG?",
    }
}

extern "C" fn fatal_signal(sig: libc::c_int) {
    const PRE: &[u8] = b"\n[gameapp] received ";
    const MID: &[u8] =
        b": the process is terminating here (this line is the cause the log carries)\n";
    let fd = LOG_FD.load(Ordering::Relaxed);
    let name = signal_name(sig).as_bytes();
    // SAFETY: only async-signal-safe calls (write, signal, raise) on static buffers; the fd is the log's, kept open for the process's life.
    unsafe {
        if fd >= 0 {
            let _ = libc::write(fd, PRE.as_ptr() as *const libc::c_void, PRE.len());
            let _ = libc::write(fd, name.as_ptr() as *const libc::c_void, name.len());
            let _ = libc::write(fd, MID.as_ptr() as *const libc::c_void, MID.len());
        }
        libc::signal(sig, libc::SIG_DFL);
        libc::raise(sig);
    }
}

/// Install the handler. `log_fd` is the chain log's descriptor; the handler keeps its OWN duplicate for the life of the process (the shim wrote through the caller's stream, which it closed at
/// the end of a run: a late signal would then have written into whatever reused that descriptor).
pub fn install_signal_logger(log_fd: i32) {
    // SAFETY: dup of a descriptor the caller owns; the duplicate is ours, the previous one (if any) is closed once.
    let own = unsafe { libc::dup(log_fd) };
    let old = LOG_FD.swap(own, Ordering::Relaxed);
    if old >= 0 {
        // SAFETY: the previous duplicate this function made.
        unsafe { libc::close(old) };
    }
    let ours = fatal_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
    for s in SIGS {
        // Only a signal nobody handles yet (or one we already hold): the engine's `crash_install` owns
        // SIGBUS/SIGSEGV once a game has booted in this process, and its handler IS the NVN write
        // tracker (a tracked page's first CPU write faults into it). Taking it back here would kill the
        // process on the first tracked write -- e.g. a DirectArchive guest read (docs/DIRECT-ARCHIVE.md).
        // SAFETY: sigaction with a null new action only reads the current disposition.
        let current = unsafe {
            let mut old: libc::sigaction = std::mem::zeroed();
            if libc::sigaction(s, std::ptr::null(), &mut old) != 0 {
                continue;
            }
            old.sa_sigaction
        };
        if current != libc::SIG_DFL && current != ours {
            continue;
        }
        // SAFETY: registers an `extern "C" fn(c_int)` as the handler.
        unsafe {
            libc::signal(s, ours);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(signal_name(libc::SIGSEGV), "SIGSEGV");
        assert_eq!(signal_name(libc::SIGABRT), "SIGABRT");
        assert_eq!(signal_name(libc::SIGUSR1), "SIG?");
    }

    extern "C" fn foreign(_: libc::c_int) {}

    fn handler_of(s: libc::c_int) -> libc::sighandler_t {
        // SAFETY: reads the disposition only.
        unsafe {
            let mut old: libc::sigaction = std::mem::zeroed();
            assert_eq!(libc::sigaction(s, std::ptr::null(), &mut old), 0);
            old.sa_sigaction
        }
    }

    /// The engine's crash handler (the NVN write tracker) must survive a chain run in the same process.
    #[test]
    fn a_handler_already_installed_is_never_replaced() {
        let foreign_h = foreign as extern "C" fn(libc::c_int) as libc::sighandler_t;
        let ours = fatal_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
        // SAFETY: test-only dispositions, restored below.
        let (prev_bus, prev_segv) = unsafe {
            (
                libc::signal(libc::SIGBUS, foreign_h),
                libc::signal(libc::SIGSEGV, libc::SIG_DFL),
            )
        };
        install_signal_logger(2);
        assert_eq!(
            handler_of(libc::SIGBUS),
            foreign_h,
            "an owner's SIGBUS handler was replaced"
        );
        assert_eq!(
            handler_of(libc::SIGSEGV),
            ours,
            "a default SIGSEGV is taken"
        );
        install_signal_logger(2); // a second run keeps its own handler
        assert_eq!(handler_of(libc::SIGSEGV), ours);
        // SAFETY: restores what the test changed.
        unsafe {
            libc::signal(libc::SIGBUS, prev_bus);
            libc::signal(libc::SIGSEGV, prev_segv);
        }
    }
}
