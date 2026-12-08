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
    ) -> std::result::Result<Vec<u8>, String> {
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| "dmhost stdin closed".to_string())?;
        let hdr_raw = (raw_len as u64) | if legacy_lzna { 1u64 << 63 } else { 0 };
        stdin
            .write_all(&(comp.len() as u64).to_le_bytes())
            .map_err(|e| format!("dmhost write len: {e}"))?;
        stdin
            .write_all(&hdr_raw.to_le_bytes())
            .map_err(|e| format!("dmhost write raw_len: {e}"))?;
        stdin
            .write_all(comp)
            .map_err(|e| format!("dmhost write payload: {e}"))?;
        stdin.flush().map_err(|e| format!("dmhost flush: {e}"))?;

        let mut out_hdr = [0u8; 8];
        self.stdout
            .read_exact(&mut out_hdr)
            .map_err(|e| format!("dmhost read answer len: {e}"))?;
        let got = u64::from_le_bytes(out_hdr) as usize;
        if got != raw_len {
            return Err(format!(
                "dmhost Oodle decode failed (comp {} -> raw {}, got {got})",
                comp.len(),
                raw_len
            ));
        }
        let mut out = vec![0u8; got];
        if got > 0 {
            self.stdout
                .read_exact(&mut out)
                .map_err(|e| format!("dmhost read answer bytes: {e}"))?;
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
    workers: Arc<Vec<Mutex<Worker>>>,
    rr: Arc<AtomicUsize>,
}

impl OodleSession for MacOodleSession {
    fn decode_fn(&self) -> OodleDecodeFn {
        let workers = self.workers.clone();
        let rr = self.rr.clone();
        Arc::new(move |comp: &[u8], raw_len: usize, legacy_lzna: bool| {
            let idx = rr.fetch_add(1, Ordering::Relaxed) % workers.len();
            let mut w = workers[idx]
                .lock()
                .map_err(|_| "dmhost worker mutex poisoned".to_string())?;
            w.ask(comp, raw_len, legacy_lzna)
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
            workers.push(Mutex::new(Worker::spawn(&dmhost, flat_dir, &mods)?));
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
