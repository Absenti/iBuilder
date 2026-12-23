//! `_CodeSignature/CodeResources`: the resource seal of an app bundle (version 2: `files2` + `rules2`).
//!
//! The ad-hoc signature of the main executable hashes this file into its special slot -3, so the bundle can be
//! verified (`codesign --verify --strict --deep`) the way a bundle signed by Xcode is. The seal covers every file of
//! the app except `Info.plist` and `PkgInfo` (which have their own slots or none) and the folders the caller says to
//! omit. The exporter omits none: the game's data (`ExportedGame/`, gigabytes) is sealed too, which is why the hashing
//! can be cancelled ([`code_resources_until`]).
use crate::plist::Value;
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

/// One sealed file: its bundle-relative path and what to hash.
pub struct Sealed<'a> {
    pub path: String,
    pub content: SealSource<'a>,
}

pub enum SealSource<'a> {
    File(&'a Path),
    Bytes(&'a [u8]),
    Symlink(String),
}

/// The error a cancelled hash or copy returns (`ErrorKind::Interrupted`): the caller tells it from a real failure by asking its own cancel flag.
pub(crate) fn cancelled_error() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "annulé")
}

pub fn sha256_file(p: &Path) -> io::Result<[u8; 32]> {
    sha256_file_until(p, &AtomicBool::new(false))
}

enum HashStep {
    Done([u8; 32]),
    Stopped,
}

/// [`sha256_file`] that stops with [`cancelled_error`] once `stop` is set, looked at every MiB.
pub fn sha256_file_until(p: &Path, stop: &AtomicBool) -> io::Result<[u8; 32]> {
    let mut buf = vec![0u8; 1 << 20];
    match sha256_file_until_with_buf(p, stop, None, &mut buf)? {
        HashStep::Done(h) => Ok(h),
        HashStep::Stopped => Err(cancelled_error()),
    }
}

