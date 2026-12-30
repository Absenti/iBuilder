//! `ibuilder_prepare_*`: « Préparer les shaders » (docs/SHADERS-PREPARE.md; contract: `ibuilder.h`). The logic is `ibuilder_pipeline::prepare`; this file is
//! the C seam.
//!
//! The compile itself stays on the app's side: a callback it registers (`ibuilder_prepare_set_compiler`, Metal's `makeLibrary(source:options:)` with the
//! engine's options: engine-patches-next/0548 pins them). The engine host is never loaded into the app just for this: two images of the host in one process
//! would shadow the framework the player boots later.

use ibuilder_pipeline::prepare::{self, Compiler, Config, Job};
use ibuilder_pipeline::sys::qos::WorkerClass;
use serde_json::json;
use std::ffi::{CString, c_char, c_int, c_void};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::{E_BAD_ARG, E_BUSY, E_IO, E_PANIC, cstr, fill, guard, set_error};

/// The preparation cannot start: no compile function registered, nothing to prepare, or a game runs. The reason, in French, is in `ibuilder_last_error()`.
pub const E_PREPARE: c_int = -10;

/// The app's compile function: compiles `len` bytes of Metal source named `name` for Metal's compile cache with the engine's options (`flags` bit 0: compiled for size), writes the time it took
/// into `*ms`, returns 0, or another value and the reason in `err` (`err_cap` bytes).
pub type PrepareCompileFn = unsafe extern "C" fn(
    user: *mut c_void,
    name: *const c_char,
    text: *const c_void,
    len: u64,
    flags: u32,
    ms: *mut f64,
    err: *mut c_char,
    err_cap: c_int,
) -> c_int;

#[derive(Clone, Copy)]
struct Cb {
    f: PrepareCompileFn,
    user: usize,
}

static COMPILER: Mutex<Option<Cb>> = Mutex::new(None);
static JOB: Mutex<Option<Arc<Job>>> = Mutex::new(None);

struct CallbackCompiler(Cb);

impl Compiler for CallbackCompiler {
    fn compile(&self, name: &str, text: &[u8], flags: u32) -> Result<f64, String> {
        let n = CString::new(name.replace('\0', " ")).unwrap_or_default();
        let mut ms = 0f64;
        let mut err = [0 as c_char; 512];
        // SAFETY: the app's function with a NUL-terminated name, a buffer of `len` bytes and writable out parameters of the stated sizes, valid for the call.
        let rc = unsafe {
            (self.0.f)(
                self.0.user as *mut c_void,
                n.as_ptr(),
                text.as_ptr() as *const c_void,
                text.len() as u64,
                flags,
                &mut ms,
                err.as_mut_ptr(),
                err.len() as c_int,
            )
        };
        if rc == 0 {
            Ok(ms)
        } else {
            err[err.len() - 1] = 0;
            // SAFETY: NUL-terminated just above.
            let e = unsafe { std::ffi::CStr::from_ptr(err.as_ptr()) }
                .to_string_lossy()
                .into_owned();
            // code 3: the app says the compiler SERVICE died (not that this source is wrong): the run pauses a moment before the next library (`prepare::is_service_death`)
            let tag = if rc == 3 && !prepare::is_service_death(&e) {
                prepare::SERVICE_DEATH_TAG
            } else {
                ""
            };
            Err(if e.is_empty() {
                format!("{tag}code {rc}")
            } else {
                format!("{tag}{e}")
            })
        }
    }
    fn label(&self) -> String {
        "l'app".into()
    }
}

/// Registers (or, with NULL, removes) the function that compiles one library for Metal's cache. Process-wide; the app registers it once at launch.
///
/// # Safety
/// `f` is NULL or a function with the signature of [`PrepareCompileFn`] that may be called from any thread until it is replaced; `user` is passed back to it unchanged.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_prepare_set_compiler(
    f: Option<PrepareCompileFn>,
    user: *mut c_void,
) {
    guard((), || {
        *COMPILER.lock().unwrap() = f.map(|f| Cb {
            f,
            user: user as usize,
        });
        if f.is_some() {
            install_live_prep_hook();
        } else {
            ibuilder_pipeline::shaderpack::set_live_prep_hook(None);
        }
    })
}

static LIVE_THERMAL_PATH: Mutex<Option<PathBuf>> = Mutex::new(None);

pub(crate) fn set_live_prep_thermal_path(path: PathBuf) {
    *LIVE_THERMAL_PATH.lock().unwrap() = Some(path);
}

