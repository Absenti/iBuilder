//! The addresses the game's framework holds and does not use, given back to the system before the guest's block is taken.
//!
//! The framework is one Mach-O image with a hole in it: the host's `__DATA` is linked at 0x30000000 (`ibuilder_macho::assemble`), so that any game's code and data fit before it, and dyld reserves
//! the whole range, about 0.8 GB, whatever the game needs of it. On a device with the memory entitlements nobody notices. In LiveContainer the app has about 7 GB of free addresses in all, of which
//! a game's block takes 4 to 5 and Metal wants the rest: the 0.3 to 0.6 GB the image leaves empty are worth having.
//!
//! Only the space between the segments goes, never a segment, not even one of a collection's other programs, which this process never reads: dyld keeps every segment of a loaded image in its
//! tables, and answers `dladdr` and `_dyld_find_unwind_sections` from them. A library loaded later at such an address (the shader translator, opened while a game runs) would be taken for
//! the framework, and its exceptions unwound with the framework's tables (checked on macOS 27, 2026-12-22). No table names the space between two segments.

use std::ffi::c_void;

/// `[start, end)`, from the image's header.
type Range = (u64, u64);

/// Only whole pieces of at least this size are worth a call.
const LEAST: u64 = 0x10_0000;
const LC_SEGMENT_64: u32 = 0x19;
const MH_MAGIC_64: u32 = 0xfeed_facf;

