//! A signal-driven exit leaves a cause in the log. A handler for the fatal signals the host does NOT own (it has its own SIGTERM handler, docs/PIPELINE-IOS.md
//! 6.4) writes the place of the fault, then one final line (`received SIG`, which `state::classify_previous_run` reads and must stay last), through `write(2)`,
//! which is async-signal-safe, and re-raises.
//!
//! THE PLACE. `crash at: dyld+0x3f2c4, address 0x2ff8c0a08` and the callers below it, each as `<image>+<offset>`. The images are read beforehand
//! ([`note_images`]): `dladdr` takes dyld's lock, and a fault inside `dlopen` holds it.
//!
//! WHILE THE GAME'S FRAMEWORK LOADS ([`watch_this_thread`]). The .NET runtime of the shader translator has its own SIGSEGV / SIGBUS handler in a process that
//! has just built a game, and [`install_signal_logger`] leaves an owner in place. For the time of the `dlopen` a fault OF THAT THREAD is logged first, then
//! given to the owner.

use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicPtr, AtomicUsize, Ordering};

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

// ---------- The images of the process ----------
const NAME: usize = 48;

struct Image {
    start: usize,
    end: usize,
    name: [u8; NAME],
    len: usize,
}

/// The table the handler reads: made whole, then published; never freed (a handler of another thread may be reading the one before it), and made again only when images were added.
static IMAGES: AtomicPtr<Vec<Image>> = AtomicPtr::new(std::ptr::null_mut());
static IMAGES_COUNT: AtomicUsize = AtomicUsize::new(0);

#[cfg(target_vendor = "apple")]
mod apple {
    use super::{Image, NAME};
    use std::ffi::{CStr, c_char, c_int, c_void};

    unsafe extern "C" {
        fn _dyld_image_count() -> u32;
        fn _dyld_get_image_header(i: u32) -> *const u8;
        fn _dyld_get_image_name(i: u32) -> *const c_char;
        static mach_task_self_: u32;
        fn task_info(task: u32, flavor: u32, info: *mut i32, count: *mut u32) -> c_int;
        fn vm_read_overwrite(
            task: u32,
            addr: usize,
            size: usize,
            data: usize,
            out: *mut usize,
        ) -> c_int;
    }

    pub fn count() -> usize {
        // SAFETY: no argument, any thread.
        unsafe { _dyld_image_count() as usize }
    }

    /// The size of `__TEXT`: an image's code is there, from its header on.
    ///
    /// # Safety
    /// `header` is a loaded 64-bit image's.
    unsafe fn text_size(header: *const u8) -> usize {
        // SAFETY: the load commands follow the header, `sizeofcmds` bytes of them (loaded with it).
        unsafe {
            if header.cast::<u32>().read_unaligned() != 0xfeed_facf {
                return 0;
            }
            let ncmds = header.add(16).cast::<u32>().read_unaligned();
            let mut at = header.add(32);
            for _ in 0..ncmds {
                let cmd = at.cast::<u32>().read_unaligned();
                let size = at.add(4).cast::<u32>().read_unaligned() as usize;
                if cmd == 0x19 && std::slice::from_raw_parts(at.add(8), 7) == b"__TEXT\0" {
                    return at.add(32).cast::<u64>().read_unaligned() as usize;
                }
                at = at.add(size);
            }
            0
        }
    }

    fn image(header: *const u8, path: &[u8]) -> Option<Image> {
        // SAFETY: a header dyld gave.
        let size = unsafe { text_size(header) };
        if size == 0 {
            return None;
        }
        let base = path.rsplit(|b| *b == b'/').next().unwrap_or(path); // never the folders: they name the install
        let len = base.len().min(NAME);
        let mut name = [0u8; NAME];
        name[..len].copy_from_slice(&base[..len]);
        Some(Image {
            start: header as usize,
            end: header as usize + size,
            name,
            len,
        })
    }

