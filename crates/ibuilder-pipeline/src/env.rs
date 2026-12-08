//! The environment the engine's host reads (`getenv("DM_SAVE")`, `DM_NVN_SHMAP`, ...). The Python chain mutated `os.environ`; here every
//! read and write goes through `Env`, so the chain is testable and thread-safe, and the process environment is touched exactly once, by
//! `ProcessEnv::commit()` right before the boot (the host is C code in this process and only sees the real environment).
//! `std::env::set_var` is `unsafe` in edition 2024 (it races with `getenv` on other threads); `commit` runs where the app is not
//! multi-threaded in the host's sense -- before the guest starts -- and is the one place that does it (`sys::setenv`).

use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};

/// Typed Rust-internal build options previously passed from Swift via `setenv("IBUILDER_*", ...)`.
/// Kept in memory so the iOS app never mutates POSIX `environ` for Rust-only switches; falls back
/// to `std::env::var` when unset (Mac CLI / standalone tools).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildConfig {
    pub romfs_source: bool,
    pub build_gentle: bool,
    pub build_gentle_live: bool,
    pub adaptive_thermal: bool,
    pub fast_boot: String,
    pub shader_carve: String,
    pub msl_minify: bool,
    pub lib_dedup: bool,
    pub single_file_cas: bool,
    pub air_emit: Option<bool>,
    pub shader_pull: bool,
    pub apple_silicon_turbo: bool,
}

impl BuildConfig {
    /// Returns the typed value for one of the 12 Rust-internal `IBUILDER_*` keys, or `None`
    /// when that key is explicitly unset (e.g. `romfs_source = false` or `air_emit = None`).
    pub fn get(&self, name: &str) -> Option<String> {
        let bit = |b: bool| Some(if b { "1" } else { "0" }.to_string());
        match name {
            "IBUILDER_ROMFS_SOURCE" => self.romfs_source.then(|| "1".to_string()),
            "IBUILDER_BUILD_GENTLE" => bit(self.build_gentle),
            "IBUILDER_BUILD_GENTLE_LIVE" => bit(self.build_gentle_live),
            "IBUILDER_ADAPTIVE_THERMAL" => bit(self.adaptive_thermal),
            "IBUILDER_FAST_BOOT" => Some(self.fast_boot.clone()),
            "IBUILDER_SHADER_CARVE" => Some(self.shader_carve.clone()),
            "IBUILDER_MSL_MINIFY" => bit(self.msl_minify),
            "IBUILDER_LIB_DEDUP" => bit(self.lib_dedup),
            "IBUILDER_SINGLE_FILE_CAS" => bit(self.single_file_cas),
            "IBUILDER_AIR_EMIT" => self.air_emit.map(|b| if b { "1" } else { "0" }.to_string()),
            "IBUILDER_SHADER_PULL" => bit(self.shader_pull),
            "IBUILDER_APPLE_SILICON_TURBO" => bit(self.apple_silicon_turbo),
            _ => None,
        }
    }

    pub fn is_internal_key(name: &str) -> bool {
        matches!(
            name,
            "IBUILDER_ROMFS_SOURCE"
                | "IBUILDER_BUILD_GENTLE"
                | "IBUILDER_BUILD_GENTLE_LIVE"
                | "IBUILDER_ADAPTIVE_THERMAL"
                | "IBUILDER_FAST_BOOT"
                | "IBUILDER_SHADER_CARVE"
                | "IBUILDER_MSL_MINIFY"
                | "IBUILDER_LIB_DEDUP"
                | "IBUILDER_SINGLE_FILE_CAS"
                | "IBUILDER_AIR_EMIT"
                | "IBUILDER_SHADER_PULL"
                | "IBUILDER_APPLE_SILICON_TURBO"
        )
    }
}

fn build_config_slot() -> &'static Mutex<Option<BuildConfig>> {
    static CELL: OnceLock<Mutex<Option<BuildConfig>>> = OnceLock::new();
    CELL.get_or_init(|| Mutex::new(None))
}

/// Set the process-wide typed Rust build options (called from Swift before starting a build).
pub fn set_build_config(cfg: BuildConfig) {
    *build_config_slot()
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(cfg);
}

/// Clear the typed build options (returns to `std::env` fallback; used in tests).
pub fn clear_build_config() {
    *build_config_slot()
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = None;
}

