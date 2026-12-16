//! #18 — Cross-game bounded LRU shader cache (local & NAS-shareable).
//!
//! Operates on the same `cas-<chain>.dmsb/<hh>/<digest>` content-addressed layout as
//! [`crate::cache::Store`], so multiple games sharing an engine (Unity, Unreal, ...) can reuse
//! translated shaders across builds without duplicating storage past `max_bytes`.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Default cross-game cache cap: 512 MiB.
pub const DEFAULT_MAX_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PruneReport {
    pub kept_entries: usize,
    pub kept_bytes: u64,
    pub removed_entries: usize,
    pub removed_bytes: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SyncReport {
    pub copied: usize,
    pub skipped_existing: usize,
    pub bytes_copied: u64,
}

/// Returns `<root>/cas-<chain>.dmsb`.
pub fn chain_dir(root: &Path, chain: &str) -> PathBuf {
    root.join(format!("cas-{chain}.dmsb"))
}

/// Enforces an LRU size cap on `<cas_dir>` (a single chain's directory) by evicting the
/// oldest-modified entries first. Never deletes `.tmp` files (another concurrent builder on
/// a shared NAS may be writing them) and never touches other `cas-*.dmsb` chains.
pub fn prune_lru(cas_dir: &Path, max_bytes: u64) -> io::Result<PruneReport> {
    let mut entries: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
    let Ok(buckets) = fs::read_dir(cas_dir) else {
        return Ok(PruneReport::default());
    };
    for bucket in buckets.flatten() {
        let bpath = bucket.path();
        if !bpath.is_dir() {
            continue;
        }
        let Ok(files) = fs::read_dir(&bpath) else {
            continue;
        };
        for f in files.flatten() {
            let p = f.path();
            let name = f.file_name();
            if name.to_string_lossy().contains(".tmp") {
                continue;
            }
            let Ok(meta) = f.metadata() else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            entries.push((p, meta.len(), mtime));
        }
    }

    // Oldest first so we can pop from the front until under budget.
    entries.sort_by_key(|(_, _, t)| *t);
    let mut total: u64 = entries.iter().map(|(_, len, _)| *len).sum();
    let mut report = PruneReport::default();

    for (path, len, _) in entries {
        if total > max_bytes && fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(len);
            report.removed_entries += 1;
            report.removed_bytes += len;
            continue;
        }
        report.kept_entries += 1;
        report.kept_bytes += len;
    }
    Ok(report)
}

/// Copies missing entries from `src_cas_dir` into `dst_cas_dir` atomically (tmp + rename),
/// then enforces `max_bytes` on `dst_cas_dir`. Suitable for merging a per-game cache into the
/// shared cross-game cache or importing a cache mirrored from a NAS.
pub fn merge_cas_dirs(
    src_cas_dir: &Path,
    dst_cas_dir: &Path,
    max_bytes: u64,
) -> io::Result<SyncReport> {
    fs::create_dir_all(dst_cas_dir)?;
    let mut report = SyncReport::default();
    let Ok(buckets) = fs::read_dir(src_cas_dir) else {
        return Ok(report);
    };
    for bucket in buckets.flatten() {
        let bpath = bucket.path();
        if !bpath.is_dir() {
            continue;
        }
        let bname = bucket.file_name();
        let dst_bucket = dst_cas_dir.join(&bname);
        let Ok(files) = fs::read_dir(&bpath) else {
            continue;
        };
        for f in files.flatten() {
            let fname = f.file_name();
            let s = fname.to_string_lossy();
            if s.contains(".tmp") {
                continue;
            }
            let src_file = f.path();
            let Ok(meta) = f.metadata() else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            fs::create_dir_all(&dst_bucket)?;
            let dst_file = dst_bucket.join(&fname);
            if dst_file.exists() {
                report.skipped_existing += 1;
                continue;
            }
            let tmp = dst_bucket.join(format!("{s}.tmp-{}", std::process::id()));
            // Prefer hard link when on the same filesystem; fall back to atomic copy across volumes/NAS.
            if fs::hard_link(&src_file, &dst_file).is_ok() {
                report.copied += 1;
                report.bytes_copied += meta.len();
                continue;
            }
            match fs::copy(&src_file, &tmp).and_then(|n| fs::rename(&tmp, &dst_file).map(|()| n)) {
                Ok(n) => {
                    report.copied += 1;
                    report.bytes_copied += n;
                }
                Err(_) => {
                    let _ = fs::remove_file(&tmp);
                }
            }
        }
    }
    let _ = prune_lru(dst_cas_dir, max_bytes);
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread::sleep;
    use std::time::Duration;

    fn tmpdir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "ibuilder-shared-cache-{tag}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn prune_lru_evicts_oldest_entries_first() {
        let root = tmpdir("lru");
        let cas = chain_dir(&root, "c1");
        let b = cas.join("ab");
        fs::create_dir_all(&b).unwrap();
        fs::write(b.join("old"), vec![1u8; 100]).unwrap();
        sleep(Duration::from_millis(20));
        fs::write(b.join("new"), vec![2u8; 100]).unwrap();
        fs::write(b.join("stray.tmp"), vec![3u8; 50]).unwrap();

        let rep = prune_lru(&cas, 120).unwrap();
        assert_eq!(rep.removed_entries, 1);
        assert_eq!(rep.kept_entries, 1);
        assert!(!b.join("old").exists());
        assert!(b.join("new").exists());
        // Never delete .tmp files belonging to concurrent NAS builders.
        assert!(b.join("stray.tmp").exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn merge_cas_copies_missing_and_skips_existing() {
        let root = tmpdir("merge");
        let other = chain_dir(&root, "otherchain");
        fs::create_dir_all(&other).unwrap();
        let src = chain_dir(&root, "cur");
        let dst = root.join("shared").join("cas-cur.dmsb");
        fs::create_dir_all(src.join("00")).unwrap();
        fs::write(src.join("00").join("deadbeef"), b"shader-bytes").unwrap();

        let rep = merge_cas_dirs(&src, &dst, DEFAULT_MAX_BYTES).unwrap();
        assert_eq!(rep.copied, 1);
        assert!(dst.join("00").join("deadbeef").exists());
        // Other chain directories are untouched.
        assert!(other.exists());
        // Second merge skips existing entry.
        let rep2 = merge_cas_dirs(&src, &dst, DEFAULT_MAX_BYTES).unwrap();
        assert_eq!(rep2.copied, 0);
        assert_eq!(rep2.skipped_existing, 1);
        let _ = fs::remove_dir_all(&root);
    }
}
