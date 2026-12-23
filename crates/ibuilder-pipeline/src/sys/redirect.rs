//! The guest's own output: nowhere to look for it otherwise (DECISIONS trap 20). The guest (the host dylib, then the game's `nnMain`) writes to fd 1 and 2. In the app those are the
//! managed runtime's console, not a file, so a boot that died left no line saying how far it got. `dup2` the guest's stdout and stderr onto `Documents/gameapp.guest.log` for the duration of
//! the boot, so the next "it quit" arrives with the guest's own last words (the host's banner, `>>> nnMain`, an abort message). The originals are restored if the boot returns.

use std::ffi::CString;
use std::path::Path;
use std::sync::Mutex;

static SAVED: Mutex<Option<(i32, i32)>> = Mutex::new(None);

/// The guest log's size over which its oldest boots go before the next one, and what stays. It grew without end (9 MB an hour of Resident Evil 4, 100 to 195 for a game that misses its frames)
/// and every launch reads it.
const LOG_MAX: u64 = 16 << 20;
const LOG_KEEP: u64 = 8 << 20;

/// Cuts `path` to its last `keep` bytes when it holds more than `max`, from the first boot's banner in them (from their first whole line when they are all one boot's). True when it did.
fn trim_log(path: &Path, max: u64, keep: u64) -> std::io::Result<bool> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path)?;
    let len = f.metadata()?.len();
    if len <= max {
        return Ok(false);
    }
    f.seek(SeekFrom::Start(len.saturating_sub(keep)))?;
    let mut tail = Vec::new();
    f.take(keep).read_to_end(&mut tail)?;
    let banner = crate::markers::GUEST_RUN_BANNER.as_bytes();
    let mut first_line = None;
    let mut at = 0;
    let from = loop {
        // the window opens inside a line
        let Some(n) = tail[at..].iter().position(|b| *b == b'\n') else {
            break first_line.filter(|n| *n < tail.len()).unwrap_or(0);
        };
        at += n + 1;
        first_line = first_line.or(Some(at));
        if tail[at..].starts_with(banner) {
            break at;
        }
    };
    crate::util::write_atomic(path, &tail[from..])?;
    Ok(true)
}

/// Redirect fd 1 and 2 onto `path` (append, with a banner), cut short first when it is too long. False when the file cannot be opened.
pub fn redirect_guest_output(path: &Path) -> bool {
    let _ = trim_log(path, LOG_MAX, LOG_KEEP); // no log yet, or no room to write a shorter one: it goes on as it is
    let Ok(c) = CString::new(path.as_os_str().as_encoded_bytes()) else {
        return false;
    };
    // SAFETY: plain POSIX calls on descriptors this function opens or duplicates itself; the banner is written with `write` from a live buffer.
    unsafe {
        let fd = libc::open(
            c.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_APPEND,
            0o644 as libc::c_uint,
        );
        if fd < 0 {
            return false;
        }
        let banner = format!(
            "\n{}{} (what the host and the game wrote to fd 1/2) ====\n",
            crate::markers::GUEST_RUN_BANNER,
            std::process::id()
        );
        let _ = libc::write(fd, banner.as_ptr() as *const libc::c_void, banner.len());
        let mut saved = SAVED.lock().unwrap();
        // already redirected (a boot that did not restore): the originals saved then are kept. Duplicating fd 1/2 again saved the log itself as
        // « the console » and leaked the real one: a restore left the output in the log for good
        if saved.is_none() {
            let out = libc::dup(1);
            let err = libc::dup(2);
            *saved = Some((out, err));
        }
        libc::dup2(fd, 1);
        libc::dup2(fd, 2);
        libc::close(fd);
    }
    true
}

/// One line (and its newline) on fd 2, in one `write(2)`: while the guest's output is redirected, that is `Documents/gameapp.guest.log`.
pub fn write_fd2(line: &str) {
    let mut b = Vec::with_capacity(line.len() + 1);
    b.extend_from_slice(line.as_bytes());
    b.push(b'\n');
    // SAFETY: `write` from a live buffer of `b.len()` bytes to a descriptor this process owns (or a closed one: the call then fails, which is ignored).
    unsafe {
        let _ = libc::write(2, b.as_ptr() as *const libc::c_void, b.len());
    }
}