/// Current typed build options, if the host app registered them via FFI.
pub fn build_config() -> Option<BuildConfig> {
    build_config_slot()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// Read a Rust-internal `IBUILDER_*` option: from [`build_config`] when registered (never touching
/// POSIX `environ`), else from `std::env::var` (Mac CLI / standalone tools).
pub fn rust_option(name: &str) -> Option<String> {
    if BuildConfig::is_internal_key(name)
        && let Some(cfg) = build_config()
    {
        return cfg.get(name);
    }
    std::env::var(name).ok()
}

pub trait Env: Send + Sync {
    /// `os.environ.get(name)`: `None` when unset; a set-but-empty variable is `Some("")` (Python distinguishes it too).
    fn get(&self, name: &str) -> Option<String>;
    fn set(&self, name: &str, value: &str);
    fn remove(&self, name: &str);
    /// Make what was set visible to C code in this process (the host's `getenv`). A no-op for environments that are only maps.
    fn commit(&self) {}
    /// Python's `if os.environ.get(name):`
    fn truthy(&self, name: &str) -> bool {
        self.get(name).map(|v| !v.is_empty()).unwrap_or(false)
    }
}

/// An environment that is only a map (tests; a CLI that does not boot).
#[derive(Default)]
pub struct MapEnv(Mutex<BTreeMap<String, String>>);

impl MapEnv {
    pub fn new() -> MapEnv {
        MapEnv::default()
    }
    pub fn with(pairs: &[(&str, &str)]) -> MapEnv {
        let e = MapEnv::new();
        for (k, v) in pairs {
            e.set(k, v);
        }
        e
    }
    pub fn snapshot(&self) -> BTreeMap<String, String> {
        self.0.lock().unwrap().clone()
    }
}

impl Env for MapEnv {
    fn get(&self, name: &str) -> Option<String> {
        self.0.lock().unwrap().get(name).cloned()
    }
    fn set(&self, name: &str, value: &str) {
        self.0
            .lock()
            .unwrap()
            .insert(name.to_string(), value.to_string());
    }
    fn remove(&self, name: &str) {
        self.0.lock().unwrap().remove(name);
    }
}

/// The process environment, written immediately (for the code that runs before any overlay exists: the early address-space reservation).
pub struct RealEnv;

impl Env for RealEnv {
    fn get(&self, name: &str) -> Option<String> {
        std::env::var_os(name).map(|v| v.to_string_lossy().into_owned())
    }
    fn set(&self, name: &str, value: &str) {
        crate::sys::setenv(name, value);
    }
    fn remove(&self, name: &str) {
        crate::sys::unsetenv(name);
    }
}

/// What the process environment held, before a boot first changed it, for every variable the boot set or removed (`ProcessEnv::commit`, the boot's own `sys::setenv`):
/// `None` = unset. A game's boot leaves its `DM_*` in the process; after an in-process quit the app keeps running, and a build or a shader preparation that follows read the
/// last game's `DM_NVN_SHMAP`, `DM_PSO_NOWAIT`... as « already set » ([`restore_boot_env`] puts them back).
static BEFORE_BOOT: Mutex<BTreeMap<String, Option<String>>> = Mutex::new(BTreeMap::new());

/// Remember what `name` holds now, unless an earlier change of it is already remembered: call right before the process environment is changed for a boot.
pub fn note_before_boot(name: &str) {
    let mut b = BEFORE_BOOT.lock().unwrap_or_else(|e| e.into_inner());
    b.entry(name.to_string())
        .or_insert_with(|| std::env::var_os(name).map(|v| v.to_string_lossy().into_owned()));
}

/// Put back what the boot changed (after the host was torn down in this process): returns how many variables were restored.
pub fn restore_boot_env() -> usize {
    restore_boot_env_where(|_| true)
}

fn restore_boot_env_where(which: impl Fn(&str) -> bool) -> usize {
    let taken: Vec<(String, Option<String>)> = {
        let mut b = BEFORE_BOOT.lock().unwrap_or_else(|e| e.into_inner());
        let keys: Vec<String> = b.keys().filter(|k| which(k)).cloned().collect();
        keys.into_iter()
            .filter_map(|k| b.remove_entry(&k))
            .collect()
    };
    for (k, v) in &taken {
        match v {
            Some(v) => crate::sys::setenv(k, v),
            None => crate::sys::unsetenv(k),
        }
    }
    taken.len()
}

/// The real process environment as a base, with the chain's writes held in an overlay until `commit`.
#[derive(Default)]
pub struct ProcessEnv {
    overlay: Mutex<BTreeMap<String, Option<String>>>,
}

impl ProcessEnv {
    pub fn new() -> ProcessEnv {
        ProcessEnv::default()
    }
    /// What the chain changed so far (`None` = removed).
    pub fn changes(&self) -> Vec<(String, Option<String>)> {
        self.overlay
            .lock()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }
    /// Apply the overlay to the process environment (what `os.environ[...] = ...` did immediately). Call before the guest boots.
    /// Rust-internal `BuildConfig` keys (`IBUILDER_*`) are never committed to POSIX `environ`.
    pub fn commit(&self) {
        let mut o = self.overlay.lock().unwrap();
        for (k, v) in o.iter() {
            if BuildConfig::is_internal_key(k) {
                continue;
            }
            note_before_boot(k);
            match v {
                Some(v) => crate::sys::setenv(k, v),
                None => crate::sys::unsetenv(k),
            }
        }
        o.clear();
    }
}

impl Env for ProcessEnv {
    fn get(&self, name: &str) -> Option<String> {
        if let Some(v) = self.overlay.lock().unwrap().get(name) {
            return v.clone();
        }
        if BuildConfig::is_internal_key(name)
            && let Some(cfg) = build_config()
        {
            return cfg.get(name);
        }
        std::env::var_os(name).map(|v| v.to_string_lossy().into_owned())
    }
    fn set(&self, name: &str, value: &str) {
        self.overlay
            .lock()
            .unwrap()
            .insert(name.to_string(), Some(value.to_string()));
    }
    fn remove(&self, name: &str) {
        self.overlay.lock().unwrap().insert(name.to_string(), None);
    }
    fn commit(&self) {
        ProcessEnv::commit(self);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_boot_set_is_put_back_after_an_in_process_quit() {
        let (a, b) = ("IBNX_TEST_BOOT_ENV_A", "IBNX_TEST_BOOT_ENV_B");
        crate::sys::setenv(a, "before");
        crate::sys::unsetenv(b);
        let e = ProcessEnv::new();
        e.set(a, "game");
        e.set(b, "game");
        e.commit();
        note_before_boot(a); // a second change keeps the first value
        crate::sys::setenv(a, "again");
        assert_eq!(std::env::var(a).as_deref(), Ok("again"));
        assert_eq!(restore_boot_env_where(|k| k == a || k == b), 2); // only this test's: other tests commit in parallel
        assert_eq!(std::env::var(a).as_deref(), Ok("before"));
        assert!(std::env::var_os(b).is_none());
        crate::sys::unsetenv(a);
    }

    #[test]
    fn map_env_distinguishes_unset_from_empty() {
        let e = MapEnv::new();
        assert_eq!(e.get("DM_X"), None);
        e.set("DM_X", "");
        assert_eq!(e.get("DM_X"), Some(String::new()));
        assert!(
            !e.truthy("DM_X"),
            "an empty value is falsy, as in `if os.environ.get(...)`"
        );
        e.set("DM_X", "1");
        assert!(e.truthy("DM_X"));
        e.remove("DM_X");
        assert_eq!(e.get("DM_X"), None);
    }

    #[test]
    fn process_env_overlay_wins_and_commits() {
        let e = ProcessEnv::new();
        let name = "IBUILDER_PIPELINE_TEST_OVERLAY";
        assert_eq!(e.get(name), None);
        e.set(name, "a");
        assert_eq!(e.get(name), Some("a".into()));
        assert!(
            std::env::var_os(name).is_none(),
            "nothing reaches the process until commit()"
        );
        e.commit();
        assert_eq!(std::env::var(name).unwrap(), "a");
        e.remove(name);
        e.commit();
        assert!(std::env::var_os(name).is_none());
    }

    #[test]
    fn build_config_supplies_rust_options_without_mutating_posix_environ() {
        let cfg = BuildConfig {
            romfs_source: true,
            build_gentle: true,
            build_gentle_live: true,
            adaptive_thermal: true,
            fast_boot: "seen".into(),
            shader_carve: "fallback".into(),
            msl_minify: true,
            lib_dedup: false,
            single_file_cas: true,
            air_emit: None,
            shader_pull: true,
            apple_silicon_turbo: true,
        };
        set_build_config(cfg);
        let e = ProcessEnv::new();
        assert_eq!(e.get("IBUILDER_ROMFS_SOURCE").as_deref(), Some("1"));
        assert_eq!(e.get("IBUILDER_BUILD_GENTLE").as_deref(), Some("1"));
        assert_eq!(e.get("IBUILDER_FAST_BOOT").as_deref(), Some("seen"));
        assert_eq!(e.get("IBUILDER_SHADER_CARVE").as_deref(), Some("fallback"));
        assert_eq!(e.get("IBUILDER_LIB_DEDUP").as_deref(), Some("0"));
        assert_eq!(e.get("IBUILDER_AIR_EMIT"), None);
        assert_eq!(rust_option("IBUILDER_SHADER_PULL").as_deref(), Some("1"));
        assert_eq!(
            rust_option("IBUILDER_APPLE_SILICON_TURBO").as_deref(),
            Some("1")
        );
        // Even if written into the overlay, commit() never pushes Rust-internal BuildConfig keys into POSIX environ.
        e.set("IBUILDER_APPLE_SILICON_TURBO", "1");
        e.commit();
        assert!(std::env::var_os("IBUILDER_APPLE_SILICON_TURBO").is_none());
        clear_build_config();
    }
}
