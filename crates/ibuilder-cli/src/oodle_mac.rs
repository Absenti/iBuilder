//! macOS Oodle / LZ5 decoder pool backed by the engine's `dmhost` (`DM_OODLE_SERVE=1`).
//!
//! Used by `ibuilder-cli` on macOS so `ibuilder-pipeline` itself never spawns processes.

use ibuilder_pipeline::adapters::{OodleDecodeFn, OodleProvider, OodleSession};
use ibuilder_pipeline::error::{PipelineError, Result};
use ibuilder_pipeline::log::Log;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

pub struct MacDmHostOodleProvider {
    pub engine: Option<PathBuf>,
}

impl MacDmHostOodleProvider {
    pub fn new(engine: Option<PathBuf>) -> Self {
        Self { engine }
    }

    fn find_dmhost(&self) -> Result<PathBuf> {
        if let Some(p) = std::env::var_os("DM_OODLE_HOST") {
            let p = PathBuf::from(p);
            if p.is_file() {
                return Ok(p);
            }
            return Err(PipelineError::failed(format!(
                "DM_OODLE_HOST={} does not exist",
                p.display()
            )));
        }
        if let Some(eng) = &self.engine {
            let p = eng.join("dm").join("host").join("dmhost");
            if p.is_file() {
                return Ok(p);
            }
            if let Some(p) = find_gen_dmhost(&eng.join("dm").join("host").join("gen")) {
                return Ok(p);
            }
        }
        let fallback = PathBuf::from("target/host-work-next/engine/dm/host/dmhost");
        if fallback.is_file() {
            return Ok(fallback);
        }
        if let Some(p) = find_gen_dmhost(Path::new("target/host-work-next/engine/dm/host/gen")) {
            return Ok(p);
        }
        Err(PipelineError::failed(
            "Oodle-compressed shaders require dmhost on macOS: build `make -C <engine>/dm/host GAME=<id> dmhost` or set DM_OODLE_HOST",
        ))
    }
}

fn find_gen_dmhost(gen_dir: &Path) -> Option<PathBuf> {
    let entries = std::fs::read_dir(gen_dir).ok()?;
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    for ent in entries.flatten() {
        let candidate = ent.path().join("dmhost");
        if let Ok(meta) = std::fs::metadata(&candidate)
            && meta.is_file()
        {
            let mtime = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
            if best.as_ref().is_none_or(|(t, _)| mtime > *t) {
                best = Some((mtime, candidate));
            }
        }
    }
    best.map(|(_, p)| p)
}

/// The most one Oodle block may decode to: 1 GiB (matches `ibuilder-pipeline::sys::oodle::MAX_OODLE_DECODED`).
const MAX_OODLE_DECODED: usize = 1 << 30;
/// The most compressed input `dmhost` accepts before calling `die` (`hle_oodle.c:377`: 4 GiB).
const MAX_OODLE_COMPRESSED: u64 = 1u64 << 32;

fn validate_oodle_sizes(comp_len: u64, raw_len: usize) -> std::result::Result<(), String> {
    if comp_len > MAX_OODLE_COMPRESSED {
        return Err(format!(
            "dmhost Oodle decode ({comp_len} -> {raw_len}): compressed size passes {} GiB",
            MAX_OODLE_COMPRESSED >> 30
        ));
    }
    if raw_len > MAX_OODLE_DECODED {
        return Err(format!(
            "dmhost Oodle decode ({comp_len} -> {raw_len}): decoded size passes {} MiB",
            MAX_OODLE_DECODED >> 20
        ));
    }
    Ok(())
}

enum AskError {
    /// The worker was already dead before any bytes of this request were sent (closed stdin or
    /// failure on the first write): retire it and fail over to the next worker.
    DeadBeforeSend(String),
    /// The worker died or lost protocol sync after the request started being sent: retire it,
    /// but do NOT replay the same block on the remaining workers (a poison block would kill the pool).
    DeadAfterSend(String),
    /// The worker replied cleanly that decoding this block failed (protocol still in sync).
    Decode(String),
}

struct Worker {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: ChildStdout,
}