fn live_prep_should_skip(
    stop: u8,
    avail: i64,
    thermal_state: u8,
    low_perf: bool,
    gentle: bool,
) -> bool {
    stop != ibuilder_pipeline::stop::NONE
        || (0..(2_200 << 20)).contains(&avail)
        || thermal_state >= 1
        || low_perf
        || gentle
}

fn install_live_prep_hook() {
    static TX: std::sync::OnceLock<std::sync::mpsc::SyncSender<(String, String, Vec<u8>)>> =
        std::sync::OnceLock::new();
    let tx = TX
        .get_or_init(|| {
            let (tx, rx) = std::sync::mpsc::sync_channel::<(String, String, Vec<u8>)>(32);
            std::thread::Builder::new()
                .name("live-metal-prep".into())
                .spawn(move || {
                    ibuilder_pipeline::sys::qos::set_worker_class(WorkerClass::Background);
                    let mut last_poll = Instant::now()
                        .checked_sub(Duration::from_secs(5))
                        .unwrap_or_else(Instant::now);
                    let mut cached_thermal: (u8, bool) = (0, false);
                    while let Ok((_gid, name, msl)) = rx.recv() {
                        if last_poll.elapsed() >= Duration::from_secs(1) {
                            last_poll = Instant::now();
                            let path = LIVE_THERMAL_PATH.lock().unwrap().clone();
                            cached_thermal = path
                                .as_deref()
                                .map(ibuilder_pipeline::thermal::read_thermal)
                                .unwrap_or((0, false));
                        }
                        let (thermal_state, low_perf) = cached_thermal;
                        let gentle = ibuilder_pipeline::sys::qos::gentle_build();
                        let stop = ibuilder_pipeline::stop::requested();
                        let avail = super::ibuilder_available_bytes();
                        if live_prep_should_skip(stop, avail, thermal_state, low_perf, gentle) {
                            continue;
                        }
                        let cb = *COMPILER.lock().unwrap();
                        if let Some(cb) = cb {
                            let _ = CallbackCompiler(cb).compile(&name, &msl, 1);
                        }
                    }
                })
                .ok();
            tx
        })
        .clone();
    ibuilder_pipeline::shaderpack::set_live_prep_hook(Some(Arc::new(
        move |gid: &str, name: &str, msl: &[u8]| {
            let _ = tx.try_send((gid.to_string(), name.to_string(), msl.to_vec()));
        },
    )));
}

fn tid_ok(t: &str) -> bool {
    t.len() == 16 && t.bytes().all(|b| b.is_ascii_hexdigit())
}

fn groups_json(g: &[(prepare::Group, usize)]) -> serde_json::Value {
    let mut m = serde_json::Map::new();
    for w in ["played", "seen", "seed", "learned", "rest"] {
        m.insert(
            w.into(),
            json!(
                g.iter()
                    .find(|(k, _)| k.word() == w)
                    .map(|(_, n)| *n)
                    .unwrap_or(0)
            ),
        );
    }
    serde_json::Value::Object(m)
}

/// What a run would do for `title_id`: the libraries found, the order's groups, the pipelines the lists name (built by the engine while the game runs), and how many libraries a past run prepared
/// under this `stamp` (OS, engine and compile options: see `ibuilder_prepare_stamp`) and level. Returns the length the JSON needs.
///
/// # Safety
/// Every string is NUL-terminated; `buf` is NULL or valid for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_prepare_plan(
    docs: *const c_char,
    shaders_root: *const c_char,
    title_id: *const c_char,
    chain: *const c_char,
    stamp: *const c_char,
    size_level: c_int,
    buf: *mut c_char,
    cap: c_int,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: NUL-terminated by contract.
        let (Some(docs), Some(root), Some(tid), Some(chain), Some(stamp)) = (
            unsafe { cstr(docs) },
            unsafe { cstr(shaders_root) },
            unsafe { cstr(title_id) },
            unsafe { cstr(chain) },
            unsafe { cstr(stamp) },
        ) else {
            return E_BAD_ARG;
        };
        if cap < 0 || (buf.is_null() && cap > 0) || !tid_ok(&tid) {
            return E_BAD_ARG;
        }
        let p = prepare::plan(Path::new(&docs), Path::new(&root), &tid, &chain);
        let (prepared, done_cap, start_done) = if p.nothing.is_none() {
            (
                prepare::prepared_count_for_pack(
                    Path::new(&docs),
                    &p.pack,
                    &tid,
                    &chain,
                    size_level != 0,
                    &stamp,
                    &p.items,
                ),
                prepare::done_cap_mib(Path::new(&docs), &tid, &chain, size_level != 0, &stamp),
                // a « Début du jeu » run counts only while it covered every played and seen library there is now (the player may have played more since)
                prepare::start_done_cap_mib(
                    Path::new(&docs),
                    &tid,
                    &chain,
                    size_level != 0,
                    &stamp,
                )
                .filter(|(_, n)| *n >= p.start_count())
                .map(|(cap, _)| cap),
            )
        } else {
            (0, None, None)
        };
        let v = json!({"title": p.title, "chain": p.chain, "total": p.items.len(), "in_pack": p.in_pack, "air_count": p.air_count, "groups": groups_json(&p.groups), "pipelines": p.pipelines, "prepared": prepared, "done_cap_mib": done_cap, "start": {"total": p.start_count(), "done_cap_mib": start_done}, "huge_skipped": p.huge_skipped, "huge_skipped_mib": p.huge_skipped_bytes >> 20, "huge_named": p.huge_named.len(), "air_sides_skipped": p.air_sides_skipped, "nothing": p.nothing});
        // SAFETY: `buf` is valid for `cap` bytes by contract.
        unsafe { fill(buf, cap, &v.to_string()) }
    })
}

