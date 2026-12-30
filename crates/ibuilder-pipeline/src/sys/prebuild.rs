//! Post-build pipeline prebuild using the engine's `mtl_pso_prebuild_tool()` (in-process `dlopen`,
//! followed by marking the host spent so the player closes and reopens the app before playing).
//!
//! Runs ONLY after the build itself is complete and stamped (`gameapp.framework` + `BuildSlots`):
//! if iOS terminates the app while pipelines are being built, the game remains built and ready.
//! Only one preparation per app open (`boot::host_spent()`): subsequent builds skip it and their
//! games prepare pipelines at first launch.

use crate::ctx::Ctx;
use crate::markers::{framework_is_export_only, framework_requires_jit};
use crate::preflight::PROVISIONAL_HEAD;
use crate::profile::{active_profile, table_dir};
use crate::sys::{self, boot, fwload, redirect};
use crate::tsv::last_guest_run;
use crate::util::is_file;
use std::ffi::{CStr, CString, c_int, c_void};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::sync::{Mutex, PoisonError};

/// Return codes of `run_prebuild_after_build` / `ibuilder_prebuild_pipelines`.
pub const PREBUILD_DONE: i32 = 0;
pub const PREBUILD_STOPPED: i32 = 1;
pub const PREBUILD_SKIPPED_SPENT: i32 = 2;
pub const PREBUILD_SKIPPED_DEPTH: i32 = 3;
pub const PREBUILD_SKIPPED_NO_INPUTS: i32 = 4;
pub const PREBUILD_SKIPPED_UNLOADABLE: i32 = 5;
/// Stopped before `dlopen` loaded the game framework (host was NOT spent; reopening the app is not required).
pub const PREBUILD_STOPPED_BEFORE_LOAD: i32 = 6;
pub const PREBUILD_FAILED: i32 = -1;

type PrebuildToolFn = unsafe extern "C" fn() -> c_int;
type WarmStopFn = unsafe extern "C" fn();
type GfxSuspendFn = unsafe extern "C" fn(c_int);
type PrebuildProgressFn = unsafe extern "C" fn(*mut c_int, *mut c_int);

static PREBUILD_ACTIVE: AtomicBool = AtomicBool::new(false);
static PREBUILD_STOP_REQUESTED: AtomicBool = AtomicBool::new(false);
static PREBUILD_SUSPEND_WANTED: AtomicBool = AtomicBool::new(false);
/// Held around every call into the host's `dm_gfx_suspend`.
static PREBUILD_SUSPEND_APPLY: Mutex<()> = Mutex::new(());
static PREBUILD_STOP_FN: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static PREBUILD_SUSPEND_FN: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static PREBUILD_PROGRESS_FN: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

/// Parses an explicit `depth_mode` row (`zero` or `gl`) from the text of a `game.tsv` file.
fn explicit_depth_mode_in_text(text: &str) -> Option<String> {
    let mut found: Option<String> = None;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut cols = line.split('\t');
        let Some(k) = cols.next().map(str::trim) else {
            continue;
        };
        if k != "depth_mode" {
            continue;
        }
        let val = cols.next().map(str::trim).unwrap_or("");
        if val == "zero" || val == "gl" {
            found = Some(val.to_string());
        }
    }
    found
}

/// Parses the last `[nvn] depth mode near=0` or `near=-w` line logged by the game in `run`
/// (same grammar as `crate::profile::depth_signal`). Returns `"zero"` or `"gl"`, or `None`
/// when the log has no depth-mode call from the game.
pub fn learned_depth_mode_in_log(run: &str) -> Option<&'static str> {
    const P: &str = "[nvn] depth mode near=";
    let mut last: Option<&'static str> = None;
    let mut from = 0;
    while let Some(i) = run[from..].find(P) {
        let s = from + i + P.len();
        let rest = &run[s..];
        let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_' || c == b'-';
        if rest.starts_with('0') && !rest.as_bytes().get(1).is_some_and(|c| word(*c)) {
            last = Some("zero");
        } else if rest.starts_with("-w") && !rest.as_bytes().get(2).is_some_and(|c| word(*c)) {
            last = Some("gl");
        }
        from = s;
    }
    last
}

/// Resolves the depth mode (`"zero"` or `"gl"`) from a single `game.tsv` file:
/// - Explicit `depth_mode` row (`zero` or `gl`) -> that value (covers both supplied tables and
///   device-learned rows appended by `apply_heap_check` into `profile-derived/<tid>/game.tsv`).
/// - Hand-written / supplied `game.tsv` (does NOT start with `PROVISIONAL_HEAD`) without the row
///   -> `"gl"`, matching nxnative (`dm/games/README.md`, `pso_offline.py`, `profile.rs`).
/// - Provisional `game.tsv` derived by our build (`PROVISIONAL_HEAD`) without the row -> `None`
///   (unknown: skip prebuild and let the first launch learn it).
pub fn depth_mode_from_game_tsv(game_tsv: &Path) -> Option<String> {
    let text = fs::read_to_string(game_tsv).ok()?;
    if let Some(explicit) = explicit_depth_mode_in_text(&text) {
        return Some(explicit);
    }
    if text.starts_with(PROVISIONAL_HEAD) {
        return None;
    }
    Some("gl".to_string())
}

/// Resolves the depth mode (`"zero"` or `"gl"`) to pass to `mtl_pso_prebuild_tool()`:
/// 1. Learned mode from a previous launch (`last_guest_run` `[nvn] depth mode near=...`) wins.
/// 2. Explicit `depth_mode` persisted in `Documents/profile-derived/<tid>/game.tsv` (e.g. by
///    `apply_heap_check`, even if the guest log was later cleared) wins over the base table.
/// 3. Resolved game table (`table_dir`: derived, bundle, upstream cache): explicit row, or `"gl"`
///    when the table is supplied (hand-written), or `None` when it is provisional without a row.
/// 4. Fallback to `game.tsv` beside the active `profile.tsv` with the same rule.
pub fn resolve_depth_mode(ctx: &Ctx) -> Option<String> {
    if let Some(tid) = ctx.title_id() {
        let run = last_guest_run(&ctx.docs.guest_log(), &tid);
        if let Some(learned) = learned_depth_mode_in_log(&run) {
            return Some(learned.to_string());
        }
        let derived = ctx.docs.derived_dir(&tid).join("game.tsv");
        if let Ok(text) = fs::read_to_string(&derived)
            && let Some(explicit) = explicit_depth_mode_in_text(&text)
        {
            return Some(explicit);
        }
        if let Some(dir) = table_dir(ctx, &tid) {
            return depth_mode_from_game_tsv(&dir.join("game.tsv"));
        }
    }
    let prof = active_profile(ctx);
    if let Some(parent) = prof.parent() {
        return depth_mode_from_game_tsv(&parent.join("game.tsv"));
    }
    None
}