fn sha256_file_until_with_buf(
    p: &Path,
    stop: &AtomicBool,
    io_failed: Option<&AtomicBool>,
    buf: &mut [u8],
) -> io::Result<HashStep> {
    if stop.load(Ordering::Relaxed) || io_failed.is_some_and(|f| f.load(Ordering::Relaxed)) {
        return Ok(HashStep::Stopped);
    }
    let mut f = File::open(p)?;
    let mut h = Sha256::new();
    loop {
        if stop.load(Ordering::Relaxed) || io_failed.is_some_and(|f| f.load(Ordering::Relaxed)) {
            return Ok(HashStep::Stopped);
        }
        let n = f.read(buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(HashStep::Done(h.finalize().into()))
}

fn rule(weight: f64, flags: &[(&str, bool)]) -> Value {
    let mut d = Value::dict();
    for (k, v) in flags {
        d.set(k, Value::Bool(*v));
    }
    d.set("weight", Value::Real(weight));
    d
}

/// The dictionary of `entries`, which come sorted by path: a path given twice (the later value stays, as with [`Value::set`]) can only be the previous one. `Value::set` looks
/// through every key at each insert: a time that grows with the square of the number of files.
fn files_dict<'a>(
    entries: impl Iterator<Item = (&'a str, io::Result<Value>)>,
    cancelled: &dyn Fn() -> bool,
) -> io::Result<Value> {
    let mut dict: Vec<(String, Value)> = Vec::new();
    for (i, (path, value)) in entries.enumerate() {
        if i % 4096 == 0 && cancelled() {
            return Err(cancelled_error());
        }
        let value = value?;
        match dict.last_mut() {
            Some(last) if last.0 == path => last.1 = value,
            _ => dict.push((path.to_string(), value)),
        }
    }
    Ok(Value::Dict(dict))
}

/// The CodeResources property list (XML bytes) of `files`, sorted by path.
pub fn code_resources(files: Vec<Sealed<'_>>, omit_prefixes: &[&str]) -> io::Result<Vec<u8>> {
    code_resources_until(files, omit_prefixes, &|| false)
}

/// [`code_resources`] that stops with [`cancelled_error`] soon after `cancelled()` turns true: the calling thread asks it every few tens of
/// milliseconds while the files are hashed (it need not be `Sync`), and the hashing threads look at the answer every MiB.
pub fn code_resources_until(
    mut files: Vec<Sealed<'_>>,
    omit_prefixes: &[&str],
    cancelled: &dyn Fn() -> bool,
) -> io::Result<Vec<u8>> {
    if cancelled() {
        return Err(cancelled_error());
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    let sealed: Vec<&Sealed<'_>> = files
        .iter()
        .filter(|f| {
            !(f.path == "Info.plist"
                || f.path == "PkgInfo"
                || f.path.starts_with("_CodeSignature/")
                || omit_prefixes.iter().any(|p| f.path.starts_with(p))
                || f.path.ends_with(".DS_Store"))
        })
        .collect();
    // The files are hashed on every core (the game's data is gigabytes): workers pull indices
    // dynamically via a shared counter so one large file cannot stall sibling entries, and
    // results are reassembled in sorted path order.
    let n = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2)
        .clamp(1, 8)
        .min(sealed.len().max(1));
    let mut hashes: Vec<Option<Value>> = (0..sealed.len()).map(|_| None).collect();
    let mut first_io_err: Option<(usize, io::Error)> = None;
    let next = AtomicUsize::new(0);
    let stop = AtomicBool::new(false);
    let io_failed = AtomicBool::new(false);
    std::thread::scope(|s| {
        let handles: Vec<_> = (0..n)
            .map(|_| {
                let sealed = &sealed;
                let next = &next;
                let stop = &stop;
                let io_failed = &io_failed;
                s.spawn(move || {
                    let mut buf = vec![0u8; 1 << 20];
                    let mut done = Vec::new();
                    let mut failed: Option<(usize, io::Error)> = None;
                    loop {
                        if stop.load(Ordering::Relaxed) || io_failed.load(Ordering::Relaxed) {
                            break;
                        }
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        if i >= sealed.len() {
                            break;
                        }
                        let mut e = Value::dict();
                        match &sealed[i].content {
                            SealSource::File(p) => {
                                match sha256_file_until_with_buf(p, stop, Some(io_failed), &mut buf)
                                {
                                    Ok(HashStep::Done(h)) => {
                                        e.set("hash2", Value::Data(h.to_vec()));
                                        done.push((i, e));
                                    }
                                    Ok(HashStep::Stopped) => break,
                                    Err(err) => {
                                        io_failed.store(true, Ordering::Relaxed);
                                        failed = Some((i, err));
                                        break;
                                    }
                                }
                            }
                            SealSource::Bytes(b) => {
                                e.set("hash2", Value::Data(Sha256::digest(b).to_vec()));
                                done.push((i, e));
                            }
                            SealSource::Symlink(t) => {
                                e.set("symlink", Value::String(t.clone()));
                                done.push((i, e));
                            }
                        }
                    }
                    (done, failed)
                })
            })
            .collect();
        // the cancel flag is the caller's (not `Sync`): asked here, on this thread, while the workers hash
        while handles.iter().any(|h| !h.is_finished()) {
            if !stop.load(Ordering::Relaxed) && cancelled() {
                stop.store(true, Ordering::Relaxed);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        for h in handles {
            let (done, failed) = h.join().expect("a hashing thread panicked");
            if let Some((i, err)) = failed
                && first_io_err.as_ref().is_none_or(|(best, _)| i < *best)
            {
                first_io_err = Some((i, err));
            }
            for (i, v) in done {
                hashes[i] = Some(v);
            }
        }
    });
    if let Some((_, err)) = first_io_err {
        return Err(err);
    }
    if stop.load(Ordering::Relaxed) {
        return Err(cancelled_error());
    }
    let files2 = files_dict(
        sealed
            .iter()
            .zip(hashes)
            .map(|(f, h)| (f.path.as_str(), Ok(h.expect("every file was hashed")))),
        cancelled,
    )?;
    let mut rules2 = Value::dict();
    rules2.set(r".*\.dSYM($|/)", rule(11.0, &[]));
    rules2.set(r"^(.*/)?\.DS_Store$", rule(2000.0, &[("omit", true)]));
    rules2.set("^.*", Value::Bool(true));
    rules2.set(r"^.*\.lproj/", rule(1000.0, &[("optional", true)]));
    rules2.set(
        r"^.*\.lproj/locversion.plist$",
        rule(1100.0, &[("omit", true)]),
    );
    rules2.set(r"^Base\.lproj/", rule(1010.0, &[]));
    rules2.set(r"^Info\.plist$", rule(20.0, &[("omit", true)]));
    rules2.set(r"^PkgInfo$", rule(20.0, &[("omit", true)]));
    rules2.set(r"^embedded\.provisionprofile$", rule(20.0, &[]));
    rules2.set(r"^version\.plist$", rule(20.0, &[]));
    for p in omit_prefixes {
        rules2.set(
            &format!("^{}", p.replace('.', r"\.")),
            rule(3000.0, &[("omit", true)]),
        );
    }
    let mut rules = Value::dict();
    rules.set("^.*", Value::Bool(true));
    rules.set(r"^.*\.lproj/", rule(1000.0, &[("optional", true)]));
    rules.set(
        r"^.*\.lproj/locversion.plist$",
        rule(1100.0, &[("omit", true)]),
    );
    rules.set(r"^Base\.lproj/", rule(1010.0, &[]));
    rules.set(r"^version.plist$", Value::Bool(true));
    let mut root = Value::dict();
    root.set("files", Value::dict());
    root.set("files2", files2);
    root.set("rules", rules);
    root.set("rules2", rules2);
    Ok(root.to_xml())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    /// « Annuler » while the game's data is hashed stops the seal, instead of hashing every byte first (a sparse file of 1 GiB: seconds to hash).
    #[test]
    fn a_cancel_stops_the_hashing_of_a_large_file() {
        let dir = std::env::temp_dir().join(format!("seal-cancel-{}", std::process::id()));
        fs_reset(&dir);
        let big = dir.join("RomFS.img");
        File::create(&big).unwrap().set_len(1 << 30).unwrap();
        let calls = Cell::new(0u32);
        // the first ask (before anything is read) says no, every later one says yes
        let cancelled = || {
            calls.set(calls.get() + 1);
            calls.get() > 1
        };
        let files = vec![Sealed {
            path: "ExportedGame/extract/RomFS.img".into(),
            content: SealSource::File(&big),
        }];
        let t = std::time::Instant::now();
        let e = code_resources_until(files, &[], &cancelled).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::Interrupted, "{e}");
        assert!(
            t.elapsed() < std::time::Duration::from_secs(5),
            "{:?}",
            t.elapsed()
        );
        // already cancelled: nothing is read at all
        let files = vec![Sealed {
            path: "a".into(),
            content: SealSource::File(&big),
        }];
        assert_eq!(
            code_resources_until(files, &[], &|| true)
                .unwrap_err()
                .kind(),
            io::ErrorKind::Interrupted
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Without a cancel, the result is the one `code_resources` always gave.
    #[test]
    fn an_uncancelled_seal_is_unchanged() {
        let files = || {
            vec![Sealed {
                path: "a.txt".into(),
                content: SealSource::Bytes(b"abc"),
            }]
        };
        assert_eq!(
            code_resources(files(), &[]).unwrap(),
            code_resources_until(files(), &[], &|| false).unwrap()
        );
    }

    /// The files' dictionary is the one `Value::set` builds, a path given twice included, and « Annuler » is heard while it is built.
    #[test]
    fn the_files_dictionary_is_the_one_set_builds() {
        let mut paths: Vec<String> = (0..9000)
            .map(|i| format!("d{}/f{}", i % 8000 % 7, i % 8000 * 31))
            .collect();
        paths.sort();
        let value = |i: usize| Value::Integer(i as i64);
        let mut slow = Value::dict();
        for (i, p) in paths.iter().enumerate() {
            slow.set(p, value(i));
        }
        let entries = || {
            paths
                .iter()
                .enumerate()
                .map(|(i, p)| (p.as_str(), Ok(value(i))))
        };
        let fast = files_dict(entries(), &|| false).unwrap();
        assert!(matches!(&fast, Value::Dict(d) if d.len() < paths.len()));
        assert!(fast.to_xml() == slow.to_xml());
        let asked = Cell::new(0);
        let second_time = || {
            asked.set(asked.get() + 1);
            asked.get() == 2
        };
        let e = files_dict(entries(), &second_time).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::Interrupted);
    }

    /// An unpacked game's worth of files: the seal's time follows their number, not its square (minutes with `Value::set`, in a debug build).
    #[test]
    fn a_seal_of_many_files_is_quick() {
        let files = (0..200_000)
            .map(|i| Sealed {
                path: format!("ExportedGame/extract/romfs/{i:07}.bin"),
                content: SealSource::Bytes(b"x"),
            })
            .collect();
        let t = std::time::Instant::now();
        let xml = code_resources(files, &[]).unwrap();
        assert!(xml.len() > 200_000 * 100);
        let took = t.elapsed();
        assert!(took < std::time::Duration::from_secs(30), "{took:?}");
    }

    /// Reusing the per-thread 1 MiB buffer across multiple files produces identical digests to hashing each file independently.
    #[test]
    fn reused_worker_buffer_hashes_multiple_files_identically() {
        let dir = std::env::temp_dir().join(format!("seal-buf-reuse-{}", std::process::id()));
        fs_reset(&dir);
        let paths: Vec<_> = (0..16)
            .map(|i| {
                let p = dir.join(format!("file_{i:02}.bin"));
                let data: Vec<u8> = (0..(i * 1024 + i))
                    .map(|b| ((b + i) & 0xFF) as u8)
                    .collect();
                std::fs::write(&p, &data).unwrap();
                p
            })
            .collect();
        let by_file: Vec<Sealed<'_>> = paths
            .iter()
            .enumerate()
            .map(|(i, p)| Sealed {
                path: format!("f{i:02}.bin"),
                content: SealSource::File(p),
            })
            .collect();
        let raw_bytes: Vec<Vec<u8>> = paths.iter().map(|p| std::fs::read(p).unwrap()).collect();
        let by_bytes: Vec<Sealed<'_>> = raw_bytes
            .iter()
            .enumerate()
            .map(|(i, b)| Sealed {
                path: format!("f{i:02}.bin"),
                content: SealSource::Bytes(b),
            })
            .collect();
        assert_eq!(
            code_resources(by_file, &[]).unwrap(),
            code_resources(by_bytes, &[]).unwrap()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An I/O error in one worker stops sibling workers hashing large files early and preserves
    /// the real I/O error instead of turning it into a cancel (`ErrorKind::Interrupted`).
    #[test]
    fn io_error_stops_sibling_workers_without_turning_into_cancel() {
        let dir = std::env::temp_dir().join(format!("seal-io-fail-{}", std::process::id()));
        fs_reset(&dir);
        let big1 = dir.join("big1.img");
        let big2 = dir.join("big2.img");
        let missing = dir.join("missing.bin");
        File::create(&big1).unwrap().set_len(1 << 30).unwrap();
        File::create(&big2).unwrap().set_len(1 << 30).unwrap();
        let files = vec![
            Sealed {
                path: "0_big1.img".into(),
                content: SealSource::File(&big1),
            },
            Sealed {
                path: "1_missing.bin".into(),
                content: SealSource::File(&missing),
            },
            Sealed {
                path: "2_big2.img".into(),
                content: SealSource::File(&big2),
            },
        ];
        let t = std::time::Instant::now();
        let e = code_resources_until(files, &[], &|| false).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::NotFound, "{e}");
        assert!(
            t.elapsed() < std::time::Duration::from_secs(5),
            "{:?}",
            t.elapsed()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn fs_reset(dir: &Path) {
        let _ = std::fs::remove_dir_all(dir);
        std::fs::create_dir_all(dir).unwrap();
    }
}
