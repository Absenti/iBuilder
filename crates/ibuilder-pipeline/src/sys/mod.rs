//! The only module of this crate with `unsafe`: thin calls into libc or the Mach kernel interface that have no safe std equivalent: `task_info` (the numbers
//! jetsam is expressed in), `os_proc_available_memory` (the ceiling iOS enforces), `vm_region_recurse_64` (the address-space census, the guest block's
//! reservation), `malloc_zone_pressure_relief`, `dlopen` / `dlsym` and the host's boot entry, `dup2` onto the guest log, the fatal-signal logger, `setenv`
//! (once, before the guest starts). Nothing here starts a process.
//!
//! Mach calls exist on `target_vendor = "apple"`; on other unixes `mem` falls back to `getrusage` and the vm functions report "unavailable".
//! `os_proc_available_memory` is looked up with `dlsym`, on iOS only: the simulator lacks the symbol and reports "no ceiling" instead of failing to link.

pub mod boot;
pub mod entitlements;
pub mod fwload;
pub mod imagegap;
pub mod mem;
pub mod oodle;
pub mod prebuild;
pub mod qos;
pub mod redirect;
pub mod signals;
pub mod vm;

pub use hc_core::util::free_bytes_important;
use std::ffi::CString;
use std::path::Path;

/// `setenv(name, value, 1)` on the real process environment.
pub fn setenv(name: &str, value: &str) {
    if let (Ok(n), Ok(v)) = (CString::new(name), CString::new(value)) {
        // SAFETY: both strings are NUL-terminated and live for the call; callers run before the guest starts (see the module docs).
        unsafe {
            libc::setenv(n.as_ptr(), v.as_ptr(), 1);
        }
    }
}

pub fn unsetenv(name: &str) {
    if let Ok(n) = CString::new(name) {
        // SAFETY: NUL-terminated string that lives for the call.
        unsafe {
            libc::unsetenv(n.as_ptr());
        }
    }
}

/// Advises the Apple kernel not to retain pages read from `file` in the unified page cache,
/// preventing multi-GB shader library reads from evicting live game RAM pages.
pub fn set_file_nocache(file: &std::fs::File) {
    #[cfg(target_vendor = "apple")]
    {
        use std::os::unix::io::AsRawFd;
        // SAFETY: `file` holds a valid open file descriptor for the duration of the call.
        unsafe {
            libc::fcntl(file.as_raw_fd(), libc::F_NOCACHE, 1);
        }
    }
    #[cfg(not(target_vendor = "apple"))]
    {
        let _ = file;
    }
}

/// `free_bytes_strict(path)`: bytes `statvfs` reports available on the volume holding `path` (`f_bavail * f_frsize`; purgeable space is NOT in it), -1 when it cannot be read.
pub fn free_bytes_strict(path: &Path) -> i64 {
    let Ok(c) = CString::new(path.as_os_str().as_encoded_bytes()) else {
        return -1;
    };
    // SAFETY: `st` is a zeroed plain-old-data struct that statvfs fills; `c` is NUL-terminated.
    unsafe {
        let mut st: libc::statvfs = std::mem::zeroed();
        if libc::statvfs(c.as_ptr(), &mut st) != 0 {
            return -1;
        }
        (st.f_bavail as u64).saturating_mul(st.f_frsize as u64) as i64
    }
}

/// `free_bytes(path)`: the space the gates count on: the "important usage" capacity where the OS has one (iOS purges on demand for it), else the `statvfs` value; -1 when neither can be read.
/// Never below the strict value.
pub fn free_bytes(path: &Path) -> i64 {
    let strict = free_bytes_strict(path);
    match free_bytes_important(path) {
        Some(i) => i.max(strict),
        None => strict,
    }
}

/// The version of the system ("26.1", "27.3.0"); `None` when it cannot be read.
pub fn os_version() -> Option<String> {
    sysctl_text("kern.osproductversion")
}

/// The device's model identifier ("iPhone16,1" on iOS, "arm64" elsewhere): `hw.machine` on iOS, `uname -m` otherwise.
pub fn machine_model() -> Option<String> {
    #[cfg(target_os = "ios")]
    {
        let mut buf = [0u8; 64];
        let mut len = buf.len();
        let name = CString::new("hw.machine").ok()?;
        // SAFETY: `buf`/`len` describe a writable buffer; sysctlbyname writes at most `len` bytes and updates `len`.
        let rc = unsafe {
            libc::sysctlbyname(
                name.as_ptr(),
                buf.as_mut_ptr() as *mut libc::c_void,
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        if rc == 0 && len > 0 {
            let s = String::from_utf8_lossy(&buf[..len])
                .trim_end_matches('\0')
                .to_string();
            if !s.is_empty() {
                return Some(s);
            }
        }
    }
    // SAFETY: `u` is a zeroed utsname that uname fills with NUL-terminated strings.
    unsafe {
        let mut u: libc::utsname = std::mem::zeroed();
        if libc::uname(&mut u) == 0 {
            let s = std::ffi::CStr::from_ptr(u.machine.as_ptr())
                .to_string_lossy()
                .into_owned();
            if !s.is_empty() {
                return Some(s);
            }
        }
    }
    None
}

/// A string `sysctlbyname` value (`kern.osversion`, `hw.machine`, ...), `None` where the name does not exist or the value is not text.
pub fn sysctl_text(name: &str) -> Option<String> {
    let cname = CString::new(name).ok()?;
    let mut len: libc::size_t = 0;
    // SAFETY: a size query (null buffer) on a NUL-terminated name.
    let rc = unsafe {
        libc::sysctlbyname(
            cname.as_ptr(),
            std::ptr::null_mut(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 || len == 0 || len > 4096 {
        return None;
    }
    let mut buf = vec![0u8; len];
    // SAFETY: `buf` is `len` writable bytes; sysctlbyname writes at most `len` of them and updates `len`.
    let rc = unsafe {
        libc::sysctlbyname(
            cname.as_ptr(),
            buf.as_mut_ptr() as *mut libc::c_void,
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 {
        return None;
    }
    buf.truncate(len);
    while buf.last() == Some(&0) {
        buf.pop();
    }
    String::from_utf8(buf).ok().filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sysctl_text_reads_a_text_value_and_refuses_a_missing_name() {
        assert!(sysctl_text("hw.machine").is_some());
        assert_eq!(sysctl_text("no.such.name.at.all"), None);
    }

    #[test]
    fn free_bytes_reads_this_volume_and_rejects_nonsense() {
        assert!(free_bytes(Path::new(".")) > 0);
        assert_eq!(free_bytes(Path::new("/no/such/place/at/all")), -1);
        assert_eq!(
            free_bytes_important(Path::new("/no/such/place/at/all")),
            None
        );
        assert_eq!(free_bytes_important(Path::new("")), None);
        assert!(free_bytes_important(Path::new(".")).is_none_or(|i| i >= 0));
        assert!(free_bytes(Path::new(".")) >= free_bytes_strict(Path::new(".")));
    }

    #[test]
    fn the_system_version_starts_with_a_number() {
        let v = os_version().unwrap();
        assert!(v.split('.').next().unwrap().parse::<u32>().is_ok(), "{v}");
    }

    #[test]
    fn machine_model_is_never_empty_here() {
        assert!(machine_model().map(|m| !m.is_empty()).unwrap_or(false));
    }
}