/// Put fd 1 and 2 back.
pub fn restore_output() {
    if let Some((out, err)) = SAVED.lock().unwrap().take() {
        // SAFETY: `out`/`err` are the duplicates `redirect_guest_output` made; each is closed once, here.
        unsafe {
            if out >= 0 {
                libc::dup2(out, 1);
                libc::close(out);
            }
            if err >= 0 {
                libc::dup2(err, 2);
                libc::close(err);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    /// fd 1/2 are the process's: one test at a time moves them
    static STDIO: Mutex<()> = Mutex::new(());

    /// `(st_dev, st_ino)` of what fd `n` is open on
    fn file_of(n: i32) -> (u64, u64) {
        // SAFETY: `fstat` on a descriptor of this process into a zeroed, live `stat`
        unsafe {
            let mut st: libc::stat = std::mem::zeroed();
            assert_eq!(libc::fstat(n, &mut st), 0);
            (st.st_dev as u64, st.st_ino as u64)
        }
    }

    #[test]
    fn a_second_redirect_keeps_the_console_it_restores() {
        let _g = STDIO.lock().unwrap_or_else(|e| e.into_inner());
        let d = TempDir::new("redirect-twice");
        let before = (file_of(1), file_of(2));
        assert!(redirect_guest_output(&d.join("a.log")));
        assert!(redirect_guest_output(&d.join("b.log")));
        restore_output();
        assert_eq!(
            (file_of(1), file_of(2)),
            before,
            "fd 1/2 are back on the console, not on a.log"
        );
    }

    #[test]
    fn a_long_guest_log_keeps_its_last_boots() {
        let d = TempDir::new("redirect-trim");
        let p = d.join("gameapp.guest.log");
        let boot = |n: u32, lines: usize| {
            format!(
                "\n==== guest output, pid {n} (what the host wrote) ====\n{}",
                "[slowframe] 33 ms\n".repeat(lines)
            )
        };
        let read = || std::fs::read_to_string(&p).unwrap();
        assert!(trim_log(&p, 2000, 1000).is_err(), "no log yet");
        let all = boot(1, 40) + &boot(2, 40) + &boot(3, 20);
        std::fs::write(&p, &all).unwrap();
        assert!(!trim_log(&p, all.len() as u64, 1000).unwrap());
        assert_eq!(read(), all);
        // whole boots only: the second one began before the window
        assert!(trim_log(&p, 1000, 1000).unwrap());
        assert_eq!(read(), boot(3, 20)[1..]);
        // one boot longer than the window: its last lines
        std::fs::write(&p, boot(4, 200)).unwrap();
        assert!(trim_log(&p, 1000, 90).unwrap());
        assert_eq!(read(), "[slowframe] 33 ms\n".repeat(4));
        // and the boot that starts appends to what is left
        let _g = STDIO.lock().unwrap_or_else(|e| e.into_inner());
        assert!(redirect_guest_output(&p));
        restore_output();
        assert!(read().starts_with("[slowframe]") && read().contains("==== guest output, pid "));
    }

    #[test]
    fn stdout_goes_to_the_log_and_comes_back() {
        let _g = STDIO.lock().unwrap_or_else(|e| e.into_inner());
        let d = TempDir::new("redirect");
        let p = d.join("gameapp.guest.log");
        assert!(redirect_guest_output(&p));
        // write straight to fd 1 (the Rust test harness captures `println!`, but the fd is what the C guest uses)
        let msg = b"[dm] >>> nnMain\n";
        // SAFETY: fd 1 is open (just redirected) and `msg` is a live buffer.
        unsafe { libc::write(1, msg.as_ptr() as *const libc::c_void, msg.len()) };
        // the boot's dlopen failure goes to fd 2 as well (review r5 P1): it lands in this boot's section, where `note_boot_result` reads it
        write_fd2(
            "[gameapp] dlopen FAILED: tried: '/x' (file system sandbox blocked mmap() of '/x')",
        );
        restore_output();
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(
            text.contains("==== guest output, pid ") && text.contains("[dm] >>> nnMain"),
            "{text}"
        );
        assert!(crate::markers::last_guest_run_refused(&p), "{text}");
        assert!(
            !redirect_guest_output(&d.join("no/such/dir/x.log")),
            "an unopenable log leaves the descriptors alone"
        );
    }
}
