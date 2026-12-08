//! Helpers for tests (this crate's and the dependants'): a temp folder that lives under the cargo target dir (never bare /tmp or $TMPDIR),
//! a `write` that makes parents, and fake memory sources. Compiled into the library because the integration tests and the other crates use it;
//! it adds no dependencies and nothing here runs in the shipped app.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// A directory removed on drop. Created under `$IBUILDER_TEST_TMP`, else next to the test executable (inside CARGO_TARGET_DIR).
pub struct TempDir {
    path: PathBuf,
}

impl TempDir {
    pub fn new(tag: &str) -> TempDir {
        let base = std::env::var_os("IBUILDER_TEST_TMP")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                let exe = std::env::current_exe().expect("current_exe");
                // <target>/<profile>/deps/<exe>  ->  <target>/<profile>/ibuilder-test-tmp
                exe.parent()
                    .and_then(|p| p.parent())
                    .unwrap_or(Path::new("."))
                    .join("ibuilder-test-tmp")
            });
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0);
        let path = base.join(format!("{tag}-{}-{n}-{nanos}", std::process::id()));
        fs::create_dir_all(&path).expect("create temp dir");
        TempDir { path }
    }
    pub fn path(&self) -> &Path {
        &self.path
    }
    pub fn join(&self, p: impl AsRef<Path>) -> PathBuf {
        self.path.join(p)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Write `text` to `path`, making parent folders.
pub fn write(path: impl AsRef<Path>, text: impl AsRef<[u8]>) {
    let path = path.as_ref();
    if let Some(p) = path.parent() {
        fs::create_dir_all(p).unwrap();
    }
    fs::write(path, text).unwrap();
}

/// Set a file's modification time (seconds since the epoch).
pub fn set_mtime(path: impl AsRef<Path>, secs: u64) {
    let f = fs::OpenOptions::new()
        .write(true)
        .open(path.as_ref())
        .unwrap();
    f.set_modified(UNIX_EPOCH + std::time::Duration::from_secs(secs))
        .unwrap();
}

// ---- property checks: a seeded generator and a runner (AGENTS.md "Tests d'équivalence et matriciels") -----------------------------------
//
// No dependency: a SplitMix64 stream is enough to draw on-disk states, and a seed printed on failure replays the case exactly. The contract tests
// (`tests/contract_equivalence.rs` here, `tests/export_contract.rs` in ibuilder-ffi) draw a state per seed, run the PREDICTOR on it, run the REAL operation on the
// same state, and compare.

/// A deterministic generator (SplitMix64): the same seed draws the same state on every machine.
#[derive(Clone, Debug)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng(seed ^ 0x9E37_79B9_7F4A_7C15)
    }
    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    /// `0..n` (`n > 0`)
    pub fn below(&mut self, n: u64) -> u64 {
        self.next_u64() % n.max(1)
    }
    /// `lo..=hi`
    pub fn range(&mut self, lo: u64, hi: u64) -> u64 {
        lo + self.below(hi - lo + 1)
    }
    /// true with probability `num / den`
    pub fn chance(&mut self, num: u64, den: u64) -> bool {
        self.below(den) < num
    }
    pub fn coin(&mut self) -> bool {
        self.chance(1, 2)
    }
    pub fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len() as u64) as usize]
    }
}

/// How many seeds a property runs: `IBUILDER_PROP_CASES` when set (a long soak), else `default`.
pub fn prop_cases(default: u64) -> u64 {
    std::env::var("IBUILDER_PROP_CASES")
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(default)
}

/// Runs `case(rng, seed)` for seeds `0..prop_cases(cases)` (or the one seed of `IBUILDER_PROP_SEED`, to replay a failure) and panics with every failing
/// seed's message (the first few in full): a divergence names the seed that reproduces it.
pub fn prop_check(
    name: &str,
    cases: u64,
    mut case: impl FnMut(&mut Rng, u64) -> Result<(), String>,
) {
    let seeds: Vec<u64> = match std::env::var("IBUILDER_PROP_SEED")
        .ok()
        .and_then(|v| v.trim().parse().ok())
    {
        Some(s) => vec![s],
        None => (0..prop_cases(cases)).collect(),
    };
    let mut failures: Vec<(u64, String)> = Vec::new();
    for &seed in &seeds {
        let mut rng = Rng::new(seed ^ fnv1a(name.as_bytes()));
        if let Err(why) = case(&mut rng, seed) {
            failures.push((seed, why));
        }
    }
    if !failures.is_empty() {
        let shown: Vec<String> = failures
            .iter()
            .take(5)
            .map(|(s, w)| format!("  seed {s} (IBUILDER_PROP_SEED={s}): {w}"))
            .collect();
        panic!(
            "property `{name}`: {} of {} seeds diverge\n{}",
            failures.len(),
            seeds.len(),
            shown.join("\n")
        );
    }
}

fn fnv1a(b: &[u8]) -> u64 {
    b.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &c| {
        (h ^ c as u64).wrapping_mul(0x0100_0000_01b3)
    })
}

/// A recursive copy of `src` into `dst` (files and folders; a symbolic link is made again as a link): the real operation runs on the copy, the predictor on the
/// original, so neither sees the other's writes.
pub fn copy_tree(src: &Path, dst: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dst)?;
    for e in fs::read_dir(src)? {
        let e = e?;
        let (from, to) = (e.path(), dst.join(e.file_name()));
        let ft = fs::symlink_metadata(&from)?.file_type();
        if ft.is_symlink() {
            #[cfg(unix)]
            std::os::unix::fs::symlink(fs::read_link(&from)?, &to)?;
        } else if ft.is_dir() {
            copy_tree(&from, &to)?;
        } else {
            fs::copy(&from, &to)?;
        }
    }
    Ok(())
}

/// Every path under `root` with its kind and bytes, sorted: two equal listings are two equal trees. A predictor is checked to leave its state as it found it
/// with this (it runs first, on the very state the real operation then changes).
pub fn tree_listing(root: &Path) -> Vec<(String, Vec<u8>)> {
    fn rec(base: &Path, dir: &Path, out: &mut Vec<(String, Vec<u8>)>) {
        let Ok(rd) = fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let p = e.path();
            let rel = p
                .strip_prefix(base)
                .unwrap_or(&p)
                .to_string_lossy()
                .into_owned();
            match fs::symlink_metadata(&p) {
                Ok(m) if m.file_type().is_symlink() => out.push((
                    format!(
                        "{rel} -> {}",
                        fs::read_link(&p)
                            .map(|l| l.display().to_string())
                            .unwrap_or_default()
                    ),
                    Vec::new(),
                )),
                Ok(m) if m.is_dir() => {
                    out.push((format!("{rel}/"), Vec::new()));
                    rec(base, &p, out);
                }
                Ok(_) => out.push((rel, fs::read(&p).unwrap_or_default())),
                Err(_) => {}
            }
        }
    }
    let mut out = Vec::new();
    rec(root, root, &mut out);
    out.sort();
    out
}
