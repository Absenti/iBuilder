//! In-process Oodle decoder session via `dlopen` of the signed `DmGameProbe.framework` (iOS / Simulator).
//!
//! Calls `dm_oodle_open`, `dm_oodle_decode`, `dm_oodle_close` exported by `engine-patches-next/0557-host-oodle-inprocess-api.patch`.
//! No processes are spawned (`ibuilder-pipeline` invariant).
//!
//! When another build of the framework is already loaded at its path in this process (a game played before this build, or the decoder of an earlier Oodle game), dyld would
//! return that image: the decoder is then loaded from a copy of the framework at a path of its own (`<Documents>/.oodle-load/<digest>/`), so the build goes on without
//! reopening the app. Only the boot of the game still needs a new process (`sys::fwload`, `ibuilder_boot_refused_reload`).

use crate::adapters::{OodleDecodeFn, OodleProvider, OodleSession};
use crate::error::{PipelineError, Result};
use crate::log::Log;
use sha2::{Digest, Sha256};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// iOS dyld never unloads Objective-C frameworks on `dlclose`, so a second `dlopen` of a different
/// game's binary at the same path would silently execute the first game's cached image. Track every
/// `(canonical_path, len, sha256)` loaded in this session (both the original framework path and any
/// `.oodle-load/<digest>` copies) and refuse a mismatched reload at any already-loaded path.
static LOADED_OODLE_FW: Mutex<Vec<(PathBuf, u64, [u8; 32])>> = Mutex::new(Vec::new());

fn framework_digest(framework: &Path) -> Result<(PathBuf, u64, [u8; 32])> {
    use std::io::Read;
    let canon = std::fs::canonicalize(framework).unwrap_or_else(|_| framework.to_path_buf());
    let mut f = std::fs::File::open(framework).map_err(|e| {
        PipelineError::failed(format!("Oodle: cannot read {}: {e}", framework.display()))
    })?;
    let mut h = Sha256::new();
    let mut buf = [0u8; 64 << 10];
    let mut total = 0u64;
    loop {
        let n = f.read(&mut buf).map_err(|e| {
            PipelineError::failed(format!("Oodle: cannot read {}: {e}", framework.display()))
        })?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        total += n as u64;
    }
    let digest: [u8; 32] = h.finalize().into();
    Ok((canon, total, digest))
}

fn check_framework_slot(
    slots: &[(PathBuf, u64, [u8; 32])],
    id: &(PathBuf, u64, [u8; 32]),
) -> Result<()> {
    if let Some(prev) = slots.iter().find(|prev| prev.0 == id.0)
        && (prev.1 != id.1 || prev.2 != id.2)
    {
        return Err(PipelineError::failed(
            "Oodle: another game's framework is already loaded in this app session — restart the app before building a second Oodle game",
        ));
    }
    Ok(())
}

fn record_framework_slot(slots: &mut Vec<(PathBuf, u64, [u8; 32])>, id: (PathBuf, u64, [u8; 32])) {
    if !slots.iter().any(|prev| prev.0 == id.0) {
        slots.push(id);
    }
}

/// The folder, next to `DmGameProbe.framework`, that holds the copy the decoder loads when the framework's own path is taken (`load_copy`).
pub const OODLE_COPY_DIR: &str = ".oodle-load";

/// Why a `dlopen` of `id`'s path would not run this file (another image at this path in the process), `None` when it would.
fn loaded_elsewhere(
    id: &(PathBuf, u64, [u8; 32]),
    shared: Option<&super::fwload::FwId>,
) -> Option<String> {
    {
        let guard = LOADED_OODLE_FW.lock().unwrap_or_else(|e| e.into_inner());
        if let Err(e) = check_framework_slot(&guard, id) {
            return Some(e.to_string());
        }
    }
    shared
        .and_then(|s| super::fwload::check(s).err())
        .map(|e| format!("Oodle: {e}"))
}

fn copy_tree(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        let ty = entry.file_type()?;
        if ty.is_symlink() {
            std::os::unix::fs::symlink(std::fs::read_link(&from)?, &to)?;
        } else if ty.is_dir() {
            copy_tree(&from, &to)?;
        } else {
            // a clone on APFS: no space taken until the original is rewritten
            std::fs::copy(&from, &to)?;
        }
    }
    Ok(())
}