    pub fn images() -> Vec<Image> {
        let n = count();
        let mut v = Vec::with_capacity(n + 1);
        for i in 0..n as u32 {
            // SAFETY: an index past the end (an image that left meanwhile) gives NULL.
            let (h, p) = unsafe { (_dyld_get_image_header(i), _dyld_get_image_name(i)) };
            if h.is_null() || p.is_null() {
                continue;
            }
            // SAFETY: dyld's own NUL-terminated path.
            v.extend(image(h, unsafe { CStr::from_ptr(p) }.to_bytes()));
        }
        // dyld itself is not in its list: `task_info(TASK_DYLD_INFO)` -> `dyld_all_image_infos.dyldImageLoadAddress` (mach-o/dyld_images.h)
        let mut info = [0i32; 5];
        let mut words = info.len() as u32;
        // SAFETY: TASK_DYLD_INFO (17) fills at most `words` words; the structure it names stays mapped for the life of the process.
        unsafe {
            if task_info(mach_task_self_, 17, info.as_mut_ptr(), &mut words) == 0 {
                let all =
                    (u64::from(info[0] as u32) | u64::from(info[1] as u32) << 32) as *const u8;
                if !all.is_null() {
                    let dyld = all.add(32).cast::<*const u8>().read_unaligned();
                    if !dyld.is_null() && !v.iter().any(|x| x.start == dyld as usize) {
                        v.extend(image(dyld, b"dyld"));
                    }
                }
            }
        }
        v
    }

    /// Two words of this process at `addr`, or `None` where nothing is mapped (no fault: the kernel looks). Safe in a signal handler: one trap.
    pub fn peek(addr: usize) -> Option<[usize; 2]> {
        let mut out = [0usize; 2];
        let mut got = 0usize;
        // SAFETY: the kernel copies at most 16 bytes into `out`.
        let rc = unsafe {
            vm_read_overwrite(
                mach_task_self_,
                addr,
                16,
                out.as_mut_ptr() as usize,
                &mut got,
            )
        };
        (rc == 0 && got == 16).then_some(out)
    }

    /// Where the fault happened: (pc, lr, fp).
    #[cfg(target_arch = "aarch64")]
    pub fn registers(context: *mut c_void) -> Option<(usize, usize, usize)> {
        if context.is_null() {
            return None;
        }
        // SAFETY: the third argument of an SA_SIGINFO handler.
        unsafe {
            let m = (*context.cast::<libc::ucontext_t>()).uc_mcontext;
            if m.is_null() {
                return None;
            }
            let s = &(*m).__ss;
            Some((s.__pc as usize, s.__lr as usize, s.__fp as usize))
        }
    }
    #[cfg(not(target_arch = "aarch64"))]
    pub fn registers(_: *mut c_void) -> Option<(usize, usize, usize)> {
        None
    }
}

/// Reads the images of the process for the handler. A few milliseconds, and nothing when none was added since the last time.
pub fn note_images() {
    #[cfg(target_vendor = "apple")]
    {
        let n = apple::count();
        if IMAGES_COUNT.swap(n, Ordering::AcqRel) != n {
            let table = Box::into_raw(Box::new(apple::images()));
            IMAGES.store(table, Ordering::Release);
        }
    }
}

// ---------- What the handler writes ----------
/// A line put together without an allocation (the handler's stack).
struct Line {
    b: [u8; 2048],
    n: usize,
}

impl Line {
    fn new() -> Line {
        Line { b: [0; 2048], n: 0 }
    }
    fn text(&mut self, t: &[u8]) -> &mut Line {
        let k = t.len().min(self.b.len() - self.n);
        self.b[self.n..self.n + k].copy_from_slice(&t[..k]);
        self.n += k;
        self
    }
    fn hex(&mut self, v: usize) -> &mut Line {
        let mut d = [0u8; 18];
        let mut i = d.len();
        let mut x = v;
        loop {
            i -= 1;
            d[i] = b"0123456789abcdef"[x & 15];
            x >>= 4;
            if x == 0 {
                break;
            }
        }
        i -= 2;
        d[i..i + 2].copy_from_slice(b"0x");
        self.text(&d[i..])
    }
    /// `<image>+<offset>`; `?+<offset>` in an image the table does not hold (the simulator's own dyld), the address alone in memory of no image
    fn place(&mut self, addr: usize) -> &mut Line {
        let t = IMAGES.load(Ordering::Acquire);
        if !t.is_null() {
            // SAFETY: published whole, never freed.
            for im in unsafe { &*t } {
                if addr >= im.start && addr < im.end {
                    return self
                        .text(&im.name[..im.len])
                        .text(b"+")
                        .hex(addr - im.start);
                }
            }
        }
        match unlisted_header(addr) {
            Some(h) => self.text(b"?+").hex(addr - h),
            None => self.hex(addr),
        }
    }
    fn send(&self, fd: i32) {
        // SAFETY: write(2) of this buffer.
        let _ = unsafe { libc::write(fd, self.b.as_ptr().cast(), self.n) };
    }
}

