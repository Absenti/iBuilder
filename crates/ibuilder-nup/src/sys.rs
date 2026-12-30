//! The two OS calls this crate makes beyond `std`: free space of a volume (`statvfs`, the Python's `free_bytes`) and a file's identity
//! (`romfs_image.file_identity`: inode, size, mtime and ctime in ns; not the device number, which macOS renumbers when it mounts a volume).

use std::path::Path;

/// Bytes `statvfs` reports available to this process on the volume holding `path` (None when the call fails; purgeable space is not in it). The one `unsafe` of the crate: `statvfs` on a
/// NUL-terminated path with a zeroed out-struct.
#[allow(unsafe_code)]
pub fn free_bytes_strict(path: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: `c` is a valid C string for the call's duration; `st` is plain data the call fills in
    unsafe {
        let mut st: libc::statvfs = std::mem::zeroed();
        if libc::statvfs(c.as_ptr(), &mut st) != 0 {
            return None;
        }
        Some((st.f_bavail as u64).saturating_mul(st.f_frsize as u64))
    }
}

/// The space the extraction gate counts on: on Apple targets the volume's "available capacity for important usage" (free + purgeable, what Settings shows; iOS purges on demand),
/// else (or when that call fails) the `statvfs` value. Never below the strict value.
pub fn free_bytes(path: &Path) -> Option<u64> {
    let strict = free_bytes_strict(path);
    match hc_core::util::free_bytes_important(path) {
        Some(i) => Some(strict.unwrap_or(0).max(i as u64)),
        None => strict,
    }
}

/// `[inode, size, mtime_ns, ctime_ns]` of `path`
pub fn file_identity(path: &Path) -> std::io::Result<[u64; 4]> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::metadata(path)?;
    let ns = |s: i64, n: i64| (s as i128 * 1_000_000_000 + n as i128) as u64;
    Ok([
        m.ino(),
        m.size(),
        ns(m.mtime(), m.mtime_nsec()),
        ns(m.ctime(), m.ctime_nsec()),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_bytes_is_at_least_the_strict_value_and_a_bad_path_is_none() {
        let here = Path::new(".");
        assert!(free_bytes(here).unwrap() >= free_bytes_strict(here).unwrap());
        assert_eq!(free_bytes(Path::new("/no/such/place/at/all")), None);
    }
}