/// The folder of copies for `framework` (`<Documents>/DmGameProbe.framework/DmGameProbe` -> `<Documents>/.oodle-load`).
fn copy_root(framework: &Path) -> Option<PathBuf> {
    Some(framework.parent()?.parent()?.join(OODLE_COPY_DIR))
}

/// Removes any `.oodle-load/<entry>` child not currently loaded by dyld in this process (except `keep_name`, if any),
/// and removes `.oodle-load` itself when empty. Safe to call on every build (including non-Oodle builds) so diverged
/// APFS clones from earlier sessions do not stay on disk indefinitely.
fn prune_unused_in_root(root: &Path, keep_name: Option<&str>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    let mut kept_any = false;
    for entry in entries.flatten() {
        let name = entry.file_name();
        if let Some(keep) = keep_name
            && name == keep
        {
            kept_any = true;
            continue;
        }
        let path = entry.path();
        if super::fwload::is_loaded_under(&path) {
            kept_any = true;
            continue;
        }
        let removed = if path.is_dir() {
            std::fs::remove_dir_all(&path).is_ok()
        } else {
            std::fs::remove_file(&path).is_ok()
        };
        if !removed {
            kept_any = true;
        }
    }
    if !kept_any {
        let _ = std::fs::remove_dir(root);
    }
}

/// Prunes stale copies in `<Documents>/.oodle-load` left by earlier sessions while keeping any copy mapped in this process.
pub(crate) fn prune_unused_copies(framework: &Path) {
    if let Some(root) = copy_root(framework) {
        prune_unused_in_root(&root, None);
    }
}