/// The Mach-O header below `addr`, looked for a page at a time: an offset from it still names the function, an address of this run does not.
#[cfg(target_vendor = "apple")]
fn unlisted_header(addr: usize) -> Option<usize> {
    const PAGE: usize = 4 << 10; // the shared cache packs its images closer than the pages of the system
    let mut at = addr & !(PAGE - 1);
    for _ in 0..4096 {
        if apple::peek(at)?[0] & 0xffff_ffff == 0xfeed_facf {
            return Some(at);
        }
        at = at.checked_sub(PAGE)?;
    }
    None
}
#[cfg(not(target_vendor = "apple"))]
fn unlisted_header(_: usize) -> Option<usize> {
    None
}

/// The callers written below the place of the fault.
const FRAMES: usize = 16;
/// Pointers of system code are signed on the stack (arm64e): the address is in the low 47 bits.
const ADDRESS: usize = 0x7fff_ffff_ffff;

/// The place of the fault and its callers, in two lines.
#[cfg(target_vendor = "apple")]
fn write_place(fd: i32, sig: libc::c_int, info: *mut libc::siginfo_t, context: *mut libc::c_void) {
    let Some((pc, lr, fp)) = apple::registers(context) else {
        return;
    };
    let mut l = Line::new();
    l.text(b"\n[gameapp] crash at: ").place(pc & ADDRESS);
    if (sig == libc::SIGSEGV || sig == libc::SIGBUS) && !info.is_null() {
        // SAFETY: the second argument of an SA_SIGINFO handler.
        l.text(b", address ")
            .hex(unsafe { (*info).si_addr } as usize);
    }
    l.text(b"\n").send(fd);
    let mut l = Line::new();
    l.text(b"[gameapp] crash called from: ").place(lr & ADDRESS);
    let (mut at, mut last) = (fp, lr & ADDRESS);
    for _ in 0..FRAMES {
        // a frame record: the caller's, and the address it returns to
        if at == 0 || at & 7 != 0 {
            break;
        }
        let Some([next, ret]) = apple::peek(at) else {
            break;
        };
        let ret = ret & ADDRESS;
        if ret == 0 {
            break;
        }
        if ret != last {
            l.text(b", ").place(ret);
        }
        last = ret;
        if next <= at {
            break; // the stack grows down: a caller's record is above
        }
        at = next;
    }
    l.text(b"\n").send(fd);
}
#[cfg(not(target_vendor = "apple"))]
fn write_place(_: i32, _: libc::c_int, _: *mut libc::siginfo_t, _: *mut libc::c_void) {}

type Handler = extern "C" fn(libc::c_int, *mut libc::siginfo_t, *mut libc::c_void);

