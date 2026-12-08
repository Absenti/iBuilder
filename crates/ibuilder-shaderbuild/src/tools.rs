//! Implementations of `ibuilder_shader::tools::ShaderTools` (the translator and SPIRV-Cross as the build calls them).
//!
//! * [`FnTools`]: two closures. The app's C callbacks (`ibuilder_tool_fn`, wrapped by `ibuilder-ffi` into the pipeline's `ToolFn`s) and the tests plug in here.
//! * [`ProcessTools`] (feature `host-tools`, Mac only): the engine's `dmsh_xlate` and `spirv-cross` binaries as child processes, argv as the Python's `subprocess.run` passed it.
//! * [`CountingTools`]: any tools, with call counts and the wall time spent inside them (what the build's report and the benchmarks print).
pub use ibuilder_shader::tools::{MemXlateItem, MemXlateResult, ShaderTools, ToolRun};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

pub type ToolFnS = Arc<dyn Fn(&[String]) -> ToolRun + Send + Sync>;
pub type XlateMemFnS = Arc<dyn Fn(&str, &[(&str, &[u8])]) -> Option<MemXlateResult> + Send + Sync>;
pub type SpvcMemFnS = Arc<dyn Fn(&[u8], &[String]) -> Option<ToolRun> + Send + Sync>;

#[derive(Clone)]
pub struct FnTools {
    pub xlate: ToolFnS,
    pub spirv_cross: ToolFnS,
    pub xlate_mem: Option<XlateMemFnS>,
    pub spirv_cross_mem: Option<SpvcMemFnS>,
}

impl FnTools {
    pub fn new(xlate: ToolFnS, spirv_cross: ToolFnS) -> FnTools {
        FnTools {
            xlate,
            spirv_cross,
            xlate_mem: None,
            spirv_cross_mem: None,
        }
    }

    pub fn with_mem(
        mut self,
        xlate_mem: Option<XlateMemFnS>,
        spirv_cross_mem: Option<SpvcMemFnS>,
    ) -> Self {
        self.xlate_mem = xlate_mem;
        self.spirv_cross_mem = spirv_cross_mem;
        self
    }
}

impl ShaderTools for FnTools {
    fn xlate(&self, argv: &[String]) -> ToolRun {
        (self.xlate)(argv)
    }
    fn spirv_cross(&self, argv: &[String]) -> ToolRun {
        (self.spirv_cross)(argv)
    }
    fn xlate_mem(&self, jobs_json: &str, codes: &[(&str, &[u8])]) -> Option<MemXlateResult> {
        self.xlate_mem.as_ref().and_then(|f| f(jobs_json, codes))
    }
    fn spirv_cross_mem(&self, spv: &[u8], argv: &[String]) -> Option<ToolRun> {
        self.spirv_cross_mem.as_ref().and_then(|f| f(spv, argv))
    }
    fn supports_in_memory(&self) -> bool {
        self.xlate_mem.is_some() && self.spirv_cross_mem.is_some()
    }
}

/// Calls and nanoseconds inside the tools (sum over threads)
#[derive(Default)]
pub struct ToolStats {
    pub xlate_calls: AtomicU64,
    pub xlate_ns: AtomicU64,
    pub spirv_calls: AtomicU64,
    pub spirv_ns: AtomicU64,
    pub spirv_dedup_hits: AtomicU64,
}

const DEDUP_CAP: usize = 8192;
const DEDUP_MAX_BYTES: usize = 96 << 20;

pub struct CountingTools<'a> {
    pub inner: &'a dyn ShaderTools,
    pub stats: ToolStats,
    dedup: Mutex<(HashMap<[u8; 32], String>, usize)>,
}

impl<'a> CountingTools<'a> {
    pub fn new(inner: &'a dyn ShaderTools) -> Self {
        CountingTools {
            inner,
            stats: ToolStats::default(),
            dedup: Mutex::new((HashMap::new(), 0)),
        }
    }

    pub fn clear_dedup(&self) {
        if let Ok(mut g) = self.dedup.lock() {
            g.0.clear();
            g.0.shrink_to_fit();
            g.1 = 0;
        }
    }

    fn dedup_key(spv: &[u8], argv: &[String]) -> Option<[u8; 32]> {
        if !argv.iter().any(|a| a == "--msl") || argv.iter().any(|a| a == "--reflect") {
            return None;
        }
        let mut h = Sha256::new();
        h.update(spv);
        h.update([0xffu8]);
        let mut skip_next = false;
        for a in argv {
            if skip_next {
                skip_next = false;
                continue;
            }
            if a == "--output" {
                skip_next = true;
                continue;
            }
            if a.ends_with(".spv") {
                continue;
            }
            h.update(a.as_bytes());
            h.update([0u8]);
        }
        Some(h.finalize().into())
    }
}