impl Worker {
    fn spawn(dmhost: &Path, flat_dir: &Path, modules: &[&str]) -> Result<Self> {
        let mut cmd = Command::new(dmhost);
        cmd.env("DM_OODLE_SERVE", "1")
            .arg(flat_dir)
            .args(modules)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = cmd.spawn().map_err(|e| {
            PipelineError::failed(format!("failed to spawn {}: {e}", dmhost.display()))
        })?;
        let stdin = child.stdin.take();
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| PipelineError::failed("dmhost stdout missing"))?;
        Ok(Self {
            child,
            stdin,
            stdout,
        })
    }

    fn ask(
        &mut self,
        comp: &[u8],
        raw_len: usize,
        legacy_lzna: bool,
    ) -> std::result::Result<Vec<u8>, AskError> {
        validate_oodle_sizes(comp.len() as u64, raw_len).map_err(AskError::Decode)?;
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| AskError::DeadBeforeSend("dmhost stdin closed".to_string()))?;
        let hdr_raw = (raw_len as u64) | if legacy_lzna { 1u64 << 63 } else { 0 };
        stdin
            .write_all(&(comp.len() as u64).to_le_bytes())
            .map_err(|e| AskError::DeadBeforeSend(format!("dmhost write len: {e}")))?;
        stdin
            .write_all(&hdr_raw.to_le_bytes())
            .map_err(|e| AskError::DeadAfterSend(format!("dmhost write raw_len: {e}")))?;
        stdin
            .write_all(comp)
            .map_err(|e| AskError::DeadAfterSend(format!("dmhost write payload: {e}")))?;
        stdin
            .flush()
            .map_err(|e| AskError::DeadAfterSend(format!("dmhost flush: {e}")))?;

        let mut out_hdr = [0u8; 8];
        self.stdout
            .read_exact(&mut out_hdr)
            .map_err(|e| AskError::DeadAfterSend(format!("dmhost read answer len: {e}")))?;
        let got = u64::from_le_bytes(out_hdr) as usize;
        if got != raw_len {
            if got > 0 {
                // Protocol out of sync (got != 0 and != raw_len): retire the worker without replaying.
                return Err(AskError::DeadAfterSend(format!(
                    "dmhost Oodle decode protocol mismatch (comp {} -> raw {}, got {got})",
                    comp.len(),
                    raw_len
                )));
            }
            return Err(AskError::Decode(format!(
                "dmhost Oodle decode failed (comp {} -> raw {}, got {got})",
                comp.len(),
                raw_len
            )));
        }
        let mut out = vec![0u8; got];
        if got > 0 {
            self.stdout
                .read_exact(&mut out)
                .map_err(|e| AskError::DeadAfterSend(format!("dmhost read answer bytes: {e}")))?;
        }
        Ok(out)
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stdin.take();
        let _ = self.child.wait();
    }
}

struct MacOodleSession {
    workers: Arc<Vec<Mutex<Option<Worker>>>>,
    rr: Arc<AtomicUsize>,
}

/// Transport errors ("dmhost write ...", "dmhost stdin closed") carry "Oodle" like every other decode error.
fn oodle_err(e: String) -> String {
    if e.contains("Oodle") {
        e
    } else {
        format!("dmhost Oodle: {e}")
    }
}

impl OodleSession for MacOodleSession {
    fn decode_fn(&self) -> OodleDecodeFn {
        let workers = self.workers.clone();
        let rr = self.rr.clone();
        Arc::new(move |comp: &[u8], raw_len: usize, legacy_lzna: bool| {
            validate_oodle_sizes(comp.len() as u64, raw_len)?;
            let n = workers.len();
            if n == 0 {
                return Err("dmhost Oodle pool has no workers".to_string());
            }
            let start = rr.fetch_add(1, Ordering::Relaxed) % n;
            let mut last_err: Option<String> = None;
            for offset in 0..n {
                let idx = (start + offset) % n;
                let mut slot = workers[idx]
                    .lock()
                    .map_err(|_| "dmhost Oodle worker mutex poisoned".to_string())?;
                let Some(w) = slot.as_mut() else {
                    continue;
                };
                match w.ask(comp, raw_len, legacy_lzna) {
                    Ok(out) => return Ok(out),
                    Err(AskError::Decode(e)) => return Err(e),
                    Err(AskError::DeadBeforeSend(e)) => {
                        // Worker was already gone before receiving this request: retire and try next.
                        *slot = None;
                        last_err = Some(oodle_err(e));
                    }
                    Err(AskError::DeadAfterSend(e)) => {
                        // Worker died after receiving this request: retire it, do not replay on others.
                        *slot = None;
                        return Err(oodle_err(e));
                    }
                }
            }
            Err(last_err.unwrap_or_else(|| "all dmhost Oodle workers exited".to_string()))
        })
    }
}

impl OodleProvider for MacDmHostOodleProvider {
    fn needs_framework(&self) -> bool {
        false
    }