/// Starts the preparation of `title_id` (contract: `ibuilder.h`). `cap_mib` 0 is 700 MiB of source: Metal's compile cache is a ring of about 1 GiB per app and
/// the game compiles some libraries itself. `flags` bit 0: compile for size, bit 4: scope « Début du jeu », bit 5: « Mode doux », bit 6: « Pause quand l'iPhone
/// chauffe ». A finished run is replaced.
///
/// # Safety
/// Every string is NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_prepare_start(
    docs: *const c_char,
    shaders_root: *const c_char,
    title_id: *const c_char,
    chain: *const c_char,
    stamp: *const c_char,
    cap: c_int,
    cap_mib: c_int,
    workers: c_int,
    qos: c_int,
    flags: u32,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: NUL-terminated by contract.
        let (Some(docs), Some(root), Some(tid), Some(chain), Some(stamp)) = (
            unsafe { cstr(docs) },
            unsafe { cstr(shaders_root) },
            unsafe { cstr(title_id) },
            unsafe { cstr(chain) },
            unsafe { cstr(stamp) },
        ) else {
            return E_BAD_ARG;
        };
        if !tid_ok(&tid) {
            return E_BAD_ARG;
        }
        if ibuilder_pipeline::sys::boot::game_in_process() {
            set_error(
                "une partie est en cours dans cette app : la préparation des shaders attend la fin",
            );
            return E_BUSY;
        }
        let mut slot = JOB.lock().unwrap();
        if let Some(j) = slot.as_ref()
            && !j.finished()
        {
            set_error("une préparation est déjà en cours");
            return E_BUSY;
        }
        let Some(cb) = *COMPILER.lock().unwrap() else {
            set_error("l'app n'a pas donné de fonction de compilation Metal à la préparation");
            return E_PREPARE;
        };
        let mut p = prepare::plan(Path::new(&docs), Path::new(&root), &tid, &chain);
        if let Some(why) = &p.nothing {
            set_error(why.clone());
            return E_PREPARE;
        }
        if flags & prepare::FLAG_SCOPE_START != 0 {
            p.restrict_to_start();
            if p.items.is_empty() {
                set_error(
                    "ce jeu n'a pas de liste pour le début du jeu (ni bibliothèque jouée, ni vue en test) : prépare-le en entier",
                );
                return E_PREPARE;
            }
        }
        let cfg = Config {
            docs: docs.into(),
            shaders_root: root.into(),
            tid,
            chain,
            stamp,
            cap: cap.max(0) as usize,
            cap_mib: if cap_mib > 0 {
                cap_mib as u64
            } else {
                prepare::DEFAULT_CAP_MIB
            },
            workers: if workers > 0 { workers as usize } else { 2 },
            class: WorkerClass::from_code(qos),
            flags,
        };
        *slot = Some(prepare::start(cfg, p, Arc::new(CallbackCompiler(cb))));
        0
    })
}