/// Copies the framework bundle holding `framework` to `<Documents>/.oodle-load/<digest>/` and returns the copy's binary.
/// Reuses an existing copy at that path when its length and SHA-256 already match (e.g. a second build/open of the same game
/// in the same session), prunes stale copies from earlier sessions without unlinking copies mapped in this process, and stages
/// new copies via a temporary directory renamed into place.
pub fn load_copy(framework: &Path, digest: &[u8; 32]) -> std::io::Result<PathBuf> {
    use std::io::{Error, ErrorKind};
    let bundle = framework
        .parent()
        .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "the framework has no bundle"))?;
    let root = copy_root(framework)
        .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "the framework has no folder"))?;
    let (Some(bundle_name), Some(bin_name)) = (bundle.file_name(), framework.file_name()) else {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "the framework path has no name",
        ));
    };
    let src_len = std::fs::metadata(framework)?.len();
    let hex: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
    let dest_dir = root.join(&hex);
    let dest_bundle = dest_dir.join(bundle_name);
    let dest_bin = dest_bundle.join(bin_name);
    if let Ok(m) = std::fs::metadata(&dest_bin)
        && m.len() == src_len
        && super::fwload::sha256_file(&dest_bin).as_ref() == Some(digest)
    {
        prune_unused_in_root(&root, Some(&hex));
        return Ok(dest_bin);
    }
    prune_unused_in_root(&root, None);
    std::fs::create_dir_all(&root)?;
    let tmp_dir = root.join(format!(".tmp-{}-{hex}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp_dir);
    let tmp_bundle = tmp_dir.join(bundle_name);
    if let Err(e) = copy_tree(bundle, &tmp_bundle) {
        let _ = std::fs::remove_dir_all(&tmp_dir);
        return Err(e);
    }
    if dest_dir.exists() && !super::fwload::is_loaded_under(&dest_dir) {
        let _ = std::fs::remove_dir_all(&dest_dir);
    }
    if let Err(e) = std::fs::rename(&tmp_dir, &dest_dir) {
        let _ = std::fs::remove_dir_all(&tmp_dir);
        return Err(e);
    }
    Ok(dest_bin)
}

/// The most one Oodle block may decode to: 1 GiB, as `ibuilder_shadersplit::inflate::MAX_DECODED`.
const MAX_OODLE_DECODED: usize = 1 << 30;

type OpenFn = unsafe extern "C" fn(*const c_char, *const c_char, *mut c_char, usize) -> c_int;
type DecodeFn = unsafe extern "C" fn(*const c_void, i64, *mut c_void, i64, c_int) -> i64;
type CloseFn = unsafe extern "C" fn();

pub struct InProcessOodleProvider;

struct SessionInner {
    handle: *mut c_void,
    decode_fn: DecodeFn,
    close_fn: CloseFn,
}

// SAFETY: `handle`, `decode_fn`, and `close_fn` are process-wide C symbols inside the loaded framework;
// `dm_oodle_decode` and `dm_oodle_close` are internally mutex-protected in `hle_oodle.c`.
unsafe impl Send for SessionInner {}
unsafe impl Sync for SessionInner {}

impl Drop for SessionInner {
    fn drop(&mut self) {
        // SAFETY: `close_fn` was resolved from `self.handle` before returning the session.
        unsafe {
            (self.close_fn)();
            if !self.handle.is_null() {
                libc::dlclose(self.handle);
                self.handle = std::ptr::null_mut();
            }
        }
    }
}

struct InProcessSession {
    inner: Arc<SessionInner>,
}

impl OodleSession for InProcessSession {
    fn decode_fn(&self) -> OodleDecodeFn {
        // Keep `SessionInner` alive until every returned closure is dropped so `dm_oodle_close`
        // and `dlclose` cannot run while a decode closure is still reachable.
        let inner = Arc::clone(&self.inner);
        Arc::new(move |comp: &[u8], raw_len: usize, legacy_lzna: bool| {
            // the decoded size is a word of the game's archive: a damaged one is refused before it is reserved (iOS ends the process on a
            // reservation of gigabytes), at the cap the splitter's own decoders keep (ibuilder_shadersplit::inflate::MAX_DECODED)
            if raw_len > MAX_OODLE_DECODED {
                return Err(format!(
                    "dm_oodle_decode({} -> {raw_len}): the decoded size passes {} MiB, the most one block may take",
                    comp.len(),
                    MAX_OODLE_DECODED >> 20
                ));
            }
            let mut out = vec![0u8; raw_len];
            let comp_ptr = if comp.is_empty() {
                std::ptr::null()
            } else {
                comp.as_ptr() as *const c_void
            };
            let out_ptr = if out.is_empty() {
                std::ptr::null_mut()
            } else {
                out.as_mut_ptr() as *mut c_void
            };
            // SAFETY: `comp_ptr` is valid for `comp.len()` bytes, `out_ptr` is valid for `raw_len` bytes,
            // and `inner` keeps the session open and the dylib loaded for the lifetime of this closure.
            let got = unsafe {
                (inner.decode_fn)(
                    comp_ptr,
                    comp.len() as i64,
                    out_ptr,
                    raw_len as i64,
                    if legacy_lzna { 1 } else { 0 },
                )
            };
            if got != raw_len as i64 {
                return Err(format!(
                    "dm_oodle_decode({} -> {raw_len}) returned {got}",
                    comp.len()
                ));
            }
            Ok(out)
        })
    }
}

impl OodleProvider for InProcessOodleProvider {
    fn needs_framework(&self) -> bool {
        true
    }

    fn open(
        &self,
        framework: &Path,
        flat_dir: &Path,
        modules: &str,
        log: &dyn Log,
    ) -> Result<Box<dyn OodleSession>> {
        let flat_c = CString::new(flat_dir.as_os_str().as_encoded_bytes())
            .map_err(|_| PipelineError::failed("Oodle: invalid flat_dir path"))?;
        let mods_c = CString::new(modules)
            .map_err(|_| PipelineError::failed("Oodle: invalid modules string"))?;

        let fw_id = framework_digest(framework)?;
        // the boot's image too (sys::fwload): a game booted in this session from another build of this framework is what a dlopen would return
        let shared = super::fwload::identify(framework, Some(fw_id.2));
        let (load_path, fw_id, shared) = match loaded_elsewhere(&fw_id, shared.as_ref()) {
            None => {
                // nothing else at this path: prune stale copies an earlier session left behind (never unlinking anything mapped in this process)
                prune_unused_copies(framework);
                (framework.to_path_buf(), fw_id, shared)
            }
            Some(why) => {
                let copy = load_copy(framework, &fw_id.2).map_err(|e| {
                    PipelineError::failed(format!(
                        "{why} (a copy of the framework to load the decoder from could not be made: {e})"
                    ))
                })?;
                let canon = std::fs::canonicalize(&copy).unwrap_or_else(|_| copy.clone());
                let len = std::fs::metadata(&copy).map(|m| m.len()).unwrap_or(0);
                if len != fw_id.1 {
                    return Err(PipelineError::failed(format!(
                        "{why} (the copy at {} has {len} bytes, not {})",
                        copy.display(),
                        fw_id.1
                    )));
                }
                let copy_id = (canon, len, fw_id.2);
                let copy_shared = super::fwload::identify(&copy, Some(fw_id.2));
                if let Some(e) = loaded_elsewhere(&copy_id, copy_shared.as_ref()) {
                    return Err(PipelineError::failed(e));
                }
                log.line(&format!(
                    "stage 3 shaders: another build of the framework is loaded in this app session: the game's Oodle decoder is loaded from a copy ({}); playing this game will need the app reopened",
                    copy.display()
                ));
                (copy, copy_id, copy_shared)
            }
        };
        let fw_c = CString::new(load_path.as_os_str().as_encoded_bytes())
            .map_err(|_| PipelineError::failed("Oodle: invalid framework path"))?;

        // SAFETY: `fw_c` is NUL-terminated; `RTLD_LOCAL` avoids polluting global symbol lookup.
        let handle = unsafe { libc::dlopen(fw_c.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if handle.is_null() {
            // SAFETY: `dlerror` returns a static or thread-local C string describing the dlopen failure.
            let msg = unsafe {
                let p = libc::dlerror();
                if p.is_null() {
                    "unknown dlopen error".to_string()
                } else {
                    CStr::from_ptr(p).to_string_lossy().into_owned()
                }
            };
            log.line(&format!("stage 3 shaders: dlopen detail: {msg}"));
            let reason = super::fwload::dlopen_failure_reason_with_cert(
                &msg,
                super::boot::has_signing_cert(),
            );
            return Err(PipelineError::failed(format!("Oodle: {reason}")));
        }
        // The image is in the process from here on, whatever fails next: `dlclose` does not unload it (dyld keeps a framework), so a later `dlopen` of this path returns it. It is
        // recorded now, not after `dm_oodle_open`: a missing symbol or a refused open used to leave it unrecorded, and a framework rebuilt at the same path then passed `check` and ran
        // this image's code.
        if let Ok(mut guard) = LOADED_OODLE_FW.lock() {
            record_framework_slot(&mut guard, fw_id);
        }
        if let Some(id) = shared {
            super::fwload::record(id);
        }

        let sym = |name: &str| -> Result<*mut c_void> {
            let c = CString::new(name).unwrap();
            // SAFETY: `handle` is a valid open dlopen handle.
            let p = unsafe { libc::dlsym(handle, c.as_ptr()) };
            if p.is_null() {
                return Err(PipelineError::failed(format!(
                    "Oodle: host framework lacks {name} (rebuild host-prebuilt with patch 0557)"
                )));
            }
            Ok(p)
        };

        let open_ptr = match sym("dm_oodle_open") {
            Ok(p) => p,
            Err(e) => {
                // SAFETY: closing `handle` on error.
                unsafe { libc::dlclose(handle) };
                return Err(e);
            }
        };
        let decode_ptr = match sym("dm_oodle_decode") {
            Ok(p) => p,
            Err(e) => {
                // SAFETY: closing `handle` on error.
                unsafe { libc::dlclose(handle) };
                return Err(e);
            }
        };
        let close_ptr = match sym("dm_oodle_close") {
            Ok(p) => p,
            Err(e) => {
                // SAFETY: closing `handle` on error.
                unsafe { libc::dlclose(handle) };
                return Err(e);
            }
        };

        // SAFETY: symbol signatures match `hle_oodle.c` exports.
        let (open_fn, decode_fn, close_fn): (OpenFn, DecodeFn, CloseFn) = unsafe {
            (
                std::mem::transmute::<*mut libc::c_void, OpenFn>(open_ptr),
                std::mem::transmute::<*mut libc::c_void, DecodeFn>(decode_ptr),
                std::mem::transmute::<*mut libc::c_void, CloseFn>(close_ptr),
            )
        };

        let mut err_buf = [0u8; 512];
        // SAFETY: `flat_c`, `mods_c`, and `err_buf` are valid for the duration of `dm_oodle_open`.
        let rc = unsafe {
            open_fn(
                flat_c.as_ptr(),
                mods_c.as_ptr(),
                err_buf.as_mut_ptr() as *mut c_char,
                err_buf.len(),
            )
        };
        if rc != 0 {
            let end = err_buf
                .iter()
                .position(|&b| b == 0)
                .unwrap_or(err_buf.len());
            let err = String::from_utf8_lossy(&err_buf[..end]).into_owned();
            // SAFETY: clean close of `handle` after failed open.
            unsafe { libc::dlclose(handle) };
            return Err(PipelineError::failed(format!(
                "Oodle: dm_oodle_open failed ({rc}): {err}"
            )));
        }

        log.line("stage 3 shaders: in-process Oodle decoder opened from signed framework");
        Ok(Box::new(InProcessSession {
            inner: Arc::new(SessionInner {
                handle,
                decode_fn,
                close_fn,
            }),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static FAKE_DECODE_CALLS: std::sync::atomic::AtomicUsize =
        std::sync::atomic::AtomicUsize::new(0);
    unsafe extern "C" fn fake_decode(
        _: *const c_void,
        _: i64,
        _: *mut c_void,
        raw: i64,
        _: c_int,
    ) -> i64 {
        FAKE_DECODE_CALLS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        raw
    }
    /// A damaged archive word asking for gigabytes is refused before anything is reserved; a size under the cap is decoded.
    #[test]
    fn a_decoded_size_past_the_cap_is_refused_before_it_is_reserved() {
        static CAP_DECODE_CALLS: std::sync::atomic::AtomicUsize =
            std::sync::atomic::AtomicUsize::new(0);
        unsafe extern "C" fn cap_decode(
            _: *const libc::c_void,
            _: i64,
            _: *mut libc::c_void,
            dst_len: i64,
            _: i32,
        ) -> i64 {
            CAP_DECODE_CALLS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            dst_len
        }
        unsafe extern "C" fn cap_close() {}
        let s = InProcessSession {
            inner: Arc::new(SessionInner {
                handle: std::ptr::null_mut(),
                decode_fn: cap_decode,
                close_fn: cap_close,
            }),
        };
        let dec = s.decode_fn();
        let err = dec(&[1, 2, 3], MAX_OODLE_DECODED + 1, false).unwrap_err();
        assert!(err.contains("passes 1024 MiB"), "{err}");
        assert_eq!(
            CAP_DECODE_CALLS.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "the decoder is not called"
        );
        assert_eq!(dec(&[1, 2, 3], 16, false).unwrap().len(), 16);
    }

    #[test]
    fn decode_closure_keeps_session_open_after_session_drop() {
        static DROP_CLOSE_CALLS: std::sync::atomic::AtomicUsize =
            std::sync::atomic::AtomicUsize::new(0);
        unsafe extern "C" fn drop_close() {
            DROP_CLOSE_CALLS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        let s = InProcessSession {
            inner: Arc::new(SessionInner {
                handle: std::ptr::null_mut(),
                decode_fn: fake_decode,
                close_fn: drop_close,
            }),
        };
        let dec = s.decode_fn();
        drop(s);
        assert_eq!(
            DROP_CLOSE_CALLS.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "close_fn must not run while a decode closure is still alive"
        );
        assert_eq!(dec(&[1, 2, 3], 8, false).unwrap().len(), 8);
        drop(dec);
        assert_eq!(
            DROP_CLOSE_CALLS.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "close_fn must run once the last decode closure drops"
        );
    }

    #[test]
    fn framework_slot_allows_same_binary_and_refuses_different_binary_at_same_path() {
        let p = PathBuf::from("/tmp/DmGameProbe.framework/DmGameProbe");
        let p_copy =
            PathBuf::from("/tmp/.oodle-load/0202020202020202/DmGameProbe.framework/DmGameProbe");
        let a = (p.clone(), 128, [1u8; 32]);
        let b = (p, 128, [2u8; 32]);
        let b_copy = (p_copy, 128, [2u8; 32]);
        let mut slots = Vec::new();
        record_framework_slot(&mut slots, a.clone());
        assert!(check_framework_slot(&slots, &a).is_ok());
        let err = check_framework_slot(&slots, &b).unwrap_err();
        assert!(err.to_string().contains("already loaded"));
        // Recording a copy path must NOT overwrite or forget the original framework path's slot.
        record_framework_slot(&mut slots, b_copy.clone());
        assert!(check_framework_slot(&slots, &b_copy).is_ok());
        assert!(
            check_framework_slot(&slots, &b).is_err(),
            "original path must remain tracked after loading a copy"
        );
    }

    #[test]
    fn a_load_copy_takes_the_whole_bundle_to_a_path_of_its_own_and_drops_older_copies() {
        use std::os::unix::fs::MetadataExt;
        let _guard = super::super::fwload::test_guard();
        super::super::fwload::reset_for_tests();
        let d = crate::testutil::TempDir::new("oodle-load-copy");
        let bundle = d.path().join("DmGameProbe.framework");
        std::fs::create_dir_all(bundle.join("_CodeSignature")).unwrap();
        let fw = bundle.join("DmGameProbe");
        std::fs::write(&fw, b"build A").unwrap();
        std::fs::write(bundle.join("Info.plist"), b"plist").unwrap();
        std::fs::write(bundle.join("_CodeSignature/CodeResources"), b"res").unwrap();

        let digest_a = super::super::fwload::sha256_file(&fw).unwrap();
        let hex_a: String = digest_a[..8].iter().map(|b| format!("{b:02x}")).collect();
        let a = load_copy(&fw, &digest_a).unwrap();
        assert_eq!(
            a,
            d.path().join(format!(
                ".oodle-load/{hex_a}/DmGameProbe.framework/DmGameProbe"
            ))
        );
        assert_eq!(std::fs::read(&a).unwrap(), b"build A");
        let a_bundle = a.parent().unwrap();
        assert_eq!(
            std::fs::read(a_bundle.join("Info.plist")).unwrap(),
            b"plist"
        );
        assert_eq!(
            std::fs::read(a_bundle.join("_CodeSignature/CodeResources")).unwrap(),
            b"res"
        );

        // Re-requesting the same build reuses the existing copy in place (same inode, never unlinked).
        let ino_a = std::fs::metadata(&a).unwrap().ino();
        let a_again = load_copy(&fw, &digest_a).unwrap();
        assert_eq!(a_again, a);
        assert_eq!(std::fs::metadata(&a_again).unwrap().ino(), ino_a);

        // Simulate a stale copy from a previous session (not in fwload) + A being live-mapped in this session.
        let stale = d
            .path()
            .join(".oodle-load/1111111111111111/DmGameProbe.framework");
        std::fs::create_dir_all(&stale).unwrap();
        std::fs::write(stale.join("DmGameProbe"), b"stale").unwrap();
        super::super::fwload::record(super::super::fwload::identify(&a, Some(digest_a)).unwrap());

        std::fs::write(&fw, b"build B").unwrap();
        let digest_b = super::super::fwload::sha256_file(&fw).unwrap();
        let b = load_copy(&fw, &digest_b).unwrap();
        assert_ne!(
            a, b,
            "another build, another path: dyld cannot return A's image"
        );
        assert_eq!(std::fs::read(&b).unwrap(), b"build B");
        assert!(
            a.exists() && std::fs::metadata(&a).unwrap().ino() == ino_a,
            "a live-mapped copy from this session must not be unlinked under dyld"
        );
        assert!(
            !stale.exists(),
            "a stale copy from a previous session must be pruned"
        );
        assert_eq!(
            std::fs::read(&fw).unwrap(),
            b"build B",
            "the framework itself is untouched"
        );

        // prune_unused_copies keeps live A, removes unmapped B, and once session resets removes all of .oodle-load.
        prune_unused_copies(&fw);
        assert!(a.exists(), "live copy A stays while loaded");
        assert!(!b.exists(), "unmapped copy B is pruned");
        super::super::fwload::reset_for_tests();
        prune_unused_copies(&fw);
        assert!(
            !d.path().join(".oodle-load").exists(),
            "next session's build reclaims .oodle-load completely"
        );
    }
}
