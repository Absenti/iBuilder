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

/// Classify a raw `dlerror()` message from `dlopen` of `DmGameProbe.framework` into a short,
/// actionable reason (the raw `dlerror()` is logged once separately under `dlopen detail:`).
pub fn dlopen_failure_reason(msg: &str) -> String {
    dlopen_failure_reason_with_cert(msg, None)
}

/// Same as [`dlopen_failure_reason`], with optional knowledge of whether a signing certificate
/// (`.p12`) was imported (`Some(true)`), absent (`Some(false)`), or unknown (`None`), so the
/// message distinguishes "no certificate" from "wrong certificate".
pub fn dlopen_failure_reason_with_cert(msg: &str, has_cert: Option<bool>) -> String {
    let lower = msg.to_ascii_lowercase();
    if lower.contains("different team ids") || lower.contains("team id") {
        return "iOS refused the signature of the game's framework: the imported certificate (.p12) does not match the one this app was installed with -- import the same .p12 as the app (Settings > Certificate (.p12)), reopen the app and re-sign or build again".to_string();
    }
    if lower.contains("code signature invalid") || lower.contains("not valid for use in process") {
        return match has_cert {
            Some(false) => "iOS refused the signature of the game's framework: no signing certificate (.p12) is imported in this app -- relaunch with JIT enabled, or import your .p12 (Settings > Certificate (.p12), SideStore or LiveContainer 1 tap) and re-sign or rebuild the game".to_string(),
            Some(true) => "iOS refused the signature of the game's framework: the imported certificate (.p12) does not match the one this app was installed with (or is expired / Distribution) -- import the same .p12 as the app (Settings > Certificate (.p12)), reopen the app and re-sign or build again".to_string(),
            None => "iOS refused the signature of the game's framework: either no signing certificate (.p12) is imported in this app (or this build was made with JIT and launched without JIT), or the imported .p12 does not match the one this app was installed with -- relaunch with JIT enabled, or import the right .p12 (Settings > Certificate (.p12), SideStore or LiveContainer 1 tap), reopen the app and re-sign or build again".to_string(),
        };
    }
    if is_only_no_such_file(&lower) {
        return "the game's framework is missing".to_string();
    }
    let first_line = msg.lines().next().unwrap_or("").trim();
    if first_line.is_empty() {
        return "dlopen failed".to_string();
    }
    const MAX_CHARS: usize = 600;
    let truncated: String = if first_line.chars().count() > MAX_CHARS {
        let mut s: String = first_line.chars().take(MAX_CHARS).collect();
        s.push_str("...");
        s
    } else {
        first_line.to_string()
    };
    format!("dlopen failed: {truncated}")
}