/// Maps the launch `DM_PSO_PREBUILD` setting (e.g. `"0"` from Éco / Mémoire or 8 Go presets,
/// or an explicit user `env.txt`) to the tool value: `"tool-lists"` builds prewarm lists without
/// guessed pairs, `"tool"` builds both pairs and lists.
pub fn resolve_tool_mode(dm_pso_prebuild: Option<&str>) -> &'static str {
    match dm_pso_prebuild.map(str::trim) {
        Some("0") => "tool-lists",
        _ => "tool",
    }
}

/// True when `shader_pairs.tsv` contains at least one real prebuild pair line (ignoring comments,
/// empty lines, headers, and `# cover` sections).
fn has_real_pairs(path: &Path) -> bool {
    let Ok(text) = fs::read_to_string(path) else {
        return false;
    };
    let mut in_cover = false;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('#') {
            let lower = line.to_ascii_lowercase();
            if lower.contains("cover") {
                in_cover = true;
            } else if lower.contains("pair") {
                in_cover = false;
            }
            continue;
        }
        if in_cover {
            continue;
        }
        if line.starts_with("vs\t") || line.starts_with("vertex\t") {
            continue;
        }
        if line.contains('\t') {
            return true;
        }
    }
    false
}

/// True when there is at least one prewarm list (`pso_manifest.tsv[.gz]`, `pso_user.tsv`) or
/// pair list (`shader_pairs.tsv` with real pairs, `pso_pairs.tsv`) for `mtl_pso_prebuild_tool` to build.
pub fn has_prebuild_inputs(shmap: &Path, save_dir: Option<&Path>, lists_only: bool) -> bool {
    if let Some(dir) = shmap.parent() {
        if is_file(&dir.join("pso_manifest.tsv.gz")) || is_file(&dir.join("pso_manifest.tsv")) {
            return true;
        }
        if !lists_only
            && (is_file(&dir.join("pso_pairs.tsv"))
                || has_real_pairs(&dir.join("shader_pairs.tsv")))
        {
            return true;
        }
    }
    if let Some(save) = save_dir
        && let Some(parent) = save.parent()
        && is_file(&parent.join("pso_user.tsv"))
    {
        return true;
    }
    false
}

/// Snapshots the one-shot launch handoff files consumed or rewritten by `prepare_boot`
/// (`Documents/program.bin`, `Documents/program.owner`, `Documents/launch_param.bin`,
/// `Documents/games/<TID>/restart_param.bin`, `Documents/games/<TID>/launch_param.bin`),
/// runs `prepare_boot(ctx)`, and immediately restores every file to its exact prior state
/// (contents or absence) so the next real launch sees the player's chosen program and
/// launch parameters intact even if iOS terminates the app mid-prebuild.
pub fn prepare_boot_preserving_handoff(ctx: &mut Ctx) {
    let mut paths = vec![
        ctx.docs.root().join(crate::boot::PROGRAM_BIN),
        ctx.docs.root().join(crate::boot::PROGRAM_OWNER),
        ctx.docs.root().join(crate::boot::LAUNCH_PARAM_BIN),
    ];
    if let Some(tid) = ctx.title_id() {
        let game_dir = ctx.docs.game_dir(&tid);
        paths.push(game_dir.join("restart_param.bin"));
        paths.push(game_dir.join("launch_param.bin"));
    }
    let snapshots: Vec<(PathBuf, Option<Vec<u8>>)> = paths
        .into_iter()
        .map(|p| {
            let data = fs::read(&p).ok();
            (p, data)
        })
        .collect();
    struct RestoreGuard(Vec<(PathBuf, Option<Vec<u8>>)>);
    impl Drop for RestoreGuard {
        fn drop(&mut self) {
            for (path, data) in &self.0 {
                match data {
                    Some(bytes) => {
                        let _ = crate::util::write_atomic(path, bytes);
                    }
                    None => {
                        let _ = fs::remove_file(path);
                    }
                }
            }
        }
    }
    let _restore = RestoreGuard(snapshots);
    crate::boot::prepare_boot(ctx);
}

/// Requests an orderly stop of an in-flight or starting `mtl_pso_prebuild_tool()` run.
/// Always latches the stop request even if `PREBUILD_STOP_FN` is not published yet (so an early
/// tap during `prepare_boot` or `dlopen` is never lost), and immediately calls `mtl_warm_stop()`
/// once the host symbol is attached.
pub fn stop_prebuild() -> bool {
    PREBUILD_STOP_REQUESTED.store(true, Ordering::SeqCst);
    let p = PREBUILD_STOP_FN.load(Ordering::SeqCst);
    if !p.is_null() {
        // SAFETY: `p` is the loaded host's `void mtl_warm_stop(void)`.
        unsafe { std::mem::transmute::<*mut c_void, WarmStopFn>(p)() };
        return true;
    }
    PREBUILD_ACTIVE.load(Ordering::SeqCst)
}

/// Forwards app background / foreground transitions to `dm_gfx_suspend(1/0)` while
/// `mtl_pso_prebuild_tool()` is running, and remembers the desired state so an app already in the
/// background when prebuild starts still suspends the engine immediately upon attaching the hook.
pub fn suspend_prebuild(suspended: bool) {
    PREBUILD_SUSPEND_WANTED.store(suspended, Ordering::SeqCst);
    let p = PREBUILD_SUSPEND_FN.load(Ordering::SeqCst);
    if !p.is_null() {
        apply_wanted_suspend(p, false);
    }
}