impl ShaderTools for CountingTools<'_> {
    fn xlate(&self, argv: &[String]) -> ToolRun {
        let t = std::time::Instant::now();
        let r = self.inner.xlate(argv);
        self.stats.xlate_calls.fetch_add(1, Ordering::Relaxed);
        self.stats
            .xlate_ns
            .fetch_add(t.elapsed().as_nanos() as u64, Ordering::Relaxed);
        r
    }
    fn spirv_cross(&self, argv: &[String]) -> ToolRun {
        let mut input_path: Option<&str> = None;
        let mut output_path: Option<&str> = None;
        let mut i = 0;
        while i < argv.len() {
            if argv[i] == "--output" && i + 1 < argv.len() {
                output_path = Some(&argv[i + 1]);
                i += 2;
                continue;
            }
            if !argv[i].starts_with('-') && argv[i].ends_with(".spv") {
                input_path = Some(&argv[i]);
            }
            i += 1;
        }
        let dkey = input_path
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|spv| Self::dedup_key(&spv, argv));
        if let Some(k) = dkey
            && let Ok(g) = self.dedup.lock()
            && let Some(cached) = g.0.get(&k).cloned()
        {
            drop(g);
            if let Some(out) = output_path {
                if std::fs::write(out, &cached).is_ok() {
                    self.stats.spirv_dedup_hits.fetch_add(1, Ordering::Relaxed);
                    return ToolRun::ok();
                }
            } else {
                self.stats.spirv_dedup_hits.fetch_add(1, Ordering::Relaxed);
                return ToolRun {
                    rc: 0,
                    stdout: cached,
                    stderr: String::new(),
                };
            }
        }
        let t = std::time::Instant::now();
        let r = self.inner.spirv_cross(argv);
        self.stats.spirv_calls.fetch_add(1, Ordering::Relaxed);
        self.stats
            .spirv_ns
            .fetch_add(t.elapsed().as_nanos() as u64, Ordering::Relaxed);
        if r.rc == 0
            && let Some(k) = dkey
        {
            let msl = match output_path {
                Some(out) => std::fs::read_to_string(out).ok(),
                None => Some(r.stdout.clone()),
            };
            if let Some(text) = msl
                && let Ok(mut g) = self.dedup.lock()
                && g.0.len() < DEDUP_CAP
                && g.1.saturating_add(text.len()) <= DEDUP_MAX_BYTES
            {
                let len = text.len();
                if g.0.insert(k, text).is_none() {
                    g.1 += len;
                }
            }
        }
        r
    }
    fn xlate_mem(&self, jobs_json: &str, codes: &[(&str, &[u8])]) -> Option<MemXlateResult> {
        let t = std::time::Instant::now();
        let r = self.inner.xlate_mem(jobs_json, codes)?;
        self.stats.xlate_calls.fetch_add(1, Ordering::Relaxed);
        self.stats
            .xlate_ns
            .fetch_add(t.elapsed().as_nanos() as u64, Ordering::Relaxed);
        Some(r)
    }
    fn spirv_cross_mem(&self, spv: &[u8], argv: &[String]) -> Option<ToolRun> {
        let dkey = Self::dedup_key(spv, argv);
        if let Some(k) = dkey
            && let Ok(g) = self.dedup.lock()
            && let Some(cached) = g.0.get(&k)
        {
            self.stats.spirv_dedup_hits.fetch_add(1, Ordering::Relaxed);
            return Some(ToolRun {
                rc: 0,
                stdout: cached.clone(),
                stderr: String::new(),
            });
        }
        let t = std::time::Instant::now();
        let r = self.inner.spirv_cross_mem(spv, argv)?;
        self.stats.spirv_calls.fetch_add(1, Ordering::Relaxed);
        self.stats
            .spirv_ns
            .fetch_add(t.elapsed().as_nanos() as u64, Ordering::Relaxed);
        if r.rc == 0
            && let Some(k) = dkey
            && let Ok(mut g) = self.dedup.lock()
            && g.0.len() < DEDUP_CAP
            && g.1.saturating_add(r.stdout.len()) <= DEDUP_MAX_BYTES
        {
            let len = r.stdout.len();
            if g.0.insert(k, r.stdout.clone()).is_none() {
                g.1 += len;
            }
        }
        Some(r)
    }
    fn supports_in_memory(&self) -> bool {
        self.inner.supports_in_memory()
    }
}

#[cfg(feature = "host-tools")]
pub use process::ProcessTools;

#[cfg(feature = "host-tools")]
mod process {
    use super::*;
    use std::path::PathBuf;
    use std::process::Command;

    /// The engine's native tools as child processes (`dm/gfx/tools/dmsh_xlate_bin/dmsh_xlate`, `spirv_cross_bin/spirv-cross`). Mac only: iOS has no process API, the app passes callbacks.
    #[derive(Clone, Debug)]
    pub struct ProcessTools {
        pub xlate_bin: PathBuf,
        pub spirv_cross_bin: PathBuf,
    }

    impl ProcessTools {
        pub fn new(xlate_bin: impl Into<PathBuf>, spirv_cross_bin: impl Into<PathBuf>) -> Self {
            ProcessTools {
                xlate_bin: xlate_bin.into(),
                spirv_cross_bin: spirv_cross_bin.into(),
            }
        }

        /// `<engine>/dm/gfx/tools/{dmsh_xlate_bin/dmsh_xlate, spirv_cross_bin/spirv-cross}`
        pub fn in_engine(engine: &std::path::Path) -> Self {
            let t = engine.join("dm").join("gfx").join("tools");
            ProcessTools::new(
                t.join("dmsh_xlate_bin").join("dmsh_xlate"),
                t.join("spirv_cross_bin").join("spirv-cross"),
            )
        }

        fn run(bin: &std::path::Path, argv: &[String]) -> ToolRun {
            match Command::new(bin).args(argv).output() {
                Ok(o) => {
                    use std::os::unix::process::ExitStatusExt;
                    let rc = o
                        .status
                        .code()
                        .unwrap_or_else(|| -o.status.signal().unwrap_or(1));
                    ToolRun {
                        rc,
                        stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
                        stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
                    }
                }
                Err(e) => ToolRun::fail(127, format!("{}: {e}", bin.display())),
            }
        }
    }

    impl ShaderTools for ProcessTools {
        fn xlate(&self, argv: &[String]) -> ToolRun {
            Self::run(&self.xlate_bin, argv)
        }
        fn spirv_cross(&self, argv: &[String]) -> ToolRun {
            Self::run(&self.spirv_cross_bin, argv)
        }
    }
}