fn state_json() -> String {
    let slot = JOB.lock().unwrap();
    let Some(j) = slot.as_ref() else {
        return json!({"state": "idle"}).to_string();
    };
    let s = j.snapshot();
    json!({
        "state": s.state.word(), "title": s.title, "total": s.total, "done": s.done, "compiled": s.compiled, "hit": s.hit, "skipped": s.skipped, "failed": s.failed,
        "ms": s.ms_sum, "elapsed": s.elapsed, "pipelines": s.pipelines, "groups": groups_json(&s.groups), "start_begin": s.start_begin, "start_end": s.start_end, "huge_skipped": s.huge_skipped, "service_deaths": s.service_deaths, "workers": s.workers, "message": s.message, "compiler": s.compiler, "log": s.log, "log_seq": s.log_seq,
    })
    .to_string()
}

/// The state of the run (or `{"state":"idle"}`), as JSON. Returns the length the text needs.
///
/// # Safety
/// `buf` is NULL or valid for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_prepare_state(buf: *mut c_char, cap: c_int) -> c_int {
    guard(E_PANIC, || {
        if cap < 0 || (buf.is_null() && cap > 0) {
            return E_BAD_ARG;
        }
        // SAFETY: `buf` is valid for `cap` bytes by contract.
        unsafe { fill(buf, cap, &state_json()) }
    })
}

fn with_job(f: impl FnOnce(&Job)) {
    if let Some(j) = JOB.lock().unwrap().as_ref() {
        f(j);
    }
}

/// Pauses (`on` 1) or resumes (0) the run. The workers finish the library under way.
#[unsafe(no_mangle)]
pub extern "C" fn ibuilder_prepare_pause(on: c_int) {
    guard((), || with_job(|j| j.pause(on != 0)))
}

/// Cancels the run: what is done is kept (`prepare.tsv`), the next run goes on from there.
#[unsafe(no_mangle)]
pub extern "C" fn ibuilder_prepare_cancel() {
    guard((), || with_job(|j| j.cancel()))
}

/// The number of workers the player chose (1..8), live. Heat and Low performance may run fewer.
#[unsafe(no_mangle)]
pub extern "C" fn ibuilder_prepare_set_workers(n: c_int) {
    guard((), || with_job(|j| j.set_workers(n.max(1) as usize)))
}

/// The phone's thermal state (0 nominal, 1 fair, 2 serious, 3 critical) and the user's Low performance mode. With « Pause quand l'iPhone chauffe » on (`ibuilder_prepare_set_heat_pause`, flag 64): fair runs one worker, serious or worse none until it
/// cools. With it off (the default) the thermal state changes nothing. Low performance: one worker either way.
#[unsafe(no_mangle)]
pub extern "C" fn ibuilder_prepare_set_heat(state: c_int, low_performance: c_int) {
    guard((), || with_job(|j| j.set_heat(state, low_performance != 0)))
}

/// The « Mode doux » live (also given at start by `flags` bit 5): one worker at most. Whether heat pauses it is `ibuilder_prepare_set_heat_pause`.
#[unsafe(no_mangle)]
pub extern "C" fn ibuilder_prepare_set_cooling(on: c_int) {
    guard((), || with_job(|j| j.set_cooling(on != 0)))
}

/// « Pause quand l'iPhone chauffe », live (also given at start by `flags` bit 6; off by default: the user's choice). On: thermal fair runs one worker, serious or worse none until the phone has cooled
/// (with the « Mode doux »: one worker at fair too, none from serious on). Off: no thermal state pauses or reduces the run.
#[unsafe(no_mangle)]
pub extern "C" fn ibuilder_prepare_set_heat_pause(on: c_int) {
    guard((), || with_job(|j| j.set_heat_pause(on != 0)))
}

/// The libraries the engine's boot head needs, as JSON (contract: `ibuilder.h`): the head of this game's prewarm lists plus the compute kernels played and
/// seen, each library with its side libraries. The app compiles them again, in this process, before it hands over to the engine: those the system's compile
/// cache still holds come back at once, the evicted ones are built under a visible bar instead of behind a black screen. Returns the length the JSON needs.
///
/// # Safety
/// Every string is NUL-terminated; `buf` is NULL or valid for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_prepare_boot_head(
    docs: *const c_char,
    shaders_root: *const c_char,
    title_id: *const c_char,
    chain: *const c_char,
    buf: *mut c_char,
    cap: c_int,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: NUL-terminated by contract.
        let (Some(docs), Some(root), Some(tid), Some(chain)) = (
            unsafe { cstr(docs) },
            unsafe { cstr(shaders_root) },
            unsafe { cstr(title_id) },
            unsafe { cstr(chain) },
        ) else {
            return E_BAD_ARG;
        };
        if cap < 0 || (buf.is_null() && cap > 0) || !tid_ok(&tid) {
            return E_BAD_ARG;
        }
        let h = prepare::boot_head(Path::new(&docs), Path::new(&root), &tid, &chain);
        let items: Vec<serde_json::Value> = h
            .items
            .iter()
            .map(|it| {
                json!({
                    "n": it.name,
                    "p": it.path.to_string_lossy(),
                    "o": it.span.map(|(off, _)| off),
                    "s": it.size,
                    "z": it.span.map(|(_, stored)| stored).filter(|n| *n != it.size),
                })
            })
            .collect();
        let v =
            json!({"lines": h.lines, "missing": h.missing, "nothing": h.nothing, "items": items});
        // SAFETY: `buf` is valid for `cap` bytes by contract.
        unsafe { fill(buf, cap, &v.to_string()) }
    })
}