extern "C" fn fatal_signal(
    sig: libc::c_int,
    info: *mut libc::siginfo_t,
    context: *mut libc::c_void,
) {
    const PRE: &[u8] = b"\n[gameapp] received ";
    const MID: &[u8] =
        b": the process is terminating here (this line is the cause the log carries)\n";
    let mut owner = SIGS
        .iter()
        .position(|s| *s == sig)
        .filter(|i| WATCH.on[*i].load(Ordering::Acquire))
        // SAFETY: written before `on` was set, read only while it is.
        .map(|i| unsafe { *WATCH.owner[i].0.get() });
    // SAFETY: pthread_self is async-signal-safe on Apple's systems (it reads a register).
    let watched = unsafe { libc::pthread_self() } as usize == WATCH.thread.load(Ordering::Acquire);
    // An owner that does not know the fault gives it to the handler it found, which is this one when .NET was opened after an earlier run: back here the fault is nobody's, and passing it on
    // again would never end.
    if let Some(o) = &owner
        && !watched
    {
        if WATCH.passed.swap(context as usize, Ordering::AcqRel) != context as usize {
            forward(o, sig, info, context); // another thread's own business (the .NET runtime turns some faults into exceptions)
            let _ = WATCH.passed.compare_exchange(
                context as usize,
                0,
                Ordering::AcqRel,
                Ordering::Relaxed,
            );
            return;
        }
        owner = None;
    }
    let fd = LOG_FD.load(Ordering::Relaxed);
    if fd >= 0 && !(watched && WATCH.said.swap(owner.is_some(), Ordering::AcqRel)) {
        write_place(fd, sig, info, context);
        Line::new()
            .text(PRE)
            .text(signal_name(sig).as_bytes())
            .text(MID)
            .send(fd);
    }
    // SAFETY: only async-signal-safe calls (sigaction, signal, raise).
    unsafe {
        if let Some(o) = &owner {
            // the instruction runs again under the owner's handler, which ends the process its own way; the watch of this signal is over (`on`: what comes back is no longer the owner's)
            if let Some(i) = SIGS.iter().position(|s| *s == sig) {
                WATCH.on[i].store(false, Ordering::Release);
            }
            libc::sigaction(sig, o, std::ptr::null_mut());
            return;
        }
        libc::signal(sig, libc::SIG_DFL);
        libc::raise(sig);
    }
}

fn ours() -> libc::sighandler_t {
    fatal_signal as Handler as libc::sighandler_t
}

fn action() -> libc::sigaction {
    // SAFETY: a zeroed sigaction is one with an empty mask.
    let mut a: libc::sigaction = unsafe { std::mem::zeroed() };
    a.sa_sigaction = ours();
    a.sa_flags = libc::SA_SIGINFO | libc::SA_RESTART | libc::SA_ONSTACK;
    a
}

fn current(sig: libc::c_int) -> Option<libc::sigaction> {
    // SAFETY: sigaction with a null new action only reads the current disposition.
    unsafe {
        let mut old: libc::sigaction = std::mem::zeroed();
        (libc::sigaction(sig, std::ptr::null(), &mut old) == 0).then_some(old)
    }
}

/// Install the handler. `log_fd` is the chain log's descriptor; the handler keeps its OWN duplicate for the life of the process (the shim wrote through the caller's stream, which it closed at
/// the end of a run: a late signal would then have written into whatever reused that descriptor).
pub fn install_signal_logger(log_fd: i32) {
    note_images();
    // SAFETY: dup of a descriptor the caller owns; the duplicate is ours, the previous one (if any) is closed once.
    let own = unsafe { libc::dup(log_fd) };
    let old = LOG_FD.swap(own, Ordering::Relaxed);
    if old >= 0 {
        // SAFETY: the previous duplicate this function made.
        unsafe { libc::close(old) };
    }
    for s in SIGS {
        // Only a signal nobody handles yet (or one we already hold): the engine's `crash_install` owns
        // SIGBUS/SIGSEGV once a game has booted in this process, and its handler IS the NVN write
        // tracker (a tracked page's first CPU write faults into it). Taking it back here would kill the
        // process on the first tracked write -- e.g. a DirectArchive guest read (docs/DIRECT-ARCHIVE.md).
        let Some(old) = current(s) else { continue };
        if old.sa_sigaction != libc::SIG_DFL && old.sa_sigaction != ours() {
            continue;
        }
        // SAFETY: registers an SA_SIGINFO handler of that shape.
        unsafe {
            libc::sigaction(s, &action(), std::ptr::null_mut());
        }
    }
}

// ---------- While the game's framework loads ----------
struct Owner(UnsafeCell<libc::sigaction>);
// SAFETY: written by the one thread that holds WATCH.busy while `on` is false, read while it is true.
unsafe impl Sync for Owner {}

struct Watch {
    busy: AtomicBool,
    thread: AtomicUsize,
    on: [AtomicBool; SIGS.len()],
    owner: [Owner; SIGS.len()],
    /// the watched thread's fault is in the log already
    said: AtomicBool,
    /// the context of the fault another thread's owner is looking at
    passed: AtomicUsize,
}
static WATCH: Watch = Watch {
    busy: AtomicBool::new(false),
    thread: AtomicUsize::new(0),
    on: [const { AtomicBool::new(false) }; SIGS.len()],
    // SAFETY: a zeroed sigaction is SIG_DFL with an empty mask.
    owner: [const { Owner(UnsafeCell::new(unsafe { std::mem::zeroed() })) }; SIGS.len()],
    said: AtomicBool::new(false),
    passed: AtomicUsize::new(0),
};