/// The segments of a Mach-O image in memory, `(name, vmaddr, vmsize)`, from its header and load commands.
fn segments(head: &[u8]) -> Vec<(String, u64, u64)> {
    let u32_at = |o: usize| {
        head.get(o..o + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    let u64_at = |o: usize| Some(u64::from(u32_at(o)?) | u64::from(u32_at(o + 4)?) << 32);
    let mut v = Vec::new();
    if u32_at(0) != Some(MH_MAGIC_64) {
        return v;
    }
    let mut at = 32usize;
    for _ in 0..u32_at(16).unwrap_or(0) {
        let (Some(cmd), Some(size)) = (u32_at(at), u32_at(at + 4)) else {
            break;
        };
        if cmd == LC_SEGMENT_64
            && let (Some(name), Some(addr), Some(len)) =
                (head.get(at + 8..at + 24), u64_at(at + 24), u64_at(at + 32))
        {
            let n = name.iter().position(|b| *b == 0).unwrap_or(16);
            v.push((String::from_utf8_lossy(&name[..n]).into_owned(), addr, len));
        }
        if size < 8 {
            break;
        }
        at += size as usize;
    }
    v
}

/// What can go: the space between two segments.
fn unused(segments: &[(String, u64, u64)]) -> Vec<Range> {
    let mut kept: Vec<Range> = segments
        .iter()
        .filter(|(_, _, len)| *len > 0)
        .map(|&(_, at, len)| (at, at.saturating_add(len)))
        .collect();
    kept.sort_unstable();
    let mut gaps = Vec::new();
    let mut end = kept.first().map_or(0, |k| k.0);
    for (at, to) in kept {
        if at > end && at - end >= LEAST {
            gaps.push((end, at));
        }
        end = end.max(to);
    }
    gaps
}

/// Give back the addresses the image at `header` (its Mach-O header, in memory) holds between its segments. Returns the bytes given back.
///
/// # Safety
///
/// `header` is the header of an image dyld loaded in this process, whose vmaddr 0 it is.
pub unsafe fn release_unused(header: *const c_void) -> u64 {
    // SAFETY: the header is mapped: its first word says what it is before the rest is believed.
    if header.is_null() || unsafe { header.cast::<u32>().read_unaligned() } != MH_MAGIC_64 {
        return 0;
    }
    // SAFETY: the header is mapped; `sizeofcmds` (offset 20) says how many bytes of load commands follow its 32.
    let head = unsafe {
        let size = std::ptr::read_unaligned(header.cast::<u8>().add(20).cast::<u32>()) as usize;
        std::slice::from_raw_parts(header.cast::<u8>(), 32 + size)
    };
    let segments = segments(head);
    if segments.first().is_none_or(|s| s.1 != 0) {
        return 0; // not linked at 0: the offsets below would not be from the header
    }
    let mut freed = 0;
    let free = super::vm::free_ranges();
    for (from, to) in unused(&segments) {
        // Only what dyld still holds, all of it: a range someone gave back already may hold another's memory in part, and iOS can end an app that unmaps what is not mapped.
        let (at, end) = (header as u64 + from, header as u64 + to);
        if free.iter().any(|&(a, n)| a < end && a + n > at) {
            continue;
        }
        // SAFETY: whole pages of the image's own range (segments are page aligned) that hold no segment: dyld reserved them with the image and never reads them.
        let r = unsafe {
            libc::munmap(
                header.cast::<u8>().add(from as usize) as *mut c_void,
                (to - from) as usize,
            )
        };
        if r == 0 {
            freed += to - from;
        }
    }
    freed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seg(name: &str, at: u64, len: u64) -> (String, u64, u64) {
        (name.into(), at, len)
    }

    #[test]
    fn a_game_of_one_program_gives_back_the_space_before_the_hosts_data() {
        let s = [
            seg("__TEXT", 0, 0x4b0_0000),
            seg("__DMmainW", 0x4b0_0000, 0x200_0000),
            seg("__DMsdkW", 0x6b0_0000, 0x80_0000),
            seg("__DATA_CONST", 0x2ff8_0000, 0x3_4000),
            seg("__DATA", 0x3000_0000, 0x2a6_8000),
            seg("__LINKEDIT", 0x32a6_8000, 0x33_4000),
        ];
        assert_eq!(unused(&s), [(0x730_0000, 0x2ff8_0000)]);
        // 0x4c000 bytes between __DATA_CONST and __DATA are not worth a call
        assert_eq!(unused(&s[3..]), []);
        assert_eq!(unused(&[]), []);
    }

    #[test]
    fn a_collection_keeps_the_segments_of_the_programs_that_do_not_run() {
        let s = [
            seg("__TEXT", 0, 0xb00_0000),
            seg("__DMp0mainW", 0xb00_0000, 0x100_0000),
            seg("__DMp3mainW", 0xf00_0000, 0x16de_4000),
            seg("__DMp1mainW", 0xc00_0000, 0x300_0000),
            seg("__DATA_CONST", 0x2ff8_0000, 0x8_0000),
            seg("__DATA", 0x3000_0000, 0x2a6_8000),
            seg("__LINKEDIT", 0x3411_0000, 0x155_0000),
        ];
        assert_eq!(
            unused(&s),
            [(0x25de_4000, 0x2ff8_0000), (0x32a6_8000, 0x3411_0000)]
        );
    }

    /// The real thing: a library linked like the framework (clang, `-segaddr __DATA 0x30000000`), its hole given back, and it still works.
    #[test]
    #[cfg(target_os = "macos")]
    fn the_hole_of_a_loaded_image_goes_and_the_image_still_works() {
        let d = crate::testutil::TempDir::new("imagegap");
        let (src, lib) = (d.join("l.c"), d.join("l.dylib"));
        crate::testutil::write(&src, "int kept = 41; int answer(void) { return ++kept; }\n");
        let ok = std::process::Command::new("/usr/bin/clang")
            .args(["-dynamiclib", "-o"])
            .arg(&lib)
            .arg(&src)
            .args(["-Wl,-segaddr,__DATA,0x30000000"])
            .status()
            .is_ok_and(|s| s.success());
        if !ok {
            eprintln!("no clang here: not tested");
            return;
        }
        let c = std::ffi::CString::new(lib.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: a library made above, loaded and called with its own signature.
        unsafe {
            let h = libc::dlopen(c.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
            assert!(!h.is_null());
            let f = libc::dlsym(h, c"answer".as_ptr());
            let mut info: libc::Dl_info = std::mem::zeroed();
            assert_ne!(libc::dladdr(f, &mut info), 0);
            let f: extern "C" fn() -> i32 = std::mem::transmute(f);
            let freed = release_unused(info.dli_fbase);
            assert!(freed > 0x2f00_0000, "{freed:#x}");
            assert_eq!(release_unused(info.dli_fbase), 0, "a second time: nothing");
            assert_eq!((f(), f()), (42, 43));
            assert_eq!(release_unused(std::ptr::null()), 0);
        }
    }
}