/// True when `dlerror()` reports `no such file` and no other distinct dyld failure reason
/// (dyld often appends a Cryptexes fallback path with `(no such file)` after a real error
/// such as `file system sandbox blocked mmap()`).
fn is_only_no_such_file(lower: &str) -> bool {
    if !lower.contains("no such file") {
        return false;
    }
    let Some(pos) = lower.find("tried:") else {
        return true;
    };
    let tail = &lower[pos + "tried:".len()..];
    let mut depth = 0usize;
    let mut start = None;
    let mut reasons = Vec::new();
    for (idx, ch) in tail.char_indices() {
        match ch {
            '(' => {
                if depth == 0 {
                    start = Some(idx + 1);
                }
                depth += 1;
            }
            ')' if depth > 0 => {
                depth -= 1;
                if depth == 0
                    && let Some(s) = start.take()
                {
                    reasons.push(tail[s..idx].trim());
                }
            }
            _ => {}
        }
    }
    !reasons.is_empty() && reasons.iter().all(|r| r.contains("no such file"))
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

    #[test]
    fn dlopen_failure_reason_classifies_real_log_and_cases() {
        // Exact dlerror text from user log S7cX8KWf.txt (line 1, after "Oodle: dlopen(...) failed: ")
        let real_log = "dlopen(<container>/Documents/Data/Application/DC4C448F-23C7-4C24-B5C1-4CFC4AAD8E10/Documents/DmGameProbe.framework/DmGameProbe, 0x0006): tried: '<container>/Documents/Data/Application/DC4C448F-23C7-4C24-B5C1-4CFC4AAD8E10/Documents/DmGameProbe.framework/DmGameProbe' (code signature invalid in <68B0E3CE-DC65-3477-B4F4-D463B652325E> '<container>/Documents/Data/Application/DC4C448F-23C7-4C24-B5C1-4CFC4AAD8E10/Documents/DmGameProbe.framework/DmGameProbe' (errno=1) sliceOffset=0x00000000, codeBlobOffset=0x068116E0, codeBlobSize=0x0015B000), '/private/preboot/Cryptexes/OS<container>/Documents/Data/Application/DC4C448F-23C7-4C24-B5C1-4CFC4AAD8E10/Documents/DmGameProbe.framework/DmGameProbe' (no such file), '<container>/Documents/Data/Application/DC4C448F-23C7-4C24-B5C1-4CFC4AAD8E10/Documents/DmGameProbe.framework/DmGameProbe' (code signature invalid in <68B0E3CE-DC65-3477-B4F4-D463B652325E> '<container>/Documents/Data/Application/DC4C448F-23C7-4C24-B5C1-4CFC4AAD8E10/Documents/DmGameProbe.framework/DmGameProbe' (errno=1) sliceOffset=0x00000000, codeBlobOffset=0x068116E0, codeBlobSize=0x0015B000), '<container>/Documents/Data/Application/DC4C448F-23C7-4C24-B5C1-4CFC4AAD8E10/Documents/DmGameProbe.framework/DmGameProbe' (code signature invalid in <68B0E3CE-DC65-3477-B4F4-D463B652325E> '<container>/Documents/Data/Application/DC4C448F-23C7-4C24-B5C1-4CFC4AAD8E10/Documents/DmGameProbe.framework/DmGameProbe' (errno=1) sliceOffset=0x00000000, codeBlobOffset=0x068116E0, codeBlobSize=0x0015B000), '/private/preboot/Cryptexes/OS<container>/Documents/Data/Application/DC4C448F-23C7-4C24-B5C1-4CFC4AAD8E10/Documents/DmGameProbe.framework/DmGameProbe' (no such file), '<container>/Documents/Data/Application/DC4C448F-23C7-4C24-B5C1-4CFC4AAD8E10/Documents/DmGameProbe.framework/DmGameProbe' (code signature invalid in <68B0E3CE-DC65-3477-B4F4-D463B652325E> '<container>/Documents/Data/Application/DC4C448F-23C7-4C24-B5C1-4CFC4AAD8E10/Documents/DmGameProbe.framework/DmGameProbe' (errno=1) sliceOffset=0x00000000, codeBlobOffset=0x068116E0, codeBlobSize=0x0015B000)";
        let expected_unknown = "iOS refused the signature of the game's framework: either no signing certificate (.p12) is imported in this app (or this build was made with JIT and launched without JIT), or the imported .p12 does not match the one this app was installed with -- relaunch with JIT enabled, or import the right .p12 (Settings > Certificate (.p12), SideStore or LiveContainer 1 tap), reopen the app and re-sign or build again";
        let expected_team = "iOS refused the signature of the game's framework: the imported certificate (.p12) does not match the one this app was installed with -- import the same .p12 as the app (Settings > Certificate (.p12)), reopen the app and re-sign or build again";
        let expected_no_cert = "iOS refused the signature of the game's framework: no signing certificate (.p12) is imported in this app -- relaunch with JIT enabled, or import your .p12 (Settings > Certificate (.p12), SideStore or LiveContainer 1 tap) and re-sign or rebuild the game";
        let expected_wrong_cert = "iOS refused the signature of the game's framework: the imported certificate (.p12) does not match the one this app was installed with (or is expired / Distribution) -- import the same .p12 as the app (Settings > Certificate (.p12)), reopen the app and re-sign or build again";

        assert_eq!(dlopen_failure_reason(real_log), expected_unknown);
        assert_eq!(
            dlopen_failure_reason_with_cert(real_log, Some(false)),
            expected_no_cert
        );
        assert_eq!(
            dlopen_failure_reason_with_cert(real_log, Some(true)),
            expected_wrong_cert
        );

        assert_eq!(
            dlopen_failure_reason(
                "code signature in (/x/DmGameProbe) not valid for use in process: mapping process and mapped file (non-platform) have different Team IDs"
            ),
            expected_team
        );
        assert_eq!(
            dlopen_failure_reason("Library Validation failed: Team ID mismatch"),
            expected_team
        );
        assert_eq!(
            dlopen_failure_reason("not valid for use in process: library load disallowed"),
            expected_unknown
        );

        // "no such file" alone (including Cryptexes fallback also saying no such file)
        assert_eq!(
            dlopen_failure_reason(
                "dlopen(/x/DmGameProbe, 0x0006): tried: '/x/DmGameProbe' (no such file), '/private/preboot/Cryptexes/OS/x/DmGameProbe' (no such file)"
            ),
            "the game's framework is missing"
        );
        assert_eq!(
            dlopen_failure_reason("dlopen(/x/DmGameProbe): no such file or directory"),
            "the game's framework is missing"
        );

        // Sandbox error with Cryptexes "(no such file)" fallback must NOT be misclassified as missing
        let sandbox = "dlopen(/x/DmGameProbe, 0x0006): tried: '/x/DmGameProbe' (file system sandbox blocked mmap() of '/x/DmGameProbe'), '/private/preboot/Cryptexes/OS/x/DmGameProbe' (no such file)";
        let sandbox_res = dlopen_failure_reason(sandbox);
        assert!(sandbox_res.starts_with("dlopen failed: "));
        assert!(sandbox_res.contains("sandbox blocked mmap"));

        // Long first line + second line: truncated to ~600 chars, second line omitted
        let long_first = "A".repeat(660);
        let multiline = format!("{long_first}\nsecond line should not appear");
        let res = dlopen_failure_reason(&multiline);
        assert!(res.starts_with("dlopen failed: "));
        assert!(res.ends_with("..."));
        assert!(!res.contains("second line"));
        assert_eq!(res.len(), "dlopen failed: ".len() + 600 + "...".len());

        // Empty message
        assert_eq!(dlopen_failure_reason("   \n  "), "dlopen failed");
    }
}