/// The Metal source stored as the `len` bytes at `stored` of a library image (`ibuilder_prepare_boot_head`'s `o` and `z`): written to `out`, its length returned. A compressed library keeps its
/// sources as LZ4 records, which Metal cannot read; bytes that are none are given back as they are. `IBUILDER_E_BAD_ARG` (NULL, or `cap` too small), `IBUILDER_E_IO` (a damaged record).
///
/// # Safety
/// `stored` is valid for `len` bytes and `out` for `cap`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_prepare_source(
    stored: *const u8,
    len: usize,
    out: *mut u8,
    cap: usize,
) -> i64 {
    guard(i64::from(E_PANIC), || {
        if stored.is_null() || out.is_null() {
            return i64::from(E_BAD_ARG);
        }
        // SAFETY: valid for `len` bytes by contract.
        let bytes = unsafe { std::slice::from_raw_parts(stored, len) }.to_vec();
        match prepare::plain_source(bytes) {
            Ok(text) if text.len() <= cap => {
                // SAFETY: `out` is valid for `cap` bytes by contract, and the text fits.
                unsafe { std::ptr::copy_nonoverlapping(text.as_ptr(), out, text.len()) };
                text.len() as i64
            }
            Ok(_) => i64::from(E_BAD_ARG),
            Err(e) => {
                set_error(format!("ibuilder_prepare_source: {e}"));
                i64::from(E_IO)
            }
        }
    })
}

/// The stamp to hand `ibuilder_prepare_plan` / `_start`: `prepare::stamp(os_version, framework_id, options_rev)`. It holds what makes the system's compile cache stale (OS, engine, compile options) and not
/// the app build. Returns the length the text needs.
///
/// # Safety
/// Both strings are NUL-terminated; `buf` is NULL or valid for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_prepare_stamp(
    os_version: *const c_char,
    framework_id: *const c_char,
    options_rev: u32,
    buf: *mut c_char,
    cap: c_int,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: NUL-terminated by contract.
        let (Some(os), Some(fw)) = (unsafe { cstr(os_version) }, unsafe { cstr(framework_id) })
        else {
            return E_BAD_ARG;
        };
        if cap < 0 || (buf.is_null() && cap > 0) {
            return E_BAD_ARG;
        }
        // SAFETY: `buf` is valid for `cap` bytes by contract.
        unsafe { fill(buf, cap, &prepare::stamp(&os, &fw, options_rev)) }
    })
}

/// Forgets a run that ended (the state goes back to idle). A run under way is left alone: returns `IBUILDER_E_BUSY`.
#[unsafe(no_mangle)]
pub extern "C" fn ibuilder_prepare_clear() -> c_int {
    guard(E_PANIC, || {
        let mut slot = JOB.lock().unwrap();
        match slot.as_ref() {
            Some(j) if !j.finished() => E_BUSY,
            _ => {
                if let Some(j) = slot.take() {
                    j.join();
                }
                0
            }
        }
    })
}

/// Forgets what the preparation of a game did (its rows, `Documents/games/<id>/prepare.tsv`): 1 when there was a file, 0 when not.
///
/// # Safety
/// Both strings are NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_prepare_reset(
    docs: *const c_char,
    title_id: *const c_char,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: NUL-terminated by contract.
        let (Some(docs), Some(tid)) = (unsafe { cstr(docs) }, unsafe { cstr(title_id) }) else {
            return E_BAD_ARG;
        };
        if !tid_ok(&tid) {
            return E_BAD_ARG;
        }
        prepare::reset(Path::new(&docs), &tid) as c_int
    })
}

#[cfg(test)]
mod tests {
    use super::live_prep_should_skip;
    use ibuilder_pipeline::stop::{CANCEL, NONE, PAUSE};