    fn open(
        &self,
        _framework_or_flat: &Path,
        flat_dir: &Path,
        modules: &str,
        log: &dyn Log,
    ) -> Result<Box<dyn OodleSession>> {
        let dmhost = self.find_dmhost()?;
        let mods: Vec<&str> = modules
            .split([' ', ','])
            .filter(|s| !s.is_empty())
            .collect();
        let mods = if mods.is_empty() { vec!["main"] } else { mods };
        let n_workers = std::thread::available_parallelism()
            .map(|n| n.get().clamp(1, 4))
            .unwrap_or(2);
        let mut workers = Vec::with_capacity(n_workers);
        for _ in 0..n_workers {
            workers.push(Mutex::new(Some(Worker::spawn(&dmhost, flat_dir, &mods)?)));
        }
        log.line(&format!(
            "stage 3 shaders: macOS Oodle pool ({n_workers}x {} via DM_OODLE_SERVE)",
            dmhost.display()
        ));
        Ok(Box::new(MacOodleSession {
            workers: Arc::new(workers),
            rr: Arc::new(AtomicUsize::new(0)),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoded_size_past_1gib_is_refused_before_touching_workers() {
        let session = MacOodleSession {
            workers: Arc::new(vec![Mutex::new(None)]),
            rr: Arc::new(AtomicUsize::new(0)),
        };
        let dec = session.decode_fn();
        let err = dec(&[1, 2, 3], MAX_OODLE_DECODED + 1, false).unwrap_err();
        assert!(err.contains("passes 1024 MiB"), "{err}");
    }

    #[test]
    fn dead_worker_is_retired_and_all_dead_returns_clear_error() {
        let dead = Worker::spawn(Path::new("/usr/bin/false"), Path::new("."), &[]).unwrap();
        let session = MacOodleSession {
            workers: Arc::new(vec![Mutex::new(Some(dead))]),
            rr: Arc::new(AtomicUsize::new(0)),
        };
        let dec = session.decode_fn();
        let _ = dec(&[1, 2, 3], 4, false).unwrap_err();
        assert!(
            session.workers[0].lock().unwrap().is_none(),
            "dead worker must be removed from the pool"
        );
        let err2 = dec(&[1, 2, 3], 4, false).unwrap_err();
        assert!(err2.contains("all dmhost Oodle workers exited"), "{err2}");
    }

    #[test]
    fn compressed_size_past_4gib_is_refused() {
        let err = validate_oodle_sizes(MAX_OODLE_COMPRESSED + 1, 64).unwrap_err();
        assert!(err.contains("passes 4 GiB"), "{err}");
        assert!(validate_oodle_sizes(MAX_OODLE_COMPRESSED, MAX_OODLE_DECODED).is_ok());
    }

    #[test]
    fn worker_dying_after_send_is_retired_without_replaying_on_other_workers() {
        // Worker 0 reads the request header then exits (simulating a poison block crash after send).
        let mut child0 = Command::new("/bin/sh")
            .args(["-c", "dd bs=16 count=1 >/dev/null 2>&1; exit 1"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let w0 = Worker {
            stdin: child0.stdin.take(),
            stdout: child0.stdout.take().unwrap(),
            child: child0,
        };
        // Worker 1 stays alive waiting on stdin.
        let mut child1 = Command::new("/bin/cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let w1 = Worker {
            stdin: child1.stdin.take(),
            stdout: child1.stdout.take().unwrap(),
            child: child1,
        };
        let session = MacOodleSession {
            workers: Arc::new(vec![Mutex::new(Some(w0)), Mutex::new(Some(w1))]),
            rr: Arc::new(AtomicUsize::new(0)),
        };
        let dec = session.decode_fn();
        let _ = dec(&[1, 2, 3], 4, false).unwrap_err();
        assert!(
            session.workers[0].lock().unwrap().is_none(),
            "crashed worker 0 must be retired"
        );
        assert!(
            session.workers[1].lock().unwrap().is_some(),
            "healthy worker 1 must not be touched by a poison request"
        );
    }

    #[test]
    fn worker_dead_before_send_fails_over_to_next_worker() {
        // Worker 0 has stdin already closed (DeadBeforeSend).
        let mut child0 = Command::new("/usr/bin/true")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let _ = child0.stdin.take(); // close stdin immediately
        let w0 = Worker {
            stdin: None,
            stdout: child0.stdout.take().unwrap(),
            child: child0,
        };
        // Worker 1 reads the 19-byte request (8+8+3) and replies with len=4 + "abcd".
        let mut child1 = Command::new("/bin/sh")
            .args([
                "-c",
                "dd bs=19 count=1 >/dev/null 2>&1; printf '\\004\\000\\000\\000\\000\\000\\000\\000abcd'",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let w1 = Worker {
            stdin: child1.stdin.take(),
            stdout: child1.stdout.take().unwrap(),
            child: child1,
        };
        let session = MacOodleSession {
            workers: Arc::new(vec![Mutex::new(Some(w0)), Mutex::new(Some(w1))]),
            rr: Arc::new(AtomicUsize::new(0)),
        };
        let dec = session.decode_fn();
        let out = dec(&[1, 2, 3], 4, false).unwrap();
        assert_eq!(out, b"abcd");
        assert!(
            session.workers[0].lock().unwrap().is_none(),
            "worker 0 dead before send must be retired"
        );
        assert!(
            session.workers[1].lock().unwrap().is_some(),
            "worker 1 handled the failover cleanly"
        );
    }
}
