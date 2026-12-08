//! The game framework images this process has `dlopen`'d, shared by the two places that load one: stage 5's boot (`boot::DlopenBoot`) and stage 3's in-process Oodle decoder
//! (`oodle::InProcessOodleProvider`).
//!
//! iOS dyld never unloads a framework, and a second `dlopen` of the same path returns the image already loaded, whatever the file holds now. Both loaders use
//! `Documents/DmGameProbe.framework/DmGameProbe`, which every build rewrites: after the Oodle decoder of game B was loaded, booting game C built since would have run B's image (and the
//! decoder of a second Oodle game, the first one's). Each loader asks [`check`] before its `dlopen` and calls [`record`] after it: a path already loaded from another file is refused,
//! with the way out (close the app and open it again). The Oodle decoder then loads a copy of the framework from a path of its own instead (`oodle::load_copy`): only the boot
//! needs the new process.
//!
//! A file is known by cheap facts (length, inode, modification time), plus its SHA-256 when the loader computed it (the Oodle decoder does): a slot's clone of the same binary has
//! another inode, and is still accepted when both sides have the same digest.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FwId {
    pub path: PathBuf,
    pub len: u64,
    pub ino: u64,
    pub mtime_ns: i128,
    pub sha256: Option<[u8; 32]>,
}

static LOADED: Mutex<Vec<FwId>> = Mutex::new(Vec::new());

/// The facts of the file at `path` (its canonical path); `None` when it cannot be read.
pub fn identify(path: &Path, sha256: Option<[u8; 32]>) -> Option<FwId> {
    use std::os::unix::fs::MetadataExt;
    let canon = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let m = std::fs::metadata(&canon).ok()?;
    Some(FwId {
        path: canon,
        len: m.len(),
        ino: m.ino(),
        mtime_ns: i128::from(m.mtime()) * 1_000_000_000 + i128::from(m.mtime_nsec()),
        sha256,
    })
}

fn same_file(a: &FwId, b: &FwId) -> bool {
    if a.len != b.len {
        return false;
    }
    match (a.sha256, b.sha256) {
        (Some(x), Some(y)) => x == y,
        _ => a.ino == b.ino && a.mtime_ns == b.mtime_ns,
    }
}

/// The SHA-256 of the file at `path` (`None` when it cannot be read).
pub fn sha256_file(path: &Path) -> Option<[u8; 32]> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let mut f = std::fs::File::open(path).ok()?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Some(h.finalize().into())
}

/// `Err(reason)` when another file at this path is already loaded in this process: a `dlopen` would run that one. When the cheap facts differ but the loaded image's digest is
/// known (the Oodle decoder computed it) and `id` has none (the boot), the file is hashed once to tell a slot's clone of the same binary (accepted) from another build.
pub fn check(id: &FwId) -> Result<(), String> {
    let prev = {
        let loaded = LOADED.lock().unwrap_or_else(|e| e.into_inner());
        loaded.iter().find(|l| l.path == id.path).cloned()
    };
    let Some(prev) = prev else { return Ok(()) };
    if same_file(&prev, id) {
        return Ok(());
    }
    if prev.len == id.len
        && prev.sha256.is_some()
        && id.sha256.is_none()
        && sha256_file(&id.path) == prev.sha256
    {
        return Ok(());
    }
    Err(format!(
        "another build of {} is already loaded in this app session (dyld would run that one, not the file there now): close the app and open it again",
        id.path.display()
    ))
}

/// The image at `id.path` is loaded now. A known path keeps its first facts (that image is what any later `dlopen` returns) and gains a digest it lacked when the file is the same.
pub fn record(id: FwId) {
    let mut loaded = LOADED.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(prev) = loaded.iter_mut().find(|l| l.path == id.path) {
        if prev.sha256.is_none()
            && id.sha256.is_some()
            && prev.ino == id.ino
            && prev.mtime_ns == id.mtime_ns
            && prev.len == id.len
        {
            prev.sha256 = id.sha256;
        }
        return;
    }
    loaded.push(id);
}

/// True when any image recorded in this process was loaded from `dir` or a path underneath it.
/// Used by `oodle::prune_unused_copies` / `oodle::load_copy` so copies still mapped by dyld in this session are never unlinked on disk.
pub fn is_loaded_under(dir: &Path) -> bool {
    let canon = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let loaded = LOADED.lock().unwrap_or_else(|e| e.into_inner());
    loaded
        .iter()
        .any(|l| l.path.starts_with(&canon) || l.path.starts_with(dir))
}

#[cfg(test)]
pub(crate) fn reset_for_tests() {
    LOADED.lock().unwrap_or_else(|e| e.into_inner()).clear();
}

/// Held by every unit test that resets or fills the process-wide record (`fwload` and `oodle` tests run on parallel threads of one binary).
#[cfg(test)]
pub(crate) fn test_guard() -> std::sync::MutexGuard<'static, ()> {
    static GUARD: Mutex<()> = Mutex::new(());
    GUARD.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(path: &str, len: u64, ino: u64, mtime_ns: i128, sha: Option<u8>) -> FwId {
        FwId {
            path: PathBuf::from(path),
            len,
            ino,
            mtime_ns,
            sha256: sha.map(|b| [b; 32]),
        }
    }

    #[test]
    fn a_rebuilt_file_at_a_loaded_path_is_refused_the_same_file_or_a_clone_of_it_is_not() {
        let _guard = test_guard();
        reset_for_tests();
        let p = "/fwload-test/DmGameProbe";
        assert!(check(&id(p, 10, 1, 5, None)).is_ok(), "nothing loaded yet");
        record(id(p, 10, 1, 5, None));
        assert!(check(&id(p, 10, 1, 5, None)).is_ok(), "the same file again");
        assert!(
            check(&id(p, 11, 2, 6, None)).is_err(),
            "a rebuild: another length"
        );
        assert!(
            check(&id(p, 10, 2, 6, None)).is_err(),
            "a rebuild of the same length, no digest to tell"
        );
        // the Oodle decoder's digest joins the facts of the same file
        record(id(p, 10, 1, 5, Some(7)));
        assert!(
            check(&id(p, 10, 2, 6, Some(7))).is_ok(),
            "a slot's clone of the same binary"
        );
        assert!(
            check(&id(p, 10, 2, 6, Some(8))).is_err(),
            "another binary of the same length"
        );
        assert!(
            check(&id("/fwload-test/other", 3, 9, 9, None)).is_ok(),
            "another path"
        );
        // the boot has no digest: a clone (another inode) of the binary the decoder loaded is hashed and accepted, another binary is refused
        let dir = std::env::temp_dir().join(format!("fwload-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("DmGameProbe");
        std::fs::write(&bin, b"same binary").unwrap();
        record(identify(&bin, sha256_file(&bin)).unwrap());
        std::fs::remove_file(&bin).unwrap();
        std::fs::write(&bin, b"same binary").unwrap();
        assert!(
            check(&identify(&bin, None).unwrap()).is_ok(),
            "a slot's clone of the same binary, boot side"
        );
        std::fs::remove_file(&bin).unwrap();
        std::fs::write(&bin, b"other build").unwrap();
        assert!(
            check(&identify(&bin, None).unwrap()).is_err(),
            "another build of the same length, boot side"
        );
        std::fs::remove_dir_all(&dir).ok();
        reset_for_tests();
    }
}