/// Calls the host's `dm_gfx_suspend` with the LAST wanted state, one caller at a time: a resume
/// that arrives while `dm_gfx_suspend(1)` is still running is applied after it, never before.
fn apply_wanted_suspend(p: *mut c_void, only_if_suspended: bool) {
    let _one = PREBUILD_SUSPEND_APPLY
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let suspended = PREBUILD_SUSPEND_WANTED.load(Ordering::SeqCst);
    if only_if_suspended && !suspended {
        return;
    }
    // SAFETY: `p` is the loaded host's `void dm_gfx_suspend(int)`.
    unsafe { std::mem::transmute::<*mut c_void, GfxSuspendFn>(p)(c_int::from(suspended)) };
}

/// Reads lock-free `(done, total)` progress from the loaded host's `mtl_pso_prebuild_progress`.
/// Returns `(0, 0)` when no prebuild is active, when the total is not yet known, or when running
/// against an older host that does not export `mtl_pso_prebuild_progress`.
pub fn prebuild_progress() -> (i32, i32) {
    if !PREBUILD_ACTIVE.load(Ordering::SeqCst) {
        return (0, 0);
    }
    let p = PREBUILD_PROGRESS_FN.load(Ordering::Acquire);
    if p.is_null() {
        return (0, 0);
    }
    let mut done: c_int = 0;
    let mut total: c_int = 0;
    // SAFETY: `p` is the loaded host's `void mtl_pso_prebuild_progress(int *, int *)`.
    unsafe { std::mem::transmute::<*mut c_void, PrebuildProgressFn>(p)(&mut done, &mut total) };
    (done.max(0), total.max(0))
}

/// True while `run_prebuild_after_build` is actively executing.
pub fn is_prebuild_active() -> bool {
    PREBUILD_ACTIVE.load(Ordering::SeqCst)
}

/// Publishes the host's stop, suspend, and progress hooks with `SeqCst` symmetry against
/// `stop_prebuild()` / `suspend_prebuild()`, applies any latched background state before starting,
/// skips invoking `tool_ptr` if a stop was already requested, and clears the hooks on exit.
fn execute_prebuild_hooks(
    tool_ptr: *mut c_void,
    stop_ptr: *mut c_void,
    suspend_ptr: *mut c_void,
    progress_ptr: *mut c_void,
) -> (c_int, bool) {
    PREBUILD_STOP_FN.store(stop_ptr, Ordering::SeqCst);
    PREBUILD_SUSPEND_FN.store(suspend_ptr, Ordering::SeqCst);
    PREBUILD_PROGRESS_FN.store(progress_ptr, Ordering::Release);

    if !suspend_ptr.is_null() {
        apply_wanted_suspend(suspend_ptr, true);
    }

    let rc = if PREBUILD_STOP_REQUESTED.load(Ordering::SeqCst) {
        1
    } else {
        // SAFETY: `tool_ptr` is the host's `int mtl_pso_prebuild_tool(void)`.
        unsafe { std::mem::transmute::<*mut c_void, PrebuildToolFn>(tool_ptr)() }
    };
    let stopped = PREBUILD_STOP_REQUESTED.load(Ordering::SeqCst);

    PREBUILD_PROGRESS_FN.store(std::ptr::null_mut(), Ordering::Release);
    PREBUILD_STOP_FN.store(std::ptr::null_mut(), Ordering::SeqCst);
    PREBUILD_SUSPEND_FN.store(std::ptr::null_mut(), Ordering::SeqCst);
    (rc, stopped)
}

fn dlerror_text() -> String {
    // SAFETY: dlerror returns NULL or a NUL-terminated string valid until the next dl* call on this thread.
    unsafe {
        let e = libc::dlerror();
        if e.is_null() {
            "(no message)".to_string()
        } else {
            CStr::from_ptr(e).to_string_lossy().into_owned()
        }
    }
}

