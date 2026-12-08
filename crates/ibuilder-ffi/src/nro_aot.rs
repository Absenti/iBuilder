//! Ahead-of-time `.nro` dylib resolver and loader for `hyper_fs_ops_t.ro_load_aot_nro_dylib`.
//!
//! When a Switch game dynamically loads an `.nro` module (`NRO0`), `ro_load_aot_nro_dylib`
//! receives its SHA-256 digest and looks for `<bundle>/Frameworks/nro_<sha256>.dylib`: inside the
//! signed app bundle only. If present, it `dlopen`s it once and caches the handle; otherwise it
//! returns `None` (`false` across the FFI seam).
//!
//! Never Documents: the Files app (and any file import) can write there, so a dylib dropped in
//! `Documents/aot-nro/` would be arbitrary native code run in the app's process. A dylib in the
//! bundle is covered by the app's code signature.

use std::collections::HashMap;
use std::ffi::{CString, c_void};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

static BUNDLE_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);
static HANDLES: Mutex<Option<HashMap<[u8; 32], usize>>> = Mutex::new(None);

/// Registers `<bundle>/Frameworks` as the AOT `.nro` dylib search root (`None`: no AOT dylibs).
pub fn set_bundle_dir(bundle: Option<&Path>) {
    let mut dir = BUNDLE_DIR.lock().unwrap_or_else(|p| p.into_inner());
    *dir = bundle.map(|b| b.join("Frameworks"));
}

pub fn sha256_hex(sha256: &[u8; 32]) -> String {
    let mut s = String::with_capacity(64);
    for b in sha256 {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

/// Resolves the bundled `.dylib` for an `.nro` SHA-256 digest, if one exists: a regular file in
/// `<bundle>/Frameworks` (a symlink that leaves that folder is refused).
pub fn resolve_path(sha256: &[u8; 32]) -> Option<PathBuf> {
    let dir = BUNDLE_DIR
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone()?;
    let p = dir.join(format!("nro_{}.dylib", sha256_hex(sha256)));
    let (real, real_dir) = (
        std::fs::canonicalize(&p).ok()?,
        std::fs::canonicalize(&dir).ok()?,
    );
    (real.starts_with(&real_dir) && real.is_file()).then_some(real)
}

/// Opens the AOT `.dylib` matching `sha256` with `RTLD_NOW | RTLD_LOCAL` and caches the handle.
pub fn load(sha256: &[u8; 32]) -> Option<*mut c_void> {
    {
        let map = HANDLES.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(&addr) = map.as_ref().and_then(|m| m.get(sha256)) {
            return Some(addr as *mut c_void);
        }
    }
    let path = resolve_path(sha256)?;
    let c_path = CString::new(path.to_string_lossy().as_bytes()).ok()?;
    // SAFETY: `c_path` is NUL-terminated and names a file inside the signed app bundle.
    let h = unsafe { libc::dlopen(c_path.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
    if h.is_null() {
        return None;
    }
    let mut map = HANDLES.lock().unwrap_or_else(|p| p.into_inner());
    map.get_or_insert_with(HashMap::new)
        .insert(*sha256, h as usize);
    Some(h)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_bundle_is_searched_never_documents() {
        let dir = std::env::temp_dir().join(format!("ib-nro-aot-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (docs, bundle) = (dir.join("Documents"), dir.join("App.app"));
        let (aot, fw) = (docs.join("aot-nro"), bundle.join("Frameworks"));
        std::fs::create_dir_all(&aot).unwrap();
        std::fs::create_dir_all(&fw).unwrap();
        let digest = [0xABu8; 32];
        let hex = sha256_hex(&digest);

        set_bundle_dir(Some(&bundle));
        assert!(resolve_path(&digest).is_none());
        assert!(load(&digest).is_none());

        // a dylib a user (or a file import) dropped into Documents is never a candidate
        std::fs::write(aot.join(format!("{hex}.dylib")), b"planted").unwrap();
        std::fs::write(docs.join(format!("nro_{hex}.dylib")), b"planted").unwrap();
        assert!(resolve_path(&digest).is_none());

        // nor a symlink in the bundle that points out of it
        #[cfg(unix)]
        {
            let link = fw.join(format!("nro_{hex}.dylib"));
            std::os::unix::fs::symlink(aot.join(format!("{hex}.dylib")), &link).unwrap();
            assert!(resolve_path(&digest).is_none());
            std::fs::remove_file(&link).unwrap();
        }

        let expected = fw.join(format!("nro_{hex}.dylib"));
        std::fs::write(&expected, b"not-a-macho").unwrap();
        assert_eq!(
            resolve_path(&digest),
            Some(std::fs::canonicalize(&expected).unwrap())
        );
        // Invalid Mach-O returns None safely rather than panicking.
        assert!(load(&digest).is_none());

        set_bundle_dir(None);
        assert!(resolve_path(&digest).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