/// The owner's handler, called as the system would have.
fn forward(
    o: &libc::sigaction,
    sig: libc::c_int,
    info: *mut libc::siginfo_t,
    context: *mut libc::c_void,
) {
    if o.sa_sigaction == libc::SIG_IGN || o.sa_sigaction == libc::SIG_DFL {
        return; // never watched (`watch_this_thread` takes a real handler only)
    }
    // SAFETY: the handler that was registered with these flags, given what this one received.
    unsafe {
        if o.sa_flags & libc::SA_SIGINFO != 0 {
            std::mem::transmute::<libc::sighandler_t, Handler>(o.sa_sigaction)(sig, info, context);
        } else {
            std::mem::transmute::<libc::sighandler_t, extern "C" fn(libc::c_int)>(o.sa_sigaction)(
                sig,
            );
        }
    }
}

/// Until it is dropped, a fatal signal of the calling thread is written to the log before the handler that owns the signal gets it.
pub struct ThreadWatch(());

/// `None` when a watch is on already, or there is no log to write to.
pub fn watch_this_thread() -> Option<ThreadWatch> {
    if LOG_FD.load(Ordering::Relaxed) < 0 || WATCH.busy.swap(true, Ordering::AcqRel) {
        return None;
    }
    note_images();
    // SAFETY: the calling thread's handle.
    WATCH
        .thread
        .store(unsafe { libc::pthread_self() } as usize, Ordering::Release);
    for (i, s) in SIGS.into_iter().enumerate() {
        let Some(old) = current(s) else { continue };
        if [libc::SIG_DFL, libc::SIG_IGN, ours()].contains(&old.sa_sigaction) {
            continue; // nobody's (`install_signal_logger` has it, or wants none), or ours already
        }
        // SAFETY: `on` is false: no handler reads the cell.
        unsafe { *WATCH.owner[i].0.get() = old };
        WATCH.on[i].store(true, Ordering::Release);
        // SAFETY: registers an SA_SIGINFO handler of that shape.
        unsafe { libc::sigaction(s, &action(), std::ptr::null_mut()) };
    }
    Some(ThreadWatch(()))
}

impl Drop for ThreadWatch {
    fn drop(&mut self) {
        for (i, s) in SIGS.into_iter().enumerate() {
            if !WATCH.on[i].load(Ordering::Acquire) {
                continue;
            }
            // what was loaded may have taken the signal for itself: then it keeps it
            if current(s).is_some_and(|c| c.sa_sigaction == ours()) {
                // SAFETY: puts back the owner's action.
                unsafe { libc::sigaction(s, WATCH.owner[i].0.get(), std::ptr::null_mut()) };
            }
            WATCH.on[i].store(false, Ordering::Release);
        }
        WATCH.said.store(false, Ordering::Release);
        WATCH.busy.store(false, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fault inside dyld is the one this is for: dyld is not in its own list of images.
    #[cfg(all(target_vendor = "apple", target_arch = "aarch64"))]
    #[test]
    fn dyld_and_an_image_nobody_lists_have_a_place() {
        let all = apple::images();
        let dyld = all.iter().find(|i| &i.name[..i.len] == b"dyld").unwrap();
        assert!(dyld.end - dyld.start > 0x10000);
        assert_eq!(
            unlisted_header(dyld.start + 0x4567),
            Some(dyld.start),
            "found from inside, without the table"
        );
        assert_eq!(unlisted_header(0x10), None, "nothing is mapped there");
        note_images();
        let mut l = Line::new();
        l.place(dyld.start + 0x4567)
            .text(b" ")
            .place(names as fn() as usize)
            .text(b" ")
            .place(0x10);
        let t = std::str::from_utf8(&l.b[..l.n]).unwrap();
        let p: Vec<&str> = t.split(' ').collect();
        assert_eq!((p[0], p[2]), ("dyld+0x4567", "0x10"), "{t}");
        assert!(
            p[1].starts_with("ibuilder_pipeline-") && p[1].contains("+0x"),
            "{t}"
        );
    }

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
        let ours = ours();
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