/// Runs `mtl_pso_prebuild_tool()` for the just-built game in `ctx`, using the exact same launch
/// environment (`prepare_boot`) so `warm_keys_env_hash` and descriptors match the next launch.
/// Leaves the host marked spent (`boot::host_spent() == true`, `game_in_process() == false`) and
/// restores every modified environment variable (`env::restore_boot_env()`).
pub fn run_prebuild_after_build(ctx: &mut Ctx) -> i32 {
    let log = ctx.chain_log.clone();
    if boot::host_spent() || boot::game_in_process() {
        PREBUILD_STOP_REQUESTED.store(false, Ordering::SeqCst);
        log.line("[gameapp] pipeline prebuild: skipped (host already used in this app session; this game will prepare pipelines at its first launch)");
        return PREBUILD_SKIPPED_SPENT;
    }
    if PREBUILD_ACTIVE.swap(true, Ordering::SeqCst) {
        log.line(
            "[gameapp] pipeline prebuild: skipped (another pipeline prebuild is already running)",
        );
        return PREBUILD_SKIPPED_SPENT;
    }
    struct ActiveGuard;
    impl Drop for ActiveGuard {
        fn drop(&mut self) {
            PREBUILD_PROGRESS_FN.store(std::ptr::null_mut(), Ordering::Release);
            PREBUILD_STOP_FN.store(std::ptr::null_mut(), Ordering::SeqCst);
            PREBUILD_SUSPEND_FN.store(std::ptr::null_mut(), Ordering::SeqCst);
            PREBUILD_STOP_REQUESTED.store(false, Ordering::SeqCst);
            PREBUILD_ACTIVE.store(false, Ordering::SeqCst);
        }
    }
    let _active = ActiveGuard;

    if PREBUILD_STOP_REQUESTED.load(Ordering::SeqCst) {
        log.line("[gameapp] pipeline prebuild: stopped before host load");
        return PREBUILD_STOPPED_BEFORE_LOAD;
    }

    let framework_str = ctx.cfg.get_or("framework_out", "").to_string();
    let framework = PathBuf::from(&framework_str);
    if framework_str.is_empty() || !is_file(&framework) {
        log.line("[gameapp] pipeline prebuild: skipped (no built framework on disk)");
        return PREBUILD_SKIPPED_UNLOADABLE;
    }
    if framework_is_export_only(ctx) {
        log.line("[gameapp] pipeline prebuild: skipped (framework signed ad-hoc for export only)");
        return PREBUILD_SKIPPED_UNLOADABLE;
    }
    if let Some(why) = boot::jit_boot_refusal(framework_requires_jit(ctx), boot::process_has_jit())
    {
        log.line(&format!("[gameapp] pipeline prebuild: skipped ({why})"));
        return PREBUILD_SKIPPED_UNLOADABLE;
    }

    let Some(depth_mode) = resolve_depth_mode(ctx) else {
        log.line("[gameapp] pipeline prebuild: skipped (provisional profile has no known depth_mode yet; pipelines will be prepared on first launch once the game sets its depth mode)");
        return PREBUILD_SKIPPED_DEPTH;
    };

    // Honor `shader_packs` from gameapp.config (e.g. Documents/shaders/classic_v1) before prepare_boot
    // resolves the game's shader pack and sets DM_NVN_SHMAP / DM_MSL_DIR (R15-H1).
    crate::shaderpack::use_config_paths(ctx);

    // Build the exact same environment as a real launch so warm_keys_env_hash and descriptors agree,
    // without consuming one-shot launch handoff files (program.bin, program.owner, restart_param.bin).
    prepare_boot_preserving_handoff(ctx);

    if PREBUILD_STOP_REQUESTED.load(Ordering::SeqCst) {
        log.line("[gameapp] pipeline prebuild: stopped before host load");
        return PREBUILD_STOPPED_BEFORE_LOAD;
    }

    if ctx
        .env
        .get("DM_PSO_PREPARE")
        .is_some_and(|v| v.trim() == "0")
    {
        log.line(
            "[gameapp] pipeline prebuild: skipped (pipeline_prepare_mode=none / DM_PSO_PREPARE=0)",
        );
        return PREBUILD_SKIPPED_NO_INPUTS;
    }

    let no_pairs_head = ctx
        .env
        .get("DM_PSO_PREBUILD_HEAD")
        .is_some_and(|v| v.trim() == "0");
    let tool_mode = if !crate::profile::pso_hybrids_active(ctx) || no_pairs_head {
        "tool-lists"
    } else {
        resolve_tool_mode(ctx.env.get("DM_PSO_PREBUILD").as_deref())
    };
    let lists_only = tool_mode == "tool-lists";
    let shmap = ctx
        .env
        .get("DM_NVN_SHMAP")
        .map(PathBuf::from)
        .unwrap_or_default();
    let save_dir = ctx.env.get("DM_SAVE").map(PathBuf::from);
    if !has_prebuild_inputs(&shmap, save_dir.as_deref(), lists_only) {
        log.line("[gameapp] pipeline prebuild: skipped (no prewarm list or shader pairs to build)");
        return PREBUILD_SKIPPED_NO_INPUTS;
    }

    let profile = active_profile(ctx);
    ctx.env.set("DM_PROFILE", &profile.to_string_lossy());
    ctx.env.set("DM_PSO_PREBUILD", tool_mode);
    if depth_mode == "zero" {
        ctx.env.set("DM_PSO_PREBUILD_DEPTH", "zero");
    } else {
        ctx.env.remove("DM_PSO_PREBUILD_DEPTH");
    }

    let fw_id = fwload::identify(&framework, None);
    if let Some(id) = &fw_id
        && let Err(e) = fwload::check(id)
    {
        log.line(&format!("[gameapp] pipeline prebuild: skipped ({e})"));
        return PREBUILD_SKIPPED_SPENT;
    }
    let Ok(fw_c) = CString::new(framework.as_os_str().as_encoded_bytes()) else {
        log.line("[gameapp] pipeline prebuild: failed (framework path contains NUL)");
        return PREBUILD_FAILED;
    };

    if PREBUILD_STOP_REQUESTED.load(Ordering::SeqCst) {
        log.line("[gameapp] pipeline prebuild: stopped before host load");
        return PREBUILD_STOPPED_BEFORE_LOAD;
    }

    // Remember DM_PSO_MANIFEST before commit so restore_boot_env() always restores it even on older
    // hosts that leave DM_PSO_MANIFEST=off in environ.
    crate::env::note_before_boot("DM_PSO_MANIFEST");
    ctx.env.commit();

    let _ = redirect::redirect_guest_output(&ctx.docs.guest_log());
    let pct_str = ctx
        .env
        .get("DM_PSO_PREPARE_PERCENT")
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "100".to_string());
    log.line(&format!(
        "[gameapp] pipeline prebuild: dlopen {} (mode={tool_mode}, depth={depth_mode}, percent={pct_str})",
        framework.display()
    ));

    let watch = sys::signals::watch_this_thread();
    // SAFETY: NUL-terminated path; RTLD_LOCAL matches DlopenBoot.
    let h = unsafe { libc::dlopen(fw_c.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
    drop(watch);
    if h.is_null() {
        let raw = dlerror_text();
        log.line(&format!(
            "[gameapp] pipeline prebuild: dlopen FAILED: {raw}"
        ));
        let _ = crate::env::restore_boot_env();
        redirect::restore_output();
        return PREBUILD_FAILED;
    }
    if let Some(id) = fw_id {
        fwload::record(id);
    }

    let sym = |name: &str| -> *mut c_void {
        CString::new(name).map_or(std::ptr::null_mut(), |c| {
            // SAFETY: `h` is the live handle returned by dlopen; `c` is NUL-terminated.
            unsafe { libc::dlsym(h, c.as_ptr()) }
        })
    };

    let tool_ptr = sym("mtl_pso_prebuild_tool");
    if tool_ptr.is_null() {
        log.line("[gameapp] pipeline prebuild: host lacks mtl_pso_prebuild_tool");
        boot::begin_host_for_prebuild(h);
        boot::finish_host_after_prebuild(&*log, "host lacks mtl_pso_prebuild_tool");
        redirect::restore_output();
        return PREBUILD_FAILED;
    }
    let stop_ptr = sym("mtl_warm_stop");
    let suspend_ptr = sym("dm_gfx_suspend");
    let progress_ptr = sym("mtl_pso_prebuild_progress");

    // Mark the host loaded while the tool runs (game_in_process() == true keeps ShaderPrep out),
    // then spent right after so subsequent builds skip it and Play prompts to reopen the app.
    boot::begin_host_for_prebuild(h);

    let t0 = std::time::Instant::now();
    let (rc, stopped) = execute_prebuild_hooks(tool_ptr, stop_ptr, suspend_ptr, progress_ptr);
    let secs = t0.elapsed().as_secs_f64();

    boot::finish_host_after_prebuild(&*log, "pipeline prebuild finished");
    redirect::restore_output();

    log.line(&format!(
        "[gameapp] pipeline prebuild: mtl_pso_prebuild_tool returned {rc} in {secs:.1} s (stopped={stopped})"
    ));

    if stopped {
        PREBUILD_STOPPED
    } else if rc == 1 {
        PREBUILD_DONE
    } else {
        PREBUILD_FAILED
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicI32;

    static HOOK_TEST_LOCK: Mutex<()> = Mutex::new(());
    static MOCK_TOOL_CALLS: AtomicI32 = AtomicI32::new(0);
    static MOCK_STOP_CALLS: AtomicI32 = AtomicI32::new(0);
    static MOCK_SUSPEND_STATE: AtomicI32 = AtomicI32::new(-1);
    static MOCK_SUSPEND_SEEN_IN_TOOL: AtomicI32 = AtomicI32::new(-1);
    static MOCK_PROG_SEEN_DONE: AtomicI32 = AtomicI32::new(-1);
    static MOCK_PROG_SEEN_TOTAL: AtomicI32 = AtomicI32::new(-1);

    unsafe extern "C" fn mock_tool() -> c_int {
        MOCK_TOOL_CALLS.fetch_add(1, Ordering::SeqCst);
        MOCK_SUSPEND_SEEN_IN_TOOL
            .store(MOCK_SUSPEND_STATE.load(Ordering::SeqCst), Ordering::SeqCst);
        let (d, t) = prebuild_progress();
        MOCK_PROG_SEEN_DONE.store(d, Ordering::SeqCst);
        MOCK_PROG_SEEN_TOTAL.store(t, Ordering::SeqCst);
        1
    }

    unsafe extern "C" fn mock_stop() {
        MOCK_STOP_CALLS.fetch_add(1, Ordering::SeqCst);
    }

    unsafe extern "C" fn mock_suspend(val: c_int) {
        MOCK_SUSPEND_STATE.store(val, Ordering::SeqCst);
    }

    unsafe extern "C" fn mock_progress(done: *mut c_int, total: *mut c_int) {
        unsafe {
            *done = 37;
            *total = 120;
        }
    }

    fn reset_mock_state() {
        PREBUILD_PROGRESS_FN.store(std::ptr::null_mut(), Ordering::SeqCst);
        PREBUILD_STOP_FN.store(std::ptr::null_mut(), Ordering::SeqCst);
        PREBUILD_SUSPEND_FN.store(std::ptr::null_mut(), Ordering::SeqCst);
        PREBUILD_STOP_REQUESTED.store(false, Ordering::SeqCst);
        PREBUILD_SUSPEND_WANTED.store(false, Ordering::SeqCst);
        PREBUILD_ACTIVE.store(false, Ordering::SeqCst);
        MOCK_TOOL_CALLS.store(0, Ordering::SeqCst);
        MOCK_STOP_CALLS.store(0, Ordering::SeqCst);
        MOCK_SUSPEND_STATE.store(-1, Ordering::SeqCst);
        MOCK_SUSPEND_SEEN_IN_TOOL.store(-1, Ordering::SeqCst);
        MOCK_PROG_SEEN_DONE.store(-1, Ordering::SeqCst);
        MOCK_PROG_SEEN_TOTAL.store(-1, Ordering::SeqCst);
    }

    #[test]
    fn early_stop_before_hooks_prevents_tool_launch() {
        let _guard = HOOK_TEST_LOCK.lock().unwrap();
        reset_mock_state();

        // Player taps "Arrêter" before PREBUILD_STOP_FN is published (e.g. during prepare_boot / dlopen).
        let _ = stop_prebuild();
        PREBUILD_ACTIVE.store(true, Ordering::SeqCst);
        let (_rc, stopped) = execute_prebuild_hooks(
            mock_tool as *mut c_void,
            mock_stop as *mut c_void,
            mock_suspend as *mut c_void,
            mock_progress as *mut c_void,
        );
        reset_mock_state();

        assert!(stopped, "latched early stop must be reported as stopped");
        assert_eq!(
            MOCK_TOOL_CALLS.load(Ordering::SeqCst),
            0,
            "mtl_pso_prebuild_tool must NOT be invoked when stop was already requested"
        );
    }

    #[test]
    fn background_before_prebuild_starts_suspends_engine_before_tool() {
        let _guard = HOOK_TEST_LOCK.lock().unwrap();
        reset_mock_state();

        // App was already in background when prebuild started (before PREBUILD_SUSPEND_FN was set).
        suspend_prebuild(true);
        PREBUILD_ACTIVE.store(true, Ordering::SeqCst);
        let (rc, stopped) = execute_prebuild_hooks(
            mock_tool as *mut c_void,
            mock_stop as *mut c_void,
            mock_suspend as *mut c_void,
            mock_progress as *mut c_void,
        );
        let seen_suspend = MOCK_SUSPEND_SEEN_IN_TOOL.load(Ordering::SeqCst);
        let seen_done = MOCK_PROG_SEEN_DONE.load(Ordering::SeqCst);
        let seen_total = MOCK_PROG_SEEN_TOTAL.load(Ordering::SeqCst);
        reset_mock_state();

        assert_eq!(rc, 1);
        assert!(!stopped);
        assert_eq!(
            seen_suspend, 1,
            "dm_gfx_suspend(1) must be applied before mtl_pso_prebuild_tool runs when app started in background"
        );
        assert_eq!((seen_done, seen_total), (37, 120));
    }

    static SLOW_SUSPEND_ENTERED: AtomicBool = AtomicBool::new(false);
    static SLOW_RESUME_RETURNED: AtomicBool = AtomicBool::new(false);

    /// `dm_gfx_suspend(1)` that is still draining while the app comes back to the front.
    unsafe extern "C" fn mock_slow_suspend(val: c_int) {
        if val == 1 {
            SLOW_SUSPEND_ENTERED.store(true, Ordering::SeqCst);
            for _ in 0..100 {
                if MOCK_SUSPEND_STATE.load(Ordering::SeqCst) == 0 {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
        MOCK_SUSPEND_STATE.store(val, Ordering::SeqCst);
    }

    /// Keeps the hooks published until the resume call has returned.
    unsafe extern "C" fn mock_tool_waits_for_resume() -> c_int {
        for _ in 0..500 {
            if SLOW_RESUME_RETURNED.load(Ordering::SeqCst) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        1
    }

    #[test]
    fn foreground_during_a_running_suspend_leaves_the_engine_resumed() {
        let _guard = HOOK_TEST_LOCK.lock().unwrap();
        reset_mock_state();
        SLOW_SUSPEND_ENTERED.store(false, Ordering::SeqCst);
        SLOW_RESUME_RETURNED.store(false, Ordering::SeqCst);

        suspend_prebuild(true);
        PREBUILD_ACTIVE.store(true, Ordering::SeqCst);
        let front = std::thread::spawn(|| {
            for _ in 0..500 {
                if SLOW_SUSPEND_ENTERED.load(Ordering::SeqCst) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            suspend_prebuild(false);
            SLOW_RESUME_RETURNED.store(true, Ordering::SeqCst);
        });
        let (rc, _) = execute_prebuild_hooks(
            mock_tool_waits_for_resume as *mut c_void,
            mock_stop as *mut c_void,
            mock_slow_suspend as *mut c_void,
            std::ptr::null_mut(),
        );
        front.join().unwrap();
        let state = MOCK_SUSPEND_STATE.load(Ordering::SeqCst);
        reset_mock_state();

        assert_eq!(rc, 1);
        assert_eq!(
            state, 0,
            "the app is in front: the engine must not stay paused"
        );
    }

    #[test]
    fn missing_progress_symbol_returns_zero_safely() {
        let _guard = HOOK_TEST_LOCK.lock().unwrap();
        reset_mock_state();

        assert_eq!(prebuild_progress(), (0, 0));
        PREBUILD_ACTIVE.store(true, Ordering::SeqCst);
        let (rc, stopped) = execute_prebuild_hooks(
            mock_tool as *mut c_void,
            mock_stop as *mut c_void,
            mock_suspend as *mut c_void,
            std::ptr::null_mut(),
        );
        let seen_done = MOCK_PROG_SEEN_DONE.load(Ordering::SeqCst);
        let seen_total = MOCK_PROG_SEEN_TOTAL.load(Ordering::SeqCst);
        let after = prebuild_progress();
        reset_mock_state();

        assert_eq!(rc, 1);
        assert!(!stopped);
        assert_eq!((seen_done, seen_total), (0, 0));
        assert_eq!(after, (0, 0));
    }

    #[test]
    fn prepare_boot_preserving_handoff_keeps_program_and_restart_files_intact() {
        let tid = "0100AABBCCDDEEFF";
        let d = TempDir::new("prebuild-preserve-handoff");
        let docs = d.path().join("Documents");
        let bundle = d.path().join("App.app");
        let extract = docs.join("extract");
        let p0 = extract.join("flat");
        let p1 = extract.join("program").join("1").join("flat");
        let game_dir = docs.join("games").join(tid);
        fs::create_dir_all(&p0).unwrap();
        fs::create_dir_all(&p1).unwrap();
        fs::create_dir_all(&game_dir).unwrap();
        fs::create_dir_all(&bundle).unwrap();

        fs::write(p0.join("main.patched.bin"), b"elf0").unwrap();
        fs::write(p1.join("main.patched.bin"), b"elf1").unwrap();
        fs::write(
            extract.join(crate::assemble::PROGRAMS_TSV),
            format!(
                "# programs\n0\targ={}\tDM_EMBED_TAG=p0\n1\targ={}\tDM_EMBED_TAG=p1\n",
                p0.display(),
                p1.display()
            ),
        )
        .unwrap();

        let prof = docs.join("profile.tsv");
        fs::write(&prof, format!("title_id\t{tid}\n")).unwrap();

        // Player chose program 1 with a custom payload; plus a one-shot restart_param.bin exists.
        let mut prog_bytes = 1i32.to_le_bytes().to_vec();
        prog_bytes.extend_from_slice(b"chosen-payload");
        let prog_bin = docs.join(crate::boot::PROGRAM_BIN);
        let prog_owner = docs.join(crate::boot::PROGRAM_OWNER);
        let root_lp = docs.join(crate::boot::LAUNCH_PARAM_BIN);
        let restart_bin = game_dir.join("restart_param.bin");
        let game_lp = game_dir.join("launch_param.bin");
        fs::write(&prog_bin, &prog_bytes).unwrap();
        fs::write(&prog_owner, tid).unwrap();
        fs::write(&restart_bin, b"restart-param-data").unwrap();
        assert!(!root_lp.exists());
        assert!(!game_lp.exists());

        let mut ctx = Ctx::builder(&docs).bundle(&bundle).build();
        ctx.cfg.set("profile", prof.to_string_lossy().into_owned());
        ctx.cfg
            .set("extract_out", extract.to_string_lossy().into_owned());

        prepare_boot_preserving_handoff(&mut ctx);

        // prepare_boot still saw program 1 for the prebuild environment...
        assert_eq!(ctx.env.get("DM_PROGRAM").as_deref(), Some("1"));
        // ...AND every consumed/rewritten one-shot handoff file is restored byte-for-byte.
        assert_eq!(
            fs::read(&prog_bin).unwrap(),
            prog_bytes,
            "program.bin must survive prebuild untouched"
        );
        assert_eq!(
            fs::read_to_string(&prog_owner).unwrap(),
            tid,
            "program.owner must survive prebuild untouched"
        );
        assert!(
            !root_lp.exists(),
            "Documents/launch_param.bin must not be left behind if absent before prebuild"
        );
        assert_eq!(
            fs::read(&restart_bin).unwrap(),
            b"restart-param-data",
            "games/<tid>/restart_param.bin must survive prebuild untouched"
        );
        assert!(
            !game_lp.exists(),
            "games/<tid>/launch_param.bin must not be left behind if absent before prebuild"
        );
    }

    #[test]
    fn supplied_profile_without_depth_mode_defaults_to_gl() {
        let d = TempDir::new("prebuild-depth-supplied");
        let tsv = d.path().join("game.tsv");

        // Absent file -> None
        assert_eq!(depth_mode_from_game_tsv(&tsv), None);

        // Hand-written supplied profile (e.g. Mario Kart World, Odyssey, BotW) omitting depth_mode -> "gl"
        fs::write(
            &tsv,
            "# Mario Kart World\ntitle_id\t0100000000010000\nname\tMKW\n",
        )
        .unwrap();
        assert_eq!(depth_mode_from_game_tsv(&tsv).as_deref(), Some("gl"));

        // Hand-written supplied profile with explicit zero -> "zero"
        fs::write(&tsv, "title_id\t0100E1400BA96000\ndepth_mode\tzero\n").unwrap();
        assert_eq!(depth_mode_from_game_tsv(&tsv).as_deref(), Some("zero"));

        // Hand-written supplied profile with explicit gl -> "gl"
        fs::write(&tsv, "title_id\t0100000000010000\ndepth_mode\tgl\n").unwrap();
        assert_eq!(depth_mode_from_game_tsv(&tsv).as_deref(), Some("gl"));
    }

    #[test]
    fn provisional_profile_without_known_depth_mode_is_skipped() {
        let d = TempDir::new("prebuild-depth-provisional");
        let tsv = d.path().join("game.tsv");

        // Provisional profile derived by our build without depth_mode -> None (skip prebuild)
        fs::write(
            &tsv,
            format!("{PROVISIONAL_HEAD} -- derived from main\ntitle_id\t0100000000010000\n"),
        )
        .unwrap();
        assert_eq!(depth_mode_from_game_tsv(&tsv), None);

        // Commented-out or invalid depth_mode on a provisional profile still skips
        fs::write(
            &tsv,
            format!("{PROVISIONAL_HEAD}\n# depth_mode\tzero\ndepth_mode\tinvalid\n"),
        )
        .unwrap();
        assert_eq!(depth_mode_from_game_tsv(&tsv), None);

        // Provisional profile once apply_heap_check learned depth_mode -> uses learned value
        fs::write(
            &tsv,
            format!(
                "{PROVISIONAL_HEAD}\ntitle_id\t0100000000010000\n# heap check (this device): depth_mode zero\ndepth_mode\tzero\n"
            ),
        )
        .unwrap();
        assert_eq!(depth_mode_from_game_tsv(&tsv).as_deref(), Some("zero"));
    }

    #[test]
    fn learned_depth_mode_from_launch_wins_over_supplied_and_provisional() {
        let tid = "0100AABBCCDDEEFF";
        let d = TempDir::new("prebuild-depth-learned");
        let docs = d.path().join("Documents");
        let bundle = d.path().join("App.app");
        fs::create_dir_all(&docs).unwrap();
        fs::create_dir_all(&bundle).unwrap();
        let mut ctx = Ctx::builder(&docs).bundle(&bundle).build();
        let prof = ctx.docs.root().join("profile.tsv");
        fs::write(&prof, format!("title_id\t{tid}\n")).unwrap();
        ctx.cfg.set("profile", prof.to_string_lossy().into_owned());

        // 1. Provisional profile with no launch -> None (skip)
        let derived = ctx.docs.derived_dir(tid);
        fs::create_dir_all(&derived).unwrap();
        fs::write(
            derived.join("game.tsv"),
            format!("{PROVISIONAL_HEAD}\ntitle_id\t{tid}\n"),
        )
        .unwrap();
        assert_eq!(resolve_depth_mode(&ctx), None);

        // 2. Launch logs near=-w (GL) -> learned GL wins even on provisional profile
        fs::write(
            ctx.docs.guest_log(),
            format!("[dm] build: 1 profile {tid}\n[nvn] depth mode near=-w (GL)\n"),
        )
        .unwrap();
        assert_eq!(resolve_depth_mode(&ctx).as_deref(), Some("gl"));

        // 3. Later launch logs near=0 -> learned zero wins
        fs::write(
            ctx.docs.guest_log(),
            format!(
                "[dm] build: 1 profile {tid}\n[nvn] depth mode near=-w (GL)\n[dm] build: 2 profile {tid}\n[nvn] depth mode near=0 (DX)\n"
            ),
        )
        .unwrap();
        assert_eq!(resolve_depth_mode(&ctx).as_deref(), Some("zero"));

        // 4. Supplied bundled table omitting depth_mode (defaults to gl) + learned zero in guest log -> learned zero wins
        fs::remove_file(derived.join("game.tsv")).unwrap();
        let bundled = ctx.bundle.join("dm").join("games").join(tid);
        fs::create_dir_all(&bundled).unwrap();
        fs::write(bundled.join("game.tsv"), format!("title_id\t{tid}\n")).unwrap();
        assert_eq!(resolve_depth_mode(&ctx).as_deref(), Some("zero"));

        // 5. Clear guest log: bundled table omitting depth_mode now resolves to "gl"
        fs::write(ctx.docs.guest_log(), "").unwrap();
        assert_eq!(resolve_depth_mode(&ctx).as_deref(), Some("gl"));

        // 6. Persisted heap-check override in profile-derived/<tid>/game.tsv wins over bundled table even when guest log is empty
        fs::write(
            derived.join("game.tsv"),
            format!(
                "title_id\t{tid}\n# heap check (this device): depth_mode zero\ndepth_mode\tzero\n"
            ),
        )
        .unwrap();
        assert_eq!(resolve_depth_mode(&ctx).as_deref(), Some("zero"));
    }

    #[test]
    fn resolve_tool_mode_honors_eco_memory_zero_without_dropping_lists() {
        assert_eq!(resolve_tool_mode(Some("0")), "tool-lists");
        assert_eq!(resolve_tool_mode(Some(" 0 ")), "tool-lists");
        assert_eq!(resolve_tool_mode(None), "tool");
        assert_eq!(resolve_tool_mode(Some("")), "tool");
        assert_eq!(resolve_tool_mode(Some("1")), "tool");
    }

    #[test]
    fn prebuild_skips_when_pipeline_prepare_mode_is_none() {
        let _guard = HOOK_TEST_LOCK.lock().unwrap();
        reset_mock_state();
        let tid = "0100AABBCCDDEEFF";
        let d = TempDir::new("prebuild-mode-none");
        let docs = d.path().join("Documents");
        let bundle = d.path().join("App.app");
        let fw = docs.join("gameapp.framework");
        fs::create_dir_all(&docs).unwrap();
        fs::create_dir_all(&bundle).unwrap();
        fs::write(&fw, b"stub").unwrap();
        fs::write(docs.join("profile.tsv"), format!("title_id\t{tid}\n")).unwrap();
        let bundled = bundle.join("dm").join("games").join(tid);
        fs::create_dir_all(&bundled).unwrap();
        fs::write(bundled.join("game.tsv"), format!("title_id\t{tid}\n")).unwrap();
        fs::write(
            docs.join("gameapp.settings.tsv"),
            format!("{}\tnone\n", crate::profile::PIPELINE_PREPARE_MODE_KEY),
        )
        .unwrap();

        let mut ctx = Ctx::builder(&docs).bundle(&bundle).build();
        ctx.cfg
            .set("framework_out", fw.to_string_lossy().into_owned());
        ctx.cfg.set(
            "profile",
            docs.join("profile.tsv").to_string_lossy().into_owned(),
        );

        let rc = run_prebuild_after_build(&mut ctx);
        assert_eq!(
            rc, PREBUILD_SKIPPED_NO_INPUTS,
            "pipeline_prepare_mode=none must skip post-build prebuild before dlopen"
        );
        assert!(
            !boot::host_spent(),
            "skipping on pipeline_prepare_mode=none must not spend the host"
        );
    }

    #[test]
    fn has_prebuild_inputs_ignores_cover_only_pairs_and_honors_lists_only() {
        let d = TempDir::new("prebuild-inputs");
        let shmap = d.path().join("shader_map.tsv");
        let save = d.path().join("game").join("save");
        fs::create_dir_all(&save).unwrap();
        fs::write(&shmap, "key\tstage\n").unwrap();

        // Empty -> false
        assert!(!has_prebuild_inputs(&shmap, Some(&save), false));

        // Cover-only shader_pairs.tsv -> false
        let pairs = d.path().join("shader_pairs.tsv");
        fs::write(&pairs, "# cover\n1111_b\t2222_b\n").unwrap();
        assert!(!has_prebuild_inputs(&shmap, Some(&save), false));

        // Real pair -> true in full mode, false in lists_only mode
        fs::write(&pairs, "# pairs\n1111_b\t2222_b\n").unwrap();
        assert!(has_prebuild_inputs(&shmap, Some(&save), false));
        assert!(!has_prebuild_inputs(&shmap, Some(&save), true));

        // pso_user.tsv beside save -> true even in lists_only mode
        fs::write(d.path().join("game").join("pso_user.tsv"), "R\t00\n").unwrap();
        assert!(has_prebuild_inputs(&shmap, Some(&save), true));
    }

    #[test]
    fn run_prebuild_after_build_uses_configured_shader_packs_path() {
        let _guard = HOOK_TEST_LOCK.lock().unwrap();
        reset_mock_state();
        let d = TempDir::new("prebuild-shader-packs-cfg");
        let tid = "0100000000010000";
        let docs = d.path().join("Documents");
        let bundle = d.path().join("App.app");
        let fw = docs.join("gameapp.framework");
        let pack_root = docs.join("shaders").join("classic_v1");
        let game_pack = pack_root.join(tid);
        fs::create_dir_all(&game_pack).unwrap();
        fs::create_dir_all(&bundle).unwrap();
        fs::write(&fw, b"not-a-macho").unwrap();
        fs::write(docs.join("profile.tsv"), format!("title_id\t{tid}\n")).unwrap();
        let bundled = bundle.join("dm").join("games").join(tid);
        fs::create_dir_all(&bundled).unwrap();
        fs::write(bundled.join("game.tsv"), format!("title_id\t{tid}\n")).unwrap();
        // Pack lives ONLY under Documents/shaders/classic_v1/<TID>, NOT Documents/shaders/<TID>
        fs::write(game_pack.join("shader_map.tsv"), "key\tstage\n").unwrap();
        fs::write(game_pack.join("pso_manifest.tsv"), "R\t00\n").unwrap();

        let mut ctx = Ctx::builder(&docs).bundle(&bundle).build();
        ctx.cfg
            .set("framework_out", fw.to_string_lossy().into_owned());
        ctx.cfg.set(
            "profile",
            docs.join("profile.tsv").to_string_lossy().into_owned(),
        );
        ctx.cfg
            .set("shader_packs", pack_root.to_string_lossy().into_owned());

        let rc = run_prebuild_after_build(&mut ctx);
        assert_eq!(
            ctx.shader_packs, pack_root,
            "run_prebuild_after_build must apply shader_packs from config"
        );
        assert_eq!(
            ctx.env.get("DM_NVN_SHMAP").as_deref(),
            Some(game_pack.join("shader_map.tsv").to_string_lossy().as_ref()),
            "prepare_boot must resolve DM_NVN_SHMAP inside configured shader_packs"
        );
        assert_eq!(
            ctx.env.get("DM_MSL_DIR").as_deref(),
            Some(game_pack.to_string_lossy().as_ref()),
            "prepare_boot must resolve DM_MSL_DIR inside configured shader_packs"
        );
        assert_eq!(
            rc, PREBUILD_FAILED,
            "with pack inputs found, prebuild must proceed past NO_INPUTS to dlopen (which fails on dummy fw)"
        );
        assert!(
            !boot::host_spent(),
            "failed dlopen on dummy framework must not mark host spent"
        );
    }
}