    #[test]
    fn live_prep_should_skip_matrix() {
        let ok_avail = 4_000i64 << 20;
        let low_avail = 1_500i64 << 20;
        assert!(!live_prep_should_skip(NONE, ok_avail, 0, false, false));
        assert!(!live_prep_should_skip(NONE, -1, 0, false, false));
        assert!(live_prep_should_skip(PAUSE, ok_avail, 0, false, false));
        assert!(live_prep_should_skip(CANCEL, ok_avail, 0, false, false));
        assert!(live_prep_should_skip(NONE, low_avail, 0, false, false));
        assert!(live_prep_should_skip(NONE, ok_avail, 1, false, false));
        assert!(live_prep_should_skip(NONE, ok_avail, 2, false, false));
        assert!(live_prep_should_skip(NONE, ok_avail, 0, true, false));
        assert!(live_prep_should_skip(NONE, ok_avail, 0, false, true));
    }

    #[test]
    fn replaced_pack_with_same_names_reports_zero_prepared_in_ffi_plan() {
        use std::ffi::CString;
        let root = std::env::temp_dir().join(format!(
            "ibffi-c2-28-2-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let docs = root.join("docs");
        let shaders = docs.join("shaders/classic_v1");
        let tid = "0100AAAA00000000";
        let pack = shaders.join(tid);
        let game = docs.join("games").join(tid);
        std::fs::create_dir_all(&pack).unwrap();
        std::fs::create_dir_all(&game).unwrap();
        let img = pack.join("b-cc.img");

        // Build a minimal DMROMFS1 image with one .metal entry.
        let make_img = |src: &[u8]| -> Vec<u8> {
            let name = b"0000000000000001.metal";
            let data_off = 32u64;
            let idx_off = data_off + src.len() as u64;
            let idx_sz = 2 * 24 + name.len() as u64;
            let mut out = Vec::new();
            out.extend_from_slice(b"DMROMFS1");
            out.extend_from_slice(&idx_off.to_le_bytes());
            out.extend_from_slice(&idx_sz.to_le_bytes());
            out.extend_from_slice(&2u64.to_le_bytes());
            out.extend_from_slice(src);
            // root entry
            out.extend_from_slice(&1u64.to_le_bytes());
            out.extend_from_slice(&1u64.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.push(2); // dir
            out.push(0);
            // file entry
            out.extend_from_slice(&data_off.to_le_bytes());
            out.extend_from_slice(&(src.len() as u64).to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&(name.len() as u16).to_le_bytes());
            out.push(1); // file
            out.push(0);
            out.extend_from_slice(name);
            out
        };

        std::fs::write(&img, make_img(b"fragment float4 a() { return 1; }")).unwrap();
        let _ = ibuilder_pipeline::prepare::plan(&docs, &shaders, tid, "cc");
        let meta = std::fs::metadata(&img).unwrap();
        let mtime = meta
            .modified()
            .unwrap()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        std::fs::write(
            game.join("prepare.pack"),
            format!("{}\t{mtime}\t0\n", meta.len()),
        )
        .unwrap();
        std::fs::write(
            game.join("prepare.tsv"),
            "# prepare chain cc opt size stamp stamp1\n0000000000000001.metal\t0\t10\n",
        )
        .unwrap();

        // Replace b-cc.img with different length (same shader name).
        std::fs::write(
            &img,
            make_img(b"fragment float4 a() { return 2; } // changed"),
        )
        .unwrap();
        let c_docs = CString::new(docs.to_string_lossy().into_owned()).unwrap();
        let c_root = CString::new(shaders.to_string_lossy().into_owned()).unwrap();
        let c_tid = CString::new(tid).unwrap();
        let c_chain = CString::new("cc").unwrap();
        let c_stamp = CString::new("stamp1").unwrap();
        let mut buf = vec![0u8; 4096];
        let n = unsafe {
            super::ibuilder_prepare_plan(
                c_docs.as_ptr(),
                c_root.as_ptr(),
                c_tid.as_ptr(),
                c_chain.as_ptr(),
                c_stamp.as_ptr(),
                1,
                buf.as_mut_ptr().cast(),
                buf.len() as i32,
            )
        };
        assert!(n > 0, "plan rc={n}");
        let text = std::str::from_utf8(&buf[..n as usize]).unwrap();
        assert!(
            text.contains("\"prepared\":0"),
            "replaced pack must report prepared=0, got: {text}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
