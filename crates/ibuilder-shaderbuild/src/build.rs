//! `shader_device.build` + `dmsh_build.py` (module level, batches, `translate`, `fin`, summary, `publish_library`) for the iPhone target in source mode.
//!
//! What a build does (the Python's order, its two phases and its batch size kept; everything that was a file, a SQLite row or an image rewrite is a stream here):
//!
//! 1. the profile folder is copied to `<out>/_work/profile/<game>` (the tables are written there; the pipeline reads them from that place) and read: `game.tsv`, the shader map, the answer
//!    table, the pair tables, `bf_want`;
//! 2. every shader's digest (`key::shader_digest`; a vertex shader with pairs takes its pixel shaders') and a look into the cache (`cache::Store`): the **hits** need nothing more;
//! 3. the **misses** as one stream: `jobs` workers, each taking a few shaders at a time (`BuildOptions::xlate_group`), making their jobs (`job_for`), running the translator once over
//!    them and finishing them one by one (`Finisher`) into the cache. A vertex shader with pixel-shader partners (`vs_pad` reads their MSL's locations) is taken as soon as its own
//!    partners are finished (the Python's two phases, per shader instead of a barrier over all of phase 1); its partners are taken first. A group's working folder goes with the group.
//!    A shader that is another one under a second key waits for it and takes its files (`share.rs`);
//! 4. the tables (`c1_full.tsv`, `cb_extent.tsv`: rows came with each shader), the stamp (`inputs.tsv`) and the library image, streamed from the entries in name order.
//!
//! A shader that fails (translator, spirv-cross, `finish`) has no files and is counted by its status, as in the Python; the build still returns its image.
use crate::air_opt::{self, AirOpt};
use crate::cache::{Meta, Store, Stored, write_atomic};
use crate::finish::{Finished, Finisher};
use crate::game::{
    Game, STAMP, ShaderMap, game_dir, load_facts, load_key_set, load_pairs, stamp_text,
};
use crate::jobs::{JobError, XlateOpts, job_for};
use crate::key::{DigestBase, pair_keyed};
use crate::library::{Source, write_image_dedup_with_origins, write_image_with_origins};
use crate::mesh::{RecordPartners, build_mesh_libs};
use crate::order::{self, Priority};
use crate::pvmesh::{self, build_pvm_libs};
use crate::pyjson::{Opts, dumps};
use crate::records::Packages;
use crate::rt_build;
use crate::rt_compile;
use crate::share::{Claim, First, Groups, ShareId, files_of, share_id};
use crate::tablerows::{CB_COMMENT, c1_lines, cb_lines, rows_of, table_head};
use crate::toolmemo::{self, MemoTools};
use crate::tools::CountingTools;
use crate::util::{copy_tree, head_chars, rmtree};
use ibuilder_pipeline::stop;
use ibuilder_shader::tools::{ShaderTools, ToolRun};
use rayon::prelude::*;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;

/// stack of a finishing worker thread
const WORKER_STACK: usize = 8 << 20;

pub struct BuildOptions {
    /// the split's packages (`pkg/{ps,vs,cs,gs}_{data,main}.bin`)
    pub pkg_dir: PathBuf,
    /// the game's profile folder (holds `game.tsv` and the tables) or the folder that holds `<game_id>/`
    pub profile_dir: PathBuf,
    pub game_id: String,
    /// the build's folder: it gets `b-<chain>.img` and `_work/`
    pub out_dir: PathBuf,
    /// the host's chain id (`DMSH_CHAIN`)
    pub chain: String,
    /// threads that translate and finish (the Python's `J`)
    pub jobs: usize,
    /// translator jobs per translator call: a worker takes up to this many shaders at once (fewer near the end, so that no worker sits on several while others are idle), translates
    /// them in one call and finishes them. It changes no output (the translator makes every job on its own, `toolmemo` relies on it too); it trades the per-call cost (a process spawn
    /// on the Mac) against the time a worker holds shaders others could take. Default [`DEFAULT_XLATE_GROUP`], or `IBUILDER_XLATE_GROUP` from the environment; 0 counts as 1
    pub xlate_group: usize,
    /// write `c1_full.tsv` / `cb_extent.tsv` (a full build only)
    pub tables: bool,
    /// the pulling libraries (`_bp`) are built: part of every shader's digest, and what the finisher is told
    pub pulling: bool,
    /// the translation cache folder (`Documents/shadercache`, or the work folder's `cas`)
    pub cas: PathBuf,
    /// a partial build of these shaders (and their paired pixel shaders): 16-hex keys; `None` = every shader of the map
    pub keys: Option<Vec<String>>,
    pub xlate: XlateOpts,
    /// keep `_work/tmp` and the stage folder (debugging)
    pub keep_work: bool,
    /// the process-wide stop request (`ibuilder_pipeline::stop`: the app's Pause and Cancel) ends the build, as `BuildEnv::cancel` does. On for every build of the chain; the live translation of a
    /// running game turns it off (a request that came late is not for the game's shaders)
    pub follow_stop: bool,
    /// the second cache level (`toolmemo`): the translator's and SPIRV-Cross's answers kept in the cache folder, so that a change of the finishing code re-finishes the shaders without
    /// translating them again. Off by default: it about doubles the cache folder, which the pipeline wipes past `shader_cache_gib` (2 GiB by default; see `docs/shaders/SHADERBUILD-RUST.md`)
    pub tool_memo: bool,
    /// the translation cache is KEPT after this build (the pipeline's `shader_cache_keep=1`): its entries are written packed (zstd, about a seventh of their size) instead of linked to the
    /// stage entries, a hit touches its entry so that `ibuilder_pipeline::shaderpack::prune_lru` can drop the least recently used, and the build says so. The digests, the entries' contents and the library are the same
    /// either way (`cache.rs`, "A cache that is kept"). Default: off, or what the pipeline set for this run (`ibuilder_pipeline::shaderpack::cache_keep`)
    pub cache_keep: bool,
    /// the caller removes the cache once the build succeeds: the single-file pack is not rewritten down to its limit at the end. A caller that keeps it after all calls
    /// `packcas::compact_left_pack`
    pub discard_cache: bool,
    /// translate the shaders the game asked for first (`order`: `shader_seen.tsv`, then `pso_manifest.tsv`, then the rest), so that a build that stops early has the game's head done.
    /// No output depends on it. Default on, `IBUILDER_SHADER_PRIORITY=0` off; without those two tables in the profile folder it changes nothing
    pub priority: bool,
    /// Opt-in fast-boot partial build (`IBUILDER_FAST_BOOT=seen|no_effects`).
    pub fast_boot: order::FastBootMode,
    /// Opt-in MSL minification + DCE (`IBUILDER_MSL_MINIFY=1`).
    pub minify_msl: bool,
    /// Opt-in FP16 relaxation of the pixel shaders' `.metal` outputs (`ibuilder_shader::fp16_relax`; the app's `shader_fp16_relax`, Réglages › Expérimental). Default: what the pipeline set
    pub fp16_relax: bool,
    /// Opt-in structural deduplication of the `.metal` outputs (`ibuilder_shader::specialize::structural_key`; the app's `shader_struct_dedup`): a source identical to one already built up to
    /// whitespace and the renaming of SPIRV-Cross's `_<digits>`, with a byte-identical reflection, takes that one's bytes. Default: what the pipeline set
    pub struct_dedup: bool,
    /// Developer-only fragment-shader `fast::` promotion (`IBUILDER_EXPERIMENTAL_FP16_FAST=1`; no app setting: see `shaderpack::fp16_fast_wanted`).
    pub fp16_fast: bool,
    /// Developer-only lazy side-variants (`IBUILDER_UNSAFE_LAZY_VARIANTS=1`; no app setting: see `shaderpack::lazy_variants_wanted`): skips `_bx`/`_bf` and their reflection unless `bf_want` or `fs_uint` needs it.
    pub lazy_variants: bool,
    /// Extent deduplication in `b-*.img`: identical files share one range. The pipeline turns it on (`shaderpack::lib_dedup_wanted`); alone, `IBUILDER_LIB_DEDUP=1` does.
    pub dedup_extents: bool,
    /// The library's text files (sources and reflections) are stored compressed (`ibuilder_libpack`). The pipeline turns it on (`shaderpack::lib_pack_wanted`); alone, `IBUILDER_LIB_PACK=1` does. A live translation's are not.
    pub lib_pack: bool,
    /// Opt-in single-file append-only CAS (`IBUILDER_SINGLE_FILE_CAS=1`).
    pub single_file_cas: bool,
    /// the single-file cache's bound in bytes (0 = unbounded): the pack is compacted, least recently used first, when it passes it by a quarter. Default: what the pipeline set (`shader_cache_gib`)
    pub pack_limit_bytes: u64,
    /// The free space of a folder (-1: unknown), asked once the build knows what it has to make: a build that cannot fit is refused before the first translation (`space_need`).
    /// `None`: not checked (a live translation, the tools). Default: what the pipeline set for this run (`ibuilder_pipeline::shaderpack::space_gate`)
    pub free_space: Option<fn(&Path) -> i64>,
    /// The same without the purgeable space, which the system may not give back in time: raw records are chosen on this one. Asked only along with `free_space`.
    pub free_space_strict: Option<fn(&Path) -> i64>,
    /// On-device AIR (`.metallib`) emitter: translates eligible `vs`/`ps`/`cs` SPIR-V directly to iOS 18 AIR 2.7 `.metallib` with transparent `.metal` fallback.
    /// Part of the translation-cache key. The pipeline always sets it explicitly (stage 3: `BuildRequest::air_emit`; a live translation: the pack's `LiveRequest::air_emit`);
    /// `new` only gives the default of a build nothing configured: `IBUILDER_AIR_EMIT` from the process environment, else `shaderpack::AIR_EMIT_DEFAULT` (`default_air_emit`).
    pub air_emit: bool,
    /// Shaders whose converted library Metal refused on this device (engine-patches-next/0996), made by this same AIR compiler: they are kept as Metal text ([`AIR_REFUSED`]). Their cache entries
    /// are apart from the converted ones, and no other shader's entry changes.
    pub air_refused: BTreeSet<String>,
    /// Extra `user(locnN)` padding positions for live-translated vertex shaders of a single-stage
    /// game (`# cover: single-stage` in `shader_pairs.tsv`). Empty for every normal build and for
    /// games without a single-stage cover, changing neither digests nor outputs.
    pub live_cover_locs: BTreeSet<u32>,
    /// The libraries that draw per-vertex attributes (LDTRAM) on a GPU before Apple10 are made (`pvmesh`): `<key>_bpv` of each pixel shader that reads them, `<key>_bm` of the vertex shaders of a game
    /// that has one. Default: whether this device's GPU may need them (`pvmesh::fallback_wanted`)
    pub pv_fallback: bool,
    /// The attributes the pixel shaders of the library a live translation adds to read per vertex: empty for every other build, and for a game without such shaders
    pub live_pv_locs: BTreeSet<u32>,
}

fn env_bool(name: &str) -> bool {
    ibuilder_pipeline::env::rust_option(name)
        .map(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "on" | "yes" | "true"
            )
        })
        .unwrap_or(false)
}

fn default_fast_boot() -> order::FastBootMode {
    // the build that completes a partial pack builds every shader, whatever the setting or the environment says
    if ibuilder_pipeline::shaderpack::complete_partial() {
        return order::FastBootMode::Off;
    }
    if let Some(v) = ibuilder_pipeline::env::rust_option("IBUILDER_FAST_BOOT") {
        let m = order::FastBootMode::parse(&v);
        if m != order::FastBootMode::Off {
            return m;
        }
    }
    match ibuilder_pipeline::shaderpack::fast_boot_mode() {
        1 => order::FastBootMode::SeenAndCore,
        2 => order::FastBootMode::NoEffects,
        _ => order::FastBootMode::Off,
    }
}

/// `IBUILDER_SHADER_PRIORITY` (`0` turns the priority order off)
pub fn default_priority() -> bool {
    std::env::var("IBUILDER_SHADER_PRIORITY").map_or(true, |v| v.trim() != "0")
}

/// What a build's translator call holds by default: 8 jobs to bound per-worker peak memory while amortizing FFI overhead
pub const DEFAULT_XLATE_GROUP: usize = 8;

/// [`DEFAULT_XLATE_GROUP`], or `IBUILDER_XLATE_GROUP` (a number from 1 to 64) from the process environment: a measuring knob that needs no option on the callers
pub fn default_xlate_group() -> usize {
    std::env::var("IBUILDER_XLATE_GROUP")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|n| (1..=64).contains(n))
        .unwrap_or(DEFAULT_XLATE_GROUP)
}

impl BuildOptions {
    pub fn new(
        pkg_dir: &Path,
        profile_dir: &Path,
        game_id: &str,
        out_dir: &Path,
        chain: &str,
        cas: &Path,
    ) -> BuildOptions {
        BuildOptions {
            pkg_dir: pkg_dir.to_path_buf(),
            profile_dir: profile_dir.to_path_buf(),
            game_id: game_id.to_string(),
            out_dir: out_dir.to_path_buf(),
            chain: chain.to_string(),
            jobs: 4,
            xlate_group: default_xlate_group(),
            tables: true,
            pulling: true,
            cas: cas.to_path_buf(),
            keys: None,
            xlate: XlateOpts::default(),
            keep_work: false,
            follow_stop: true,
            tool_memo: ibuilder_pipeline::shaderpack::tool_memo(),
            cache_keep: ibuilder_pipeline::shaderpack::cache_keep(),
            discard_cache: false,
            priority: default_priority(),
            fast_boot: default_fast_boot(),
            minify_msl: env_bool("IBUILDER_MSL_MINIFY")
                || ibuilder_pipeline::shaderpack::msl_minify(),
            fp16_fast: ibuilder_pipeline::shaderpack::fp16_fast(),
            fp16_relax: ibuilder_pipeline::shaderpack::fp16_relax(),
            struct_dedup: ibuilder_pipeline::shaderpack::struct_dedup(),
            lazy_variants: ibuilder_pipeline::shaderpack::lazy_variants(),
            dedup_extents: env_bool("IBUILDER_LIB_DEDUP")
                || ibuilder_pipeline::shaderpack::lib_dedup(),
            lib_pack: env_bool("IBUILDER_LIB_PACK") || ibuilder_pipeline::shaderpack::lib_pack(),
            single_file_cas: default_single_file_cas(),
            pack_limit_bytes: ibuilder_pipeline::shaderpack::pack_limit(),
            free_space: ibuilder_pipeline::shaderpack::space_gate()
                .then_some(ibuilder_pipeline::sys::free_bytes),
            free_space_strict: Some(ibuilder_pipeline::sys::free_bytes_strict),
            air_emit: default_air_emit(),
            air_refused: BTreeSet::new(),
            live_cover_locs: BTreeSet::new(),
            pv_fallback: pvmesh::fallback_wanted(),
            live_pv_locs: BTreeSet::new(),
        }
    }
}

/// What `BuildOptions::new` sets `single_file_cas` to: `IBUILDER_SINGLE_FILE_CAS=1`, or what the pipeline set for this run
pub fn default_single_file_cas() -> bool {
    env_bool("IBUILDER_SINGLE_FILE_CAS") || ibuilder_pipeline::shaderpack::single_file_cas()
}

/// What `BuildOptions::new` sets `air_emit` to: `IBUILDER_AIR_EMIT` when it says yes or no, else `shaderpack::AIR_EMIT_DEFAULT` (the default `shaderpack::air_emit_wanted` falls back to).
/// No process-wide switch is read: a pipeline build passes its choice explicitly.
pub fn default_air_emit() -> bool {
    ibuilder_pipeline::env::rust_option("IBUILDER_AIR_EMIT")
        .and_then(|v| ibuilder_pipeline::shaderpack::parse_air_emit(&v))
        .unwrap_or(ibuilder_pipeline::shaderpack::AIR_EMIT_DEFAULT)
}

pub struct BuildEnv<'a> {
    pub tools: &'a dyn ShaderTools,
    pub finisher: &'a dyn Finisher,
    /// every line the Python printed or logged, including the progress lines (`cache check: 12/300 shaders`, `compiling: 12/300 shaders`); called from any thread
    pub log: &'a (dyn Fn(&str) + Sync),
    /// set to stop the build (it returns the error `"cancelled"`): the workers finish the shader in hand and start no other, so at most one shader per worker is done after the flag is raised.
    /// The process-wide request (`ibuilder_pipeline::stop`, `BuildOptions::follow_stop`) stops it the same way.
    pub cancel: Option<&'a AtomicBool>,
}

#[derive(Clone, Debug)]
pub struct ShaderResult {
    pub key: String,
    /// `"ok"`, or the failure kind
    pub status: String,
    pub detail: String,
}

#[derive(Clone, Debug, Default)]
pub struct BuildReport {
    pub image: PathBuf,
    pub shaders: usize,
    pub ok: usize,
    /// status -> count, failures only
    pub failed: BTreeMap<String, usize>,
    pub failures: Vec<ShaderResult>,
    pub cache_hit: usize,
    pub cache_miss: usize,
    pub files: usize,
    pub bytes: u64,
    pub c1_unproven: usize,
    pub cb_shaders: usize,
    pub inputs_digest: String,
    /// vertex / geometry pairs the profile asks mesh libraries for (`dmsh_mesh.py`, `mesh_finish`): libraries built, pairs lacking a library of the two shaders, pairs `compose` refused
    pub mesh_built: usize,
    pub mesh_missing: usize,
    pub mesh_not_composed: usize,
    /// ray-tracing modules (stage `rt` / `raytracing`) the map lists: left out of the per-shader path and built into universal `rt_library` product(s) per RTCore fingerprint
    pub rt_modules: usize,
    /// universal ray-tracing libraries built or restored from cache in this build
    pub rt_libraries: usize,
    pub translate_calls: u64,
    pub translate_s: f64,
    pub spirv_cross_calls: u64,
    pub spirv_cross_s: f64,
    pub wall_s: f64,
    pub digest_s: f64,
    pub library_s: f64,
    /// the tool memo (`BuildOptions::tool_memo`): translator jobs and SPIRV-Cross calls answered from it, and run for real while it was on (0 when it is off)
    pub memo_xlate_hits: u64,
    pub memo_xlate_misses: u64,
    pub memo_cross_hits: u64,
    pub memo_cross_misses: u64,
    pub partial: bool,
    pub total_map_shaders: usize,
    pub air_emitted: usize,
    pub air_fallback: usize,
    pub air_fallback_reasons: Vec<(String, usize)>,
}

// ------------------------------------------------------------------------------------------------------------------------- the stream

/// Where the workers take the misses from (indices into the build's misses, in key order). Every shader without pairs is ready from the start, the pixel shaders that paired vertex
/// shaders wait for first; a paired vertex shader is ready once the last of its partners this build finishes is done (finished or failed: what the old phase 2 saw after its barrier,
/// per shader), and is then taken before any other.
struct Sched {
    m: Mutex<SchedState>,
    cv: Condvar,
    /// miss -> the paired vertex shaders (misses) waiting for it
    dependents: Vec<Vec<usize>>,
    nj: usize,
    group: usize,
}

struct SchedState {
    /// paired vertex shaders whose partners are done: taken first
    released: VecDeque<usize>,
    ready: VecDeque<usize>,
    /// miss -> its partners not done yet (paired vertex shaders only)
    left: Vec<usize>,
    /// shaders still waiting: a paired vertex shader for a partner, a shader for the first of its group (`share.rs`)
    waiting: usize,
    /// a worker ended by a panic: nobody takes work any more (the scope then hands the panic on instead of the others waiting for its shaders)
    broken: bool,
}

/// how often a worker with nothing to take looks at the stop request (a stop is one byte, nobody signals it)
const IDLE_POLL: std::time::Duration = std::time::Duration::from_millis(50);

impl Sched {
    fn new(
        misses: &[String],
        pairs: &HashMap<String, BTreeSet<String>>,
        nj: usize,
        group: usize,
        classes: &[u8],
    ) -> Sched {
        let index: HashMap<&str, usize> = misses
            .iter()
            .enumerate()
            .map(|(i, k)| (k.as_str(), i))
            .collect();
        let mut dependents = vec![Vec::new(); misses.len()];
        let mut left = vec![0usize; misses.len()];
        let mut released = VecDeque::new();
        let mut waiting = 0usize;
        for (v, k) in misses.iter().enumerate() {
            let Some(ps) = pairs.get(k) else {
                continue;
            };
            for p in ps {
                // a partner this build finishes now. A partner that has pairs itself is not waited for (the old phase 2 did not wait for its own shaders either; no profile seen has
                // one): waiting for it could wait forever. A hit or a shader the map lacks is no wait (its locations are known, or never will be)
                if let Some(&i) = index.get(p.as_str())
                    && !pairs.contains_key(p)
                {
                    dependents[i].push(v);
                    left[v] += 1;
                }
            }
            if left[v] == 0 {
                released.push_back(v);
            } else {
                waiting += 1;
            }
        }
        // the shaders without pairs, in the order they are taken: by class (`order`: what the game asked for first; one class when the build has no such order), a pixel shader that a
        // vertex shader waits for before the others of its class, then the order of `misses`. With one class this is the order the build always had
        let mut eff: Vec<u8> = classes.to_vec();
        eff.resize(misses.len(), 0);
        crate::order::inherit(&mut eff, &dependents);
        let mut firsts: Vec<usize> = (0..misses.len())
            .filter(|i| !pairs.contains_key(&misses[*i]))
            .collect();
        firsts.sort_by_key(|&i| (eff[i], dependents[i].is_empty(), i));
        let ready: VecDeque<usize> = firsts.into_iter().collect();
        Sched {
            m: Mutex::new(SchedState {
                released,
                ready,
                left,
                waiting,
                broken: false,
            }),
            cv: Condvar::new(),
            dependents,
            nj,
            group: group.max(1),
        }
    }

    /// The next shaders for one translator call: up to `group`, fewer when less than `group` per worker is ready (the end of the build, or vertex shaders released one by one).
    /// `None`: nothing is left to take (every shader is taken, or a stop)
    fn take(&self, sh: &Shared) -> Option<Vec<usize>> {
        let mut g = self.m.lock().unwrap();
        loop {
            if g.broken || sh.stopping() {
                return None;
            }
            let avail = g.released.len() + g.ready.len();
            if avail > 0 {
                let n = self.group.min(avail.div_ceil(self.nj));
                let mut out = Vec::with_capacity(n);
                while out.len() < n {
                    match g.released.pop_front().or_else(|| g.ready.pop_front()) {
                        Some(i) => out.push(i),
                        None => break,
                    }
                }
                return Some(out);
            }
            if g.waiting == 0 {
                return None;
            }
            g = self.cv.wait_timeout(g, IDLE_POLL).unwrap().0;
        }
    }

    /// A shader that was taken waits for another one: the workers with nothing to take stay
    fn park(&self) {
        self.m.lock().unwrap().waiting += 1;
    }

    /// Parked shaders are to be taken again, before any other
    fn unpark(&self, them: Vec<usize>) {
        if them.is_empty() {
            return;
        }
        let mut g = self.m.lock().unwrap();
        g.waiting -= them.len();
        g.released.extend(them);
        drop(g);
        self.cv.notify_all();
    }

    /// shader `i` is done (finished, or failed): the vertex shaders that waited for it alone are ready
    fn done(&self, i: usize) {
        let deps = &self.dependents[i];
        if deps.is_empty() {
            return;
        }
        let mut g = self.m.lock().unwrap();
        let mut any = false;
        for &v in deps {
            g.left[v] -= 1;
            if g.left[v] == 0 {
                g.released.push_back(v);
                g.waiting -= 1;
                any = true;
            }
        }
        drop(g);
        if any {
            self.cv.notify_all();
        }
    }
}

/// Set on a worker's stack: a worker that ends by a panic tells the others to stop taking work (with `panic = "abort"` the process ends anyway)
struct BreakOnPanic<'a>(&'a Sched);

impl Drop for BreakOnPanic<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            if let Ok(mut g) = self.0.m.lock() {
                g.broken = true;
            }
            self.0.cv.notify_all();
        }
    }
}

/// progress lines, at most one every half second per step (the Python's `progress()`), and the last one of a step always
struct Progress<'a> {
    log: &'a (dyn Fn(&str) + Sync),
    last: Mutex<Instant>,
}

impl<'a> Progress<'a> {
    fn new(log: &'a (dyn Fn(&str) + Sync)) -> Self {
        Progress {
            log,
            last: Mutex::new(
                Instant::now()
                    .checked_sub(std::time::Duration::from_secs(10))
                    .unwrap_or_else(Instant::now),
            ),
        }
    }
    fn step(&self, step: &str, done: usize, total: usize, force: bool) {
        let mut l = self.last.lock().unwrap();
        if !force && l.elapsed().as_millis() < 500 {
            return;
        }
        *l = Instant::now();
        (self.log)(&format!("{step}: {done}/{total} shaders"));
    }
}

// ------------------------------------------------------------------------------------------------------------------------- shared state

/// A pending job: (the job, its c1).
type PendingJob = (Map<String, Value>, Vec<u8>);

/// The shaders one worker translates in one translator call and then finishes, one after the other; its working folder goes with it
struct Group {
    dir: PathBuf,
    /// key -> (the job, its c1), taken by the shader's `fin`
    jobs: HashMap<String, PendingJob>,
    /// in-memory code buffers when running zero-disk
    codes: HashMap<String, Vec<u8>>,
    /// in-memory translator outputs when running zero-disk
    mem_items: HashMap<String, ibuilder_shader::tools::MemXlateItem>,
    /// key -> (status, detail) for shaders that never got a job
    pre_fail: HashMap<String, (String, String)>,
    /// the translator's `[RED] key: message` lines
    xerr: HashMap<String, String>,
    /// the shaders that are the first of their group (`share.rs`)
    firsts: HashMap<String, ShareId>,
    /// those that wait for the first of theirs: not this worker's any more
    parked: HashSet<String>,
    /// those that take the files of the first of theirs
    copies: HashMap<String, SharedFiles>,
}

/// A shader's entry made from the first of its group
struct SharedFiles {
    first: Arc<First>,
    meta: Meta,
    files: Vec<(String, Vec<u8>)>,
}

impl Drop for Group {
    fn drop(&mut self) {
        // always: the zero-disk path writes nothing here, but a finisher that falls back to files (the `gs` stage, a tool without an in-memory entry) makes the folder itself
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

struct XlateDedupCache {
    entries: HashMap<[u8; 32], (String, ibuilder_shader::tools::MemXlateItem)>,
    bytes: usize,
}

impl XlateDedupCache {
    const MAX_ENTRIES: usize = 4096;
    const MAX_BYTES: usize = 48 * 1024 * 1024;

    fn new() -> Self {
        Self {
            entries: HashMap::new(),
            bytes: 0,
        }
    }

    fn get(&self, hash: &[u8; 32], key: &str) -> Option<ibuilder_shader::tools::MemXlateItem> {
        let (orig_key, item) = self.entries.get(hash)?;
        let mut cloned = item.clone();
        if orig_key != key
            && let Ok(mut v) = serde_json::from_slice::<Value>(&cloned.res_json)
            && let Some(obj) = v.as_object_mut()
        {
            obj.insert("key".into(), Value::String(key.to_string()));
            if let Ok(bytes) = serde_json::to_vec(&v) {
                cloned.res_json = bytes;
            }
        }
        Some(cloned)
    }

    fn insert(&mut self, hash: [u8; 32], key: String, item: ibuilder_shader::tools::MemXlateItem) {
        if self.entries.contains_key(&hash) || self.entries.len() >= Self::MAX_ENTRIES {
            return;
        }
        let item_bytes =
            item.spv.len() + item.reader_spv.as_ref().map_or(0, Vec::len) + item.res_json.len();
        if self.bytes.saturating_add(item_bytes) > Self::MAX_BYTES {
            return;
        }
        self.bytes += item_bytes;
        self.entries.insert(hash, (key, item));
    }
}

fn xlate_dedup_hash(job: &serde_json::Map<String, Value>, code: &[u8]) -> [u8; 32] {
    let mut norm = serde_json::Map::with_capacity(job.len());
    for (k, v) in job {
        if k != "key" && k != "code" {
            norm.insert(k.clone(), v.clone());
        }
    }
    let mut h = Sha256::new();
    h.update(dumps(&Value::Object(norm), &Opts::COMPACT_SORTED).as_bytes());
    h.update([0u8]);
    h.update(code);
    h.finalize().into()
}

struct StructDedupCache {
    entries: HashMap<String, Arc<Vec<u8>>>,
    bytes: usize,
}

impl StructDedupCache {
    const MAX_ENTRIES: usize = 4096;
    const MAX_BYTES: usize = 48 * 1024 * 1024;

    fn new() -> Self {
        Self {
            entries: HashMap::new(),
            bytes: 0,
        }
    }

    fn get(&self, key: &str) -> Option<&Arc<Vec<u8>>> {
        self.entries.get(key)
    }

    fn insert(&mut self, key: String, data: Vec<u8>) {
        if self.entries.contains_key(&key) || self.entries.len() >= Self::MAX_ENTRIES {
            return;
        }
        let item_bytes = key.len() + data.len();
        if self.bytes.saturating_add(item_bytes) > Self::MAX_BYTES {
            return;
        }
        self.bytes += item_bytes;
        self.entries.insert(key, Arc::new(data));
    }
}

/// `struct_dedup`: each `.metal` output of `key` whose source is structurally identical (`specialize::structural_key`: whitespace and a consistent renaming of
/// `_<digits>` only, comments kept) to one this build already finished under the same output suffix, AND whose reflection (`<stem>.json`, or none) is
/// that one's but for the names of its shader, takes that one's bytes. Interchangeable by construction; identical bytes then share the library's dedup and Metal's compile cache.
fn struct_dedup_outputs(sh: &Shared<'_>, key: &str, outputs: &mut [(String, Vec<u8>)]) {
    let refl: HashMap<String, Vec<u8>> = outputs
        .iter()
        .filter(|(n, _)| n.ends_with(".json"))
        .map(|(n, d)| (n.clone(), d.clone()))
        .collect();
    for (name, data) in outputs.iter_mut() {
        let Some(stem) = name.strip_suffix(".metal") else {
            continue;
        };
        let Some(suffix) = name.strip_prefix(key) else {
            continue;
        };
        let Ok(text) = std::str::from_utf8(data) else {
            continue;
        };
        let refl_digest: String = match refl.get(&format!("{stem}.json")) {
            Some(j) => {
                // Which shader the reflection is of (`Ctx::refl_names`) is not what it says of it: left in, no two would ever be equal.
                let canonical = serde_json::from_slice::<Value>(j).ok().and_then(|mut v| {
                    let obj = v.as_object_mut()?;
                    for own in ["key", "dm_ctl", "source", "pc_paired"] {
                        obj.remove(own);
                    }
                    Some(dumps(&v, &Opts::COMPACT_SORTED).into_bytes())
                });
                let bytes = canonical.as_deref().unwrap_or(j.as_slice());
                Sha256::digest(bytes)
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect()
            }
            None => "-".into(),
        };
        let k = format!(
            "{suffix}\0{}\0{refl_digest}",
            ibuilder_shader::specialize::structural_key(text)
        );
        let mut map = sh.struct_sources.lock().unwrap();
        match map.get(&k) {
            Some(first) if first.as_slice() != data.as_slice() => {
                *data = first.as_ref().clone();
                sh.struct_dedup_hits.fetch_add(1, Ordering::Relaxed);
            }
            Some(_) => {}
            None => {
                map.insert(k, data.clone());
            }
        }
    }
}

struct Shared<'a> {
    env: &'a BuildEnv<'a>,
    /// the caller's tools, counted, behind the tool memo when it is on
    tools: &'a dyn ShaderTools,
    o: &'a BuildOptions,
    map: &'a ShaderMap,
    facts: &'a HashMap<String, Value>,
    pairs: &'a HashMap<String, BTreeSet<String>>,
    packs: &'a Packages,
    store: &'a Store,
    tmp: PathBuf,
    digests: &'a HashMap<String, String>,
    /// key -> the shader's entry (hits and finished shaders)
    stored: Mutex<HashMap<String, Arc<Stored>>>,
    /// key -> the `user(locnN)` numbers of the finished shaders' MSL (a pixel shader's matter to its paired vertex shaders)
    locs: Mutex<HashMap<String, BTreeSet<u32>>>,
    results: Mutex<Vec<ShaderResult>>,
    done: AtomicUsize,
    total: usize,
    progress: Progress<'a>,
    /// a stop was seen: kept, so that a request withdrawn while the build winds down cannot turn it back into a complete one with shaders missing
    stopped: AtomicBool,
    marks: Marks,
    live_prep_count: AtomicUsize,
    mesh_vs_keys: HashSet<String>,
    air_direct_hits: AtomicUsize,
    /// reason → (count, the smallest key that fell back for it: one shader to reproduce it with)
    air_fallback_reasons: Mutex<HashMap<String, (usize, String)>>,
    air_side_fallback: AtomicUsize,
    air_side_fallback_reasons: Mutex<HashMap<String, (usize, String)>>,
    xlate_dedup: Mutex<XlateDedupCache>,
    xlate_dedup_hits: AtomicUsize,
    /// `struct_dedup`: (shader-relative output name, structural key, reflection digest) -> the first source built with that key (bounded)
    struct_sources: Mutex<StructDedupCache>,
    struct_dedup_hits: AtomicUsize,
    /// `first_sample`: the game's `shader_first_sample_kill` says `drop`, and the pixel shaders whose discard left
    first_sample_drop: bool,
    first_sample_dropped: AtomicUsize,
    /// `fp16_relax`: the pixel-shader sources that had at least one temporary relaxed
    fp16_relaxed: AtomicUsize,
    /// the distinct shaders of this build, and how many took the files of one
    groups: Groups,
    shared: AtomicUsize,
    /// this build appends raw records because they fitted when it began: asked again as it goes (`watch_space`)
    raw_records: AtomicBool,
    keys: &'a [String],
    /// the split record's bytes of each of `keys`
    code_sizes: &'a [u64],
    /// shaders that were in the cache already
    hit: usize,
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
struct AirOutputCounts {
    emitted: usize,
    fallback: usize,
    bx: usize,
    bf: usize,
    bv: usize,
}

/// Counts `.metallib` vs `.metal` fallback across every shader in the finished library (both freshly translated
/// misses and CAS/cache hits), so `air_emitted + air_fallback == ok` even after a resumed or cached build.
fn count_air_outputs<'a>(
    entries: impl IntoIterator<Item = &'a [(String, u64, u64)]>,
) -> AirOutputCounts {
    let mut c = AirOutputCounts::default();
    for files in entries {
        let mut has_core = false;
        let mut has_bx = false;
        let mut has_bf = false;
        let mut has_bv = false;
        for (name, _, _) in files {
            if name.ends_with("_b.metallib") {
                has_core = true;
            } else if name.ends_with("_bx.metallib") {
                has_bx = true;
            } else if name.ends_with("_bf.metallib") {
                has_bf = true;
            } else if name.ends_with("_bv.metallib") {
                has_bv = true;
            }
        }
        if has_core {
            c.emitted += 1;
            if has_bx {
                c.bx += 1;
            }
            if has_bf {
                c.bf += 1;
            }
            if has_bv {
                c.bv += 1;
            }
        } else {
            c.fallback += 1;
        }
    }
    c
}

fn tally_reason(map: &Mutex<HashMap<String, (usize, String)>>, key: &str, reason: String) {
    let mut m = map.lock().unwrap();
    let e = m.entry(reason).or_insert_with(|| (0, key.to_string()));
    e.0 += 1;
    if key < e.1.as_str() {
        e.1 = key.to_string(); // the same example whatever order the workers finish in
    }
}

/// Why a shader of `BuildOptions::air_refused` stayed `.metal`, in `air_fallback.tsv`
pub const AIR_REFUSED: &str = "metal:refused";

/// Whether the shader is to become a `.metallib` at all
fn wants_air(o: &BuildOptions, key: &str) -> bool {
    o.air_emit && !o.air_refused.contains(key)
}

fn record_air_fallback(sh: &Shared<'_>, key: &str, reason: String) {
    tally_reason(&sh.air_fallback_reasons, key, reason);
}

fn record_air_side_fallback(sh: &Shared<'_>, key: &str, reason: String) {
    sh.air_side_fallback.fetch_add(1, Ordering::Relaxed);
    tally_reason(&sh.air_side_fallback_reasons, key, reason);
}

/// The file every pack built with AIR keeps beside `pack.txt` (`AIR_FALLBACK_TSV`): EVERY reason a shader (`core`: its `_b`) or a side
/// variant (`side`: `_bx` / `_bf` / `_bv`) stayed `.metal` for, with its count and one key to reproduce it with; what the log line's
/// top 8 leave out.  `translated` / `from_cache`: this build's own shaders and those taken from the cache (not counted again).
pub const AIR_FALLBACK_TSV: &str = "air_fallback.tsv";

pub fn air_fallback_tsv(
    core: &[(String, usize, String)],
    side: &[(String, usize, String)],
    translated: usize,
    from_cache: usize,
) -> String {
    let mut t = format!(
        "# air_fallback v1\n# compiler\t{}\n# translated\t{translated}\n# from_cache\t{from_cache}\n",
        ibuilder_air::COMPILER_FP
    );
    for (kind, list) in [("core", core), ("side", side)] {
        for (reason, n, key) in list {
            let clean = |x: &str| x.replace(['\t', '\n', '\r'], " ");
            t.push_str(&format!("{kind}\t{}\t{n}\t{}\n", clean(reason), clean(key)));
        }
    }
    t
}

/// A reason map, most frequent first (then by name): the order of the log line and of `air_fallback.tsv`.
fn sorted_reasons(map: &Mutex<HashMap<String, (usize, String)>>) -> Vec<(String, usize, String)> {
    let mut v: Vec<(String, usize, String)> = map
        .lock()
        .unwrap()
        .iter()
        .map(|(r, (n, k))| (r.clone(), *n, k.clone()))
        .collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    v
}

/// How many shaders of each class the build still has to finish, and when the last of a class was: one log line each (`order.rs`)
struct Marks {
    class: HashMap<String, u8>,
    left: [AtomicUsize; 3],
    total: usize,
    t0: Instant,
    /// finished so far, in all classes
    done: AtomicUsize,
    on: bool,
}

impl Marks {
    fn is_priority(&self, key: &str) -> bool {
        self.class.get(key).copied() == Some(0)
    }

    fn new(misses: &[String], classes: &[u8]) -> Marks {
        let n = order::counts(classes);
        // only a build with more than one class has a head worth a line
        let on = n.iter().filter(|c| **c > 0).count() > 1;
        Marks {
            class: if on {
                misses
                    .iter()
                    .cloned()
                    .zip(classes.iter().copied())
                    .collect()
            } else {
                HashMap::new()
            },
            left: [
                AtomicUsize::new(n[0]),
                AtomicUsize::new(n[1]),
                AtomicUsize::new(n[2]),
            ],
            total: misses.len(),
            t0: Instant::now(),
            done: AtomicUsize::new(0),
            on,
        }
    }

    /// `key` is finished (made or failed): says so when it was the last of its class
    fn finished(&self, key: &str, log: &(dyn Fn(&str) + Sync)) {
        if !self.on {
            return;
        }
        let done = self.done.fetch_add(1, Ordering::SeqCst) + 1;
        let Some(&c) = self.class.get(key) else {
            return;
        };
        if self.left[c as usize].fetch_sub(1, Ordering::SeqCst) == 1 && c < 2 {
            log(&format!(
                "shader order: {} are all finished: {done} of {} shaders ({:.0}%) at {:.0} s into the translation",
                order::NAMES[c as usize],
                self.total,
                100.0 * done as f64 / self.total.max(1) as f64,
                self.t0.elapsed().as_secs_f64()
            ));
        }
    }
}

/// the build's own token or the process-wide request
fn stop_asked(env: &BuildEnv, o: &BuildOptions) -> bool {
    env.cancel
        .map(|c| c.load(Ordering::SeqCst))
        .unwrap_or(false)
        || (o.follow_stop && stop::requested() != stop::NONE)
}

impl Shared<'_> {
    fn log(&self, s: &str) {
        (self.env.log)(s);
    }

    /// True from the first time a stop is seen on. One relaxed load of the process-wide byte per call when there is none.
    fn stopping(&self) -> bool {
        if self.stopped.load(Ordering::Relaxed) {
            return true;
        }
        if stop_asked(self.env, self.o) {
            if !self.stopped.swap(true, Ordering::SeqCst) {
                let kind = if self.o.follow_stop {
                    stop::requested()
                } else {
                    stop::NONE
                };
                self.log(&format!(
                    "[stop] the shader build was asked to {}: the shaders in hand are finished and kept, no other is started ({}/{} done)",
                    if kind == stop::PAUSE { "pause" } else { "stop" },
                    self.done.load(Ordering::SeqCst),
                    self.total
                ));
            }
            return true;
        }
        false
    }

    fn finished_one(&self) {
        let n = self.done.fetch_add(1, Ordering::SeqCst) + 1;
        self.progress.step("compiling", n, self.total, false);
        if (n - self.hit).is_multiple_of(MEASURE_MIN) {
            self.watch_space();
        }
    }

    /// The estimate the build began with can be far under what its shaders really take: the finished ones say what the rest will. When that no longer fits, the records
    /// still to write are compressed (those in the cache stay raw, a pack holds both)
    fn watch_space(&self) {
        if !self.raw_records.load(Ordering::Relaxed) {
            return;
        }
        let Some(have) = self
            .o
            .free_space
            .and_then(|free| u64::try_from(free(&self.o.out_dir)).ok())
            .map(|have| unpurged(self.o, &self.o.out_dir, have))
        else {
            return;
        };
        let (mut made, mut left) = (Made::default(), 0u64);
        {
            let stored = self.stored.lock().unwrap();
            for (k, code) in self.keys.iter().zip(self.code_sizes) {
                match stored.get(k) {
                    Some(st) => made.add(*code, st.total_bytes()),
                    None => left += code,
                }
            }
        }
        if raw_records_outgrow(&made, left, have) && self.raw_records.swap(false, Ordering::Relaxed)
        {
            self.store.compress_pack();
            self.log(&format!(
                "shader cache: {:.1} GB free is short for what is left of this build: the entries still to write are compressed, which takes longer and less space",
                have as f64 / (1u64 << 30) as f64
            ));
        }
    }

    fn record_result(&self, key: &str, status: &str, detail: &str) {
        self.results.lock().unwrap().push(ShaderResult {
            key: key.to_string(),
            status: status.to_string(),
            detail: detail.to_string(),
        });
    }
}

/// `xlate_errors`: `[RED] <key>: <message>` lines of the translator's stderr
pub(crate) fn parse_xlate_errors(stderr: &str, into: &mut HashMap<String, String>) {
    for ln in stderr.lines() {
        let Some(rest) = ln.strip_prefix("[RED] ") else {
            continue;
        };
        let key: String = rest
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect();
        if key.is_empty() {
            continue;
        }
        if let Some(msg) = rest[key.len()..].strip_prefix(": ") {
            into.insert(key, head_chars(msg, 160));
        }
    }
}

/// Why a shader has no translation when the translator named no reason for it: what it said of the whole call, with its return code (« no spv » alone left nothing to work from).
fn no_output(rc: i32, stderr: &str) -> String {
    let said = stderr
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("nothing said");
    head_chars(&format!("no spv (translator rc {rc}: {said})"), 200)
}

/// [`no_output`] for the shaders of a call through files that have neither a `.spv` nor a reason.
fn note_silent(keys: &[&str], dir: &Path, r: &ToolRun, xerr: &mut HashMap<String, String>) {
    for &k in keys {
        if !xerr.contains_key(k) && !dir.join(format!("{k}.spv")).exists() {
            xerr.insert(k.to_string(), no_output(r.rc, &r.stderr));
        }
    }
}

/// `translate(batch)` for one worker's group: the shaders' jobs, and one translator call over them (the Python's `miss[i::nj]` chunk of a batch, here the group). A stop seen while the jobs
/// are made leaves the rest without one and calls no translator: the worker starts none of them.
/// `taken`: the shaders' places in `sched`. Of a group of the same shader only the first is translated (`share.rs`): the others are parked, or already have its files
fn translate_group(sh: &Shared, sched: &Sched, id: usize, taken: &[usize], keys: &[&str]) -> Group {
    let dir = sh.tmp.join(format!("group_{id}"));
    let in_mem = !sh.o.tool_memo && sh.tools.supports_in_memory();
    if !in_mem {
        let _ = std::fs::create_dir_all(&dir);
    }
    let mut jobs: HashMap<String, PendingJob> = HashMap::new();
    let mut codes: HashMap<String, Vec<u8>> = HashMap::new();
    let mut mem_items: HashMap<String, ibuilder_shader::tools::MemXlateItem> = HashMap::new();
    let mut order: Vec<&str> = Vec::new();
    let mut pre_fail: HashMap<String, (String, String)> = HashMap::new();
    let mut xerr: HashMap<String, String> = HashMap::new();
    let mut firsts: HashMap<String, ShareId> = HashMap::new();
    let mut parked: HashSet<String> = HashSet::new();
    let mut copies: HashMap<String, SharedFiles> = HashMap::new();
    for (&m, &k) in taken.iter().zip(keys) {
        if sh.stopping() {
            return Group {
                dir,
                jobs,
                codes,
                mem_items,
                pre_fail,
                xerr,
                firsts,
                parked,
                copies,
            };
        }
        let (name, _) = &sh.map.loc[k];
        let code_path = dir.join(format!("{k}.bin"));
        let made = sh
            .packs
            .record(name, k)
            .map_err(JobError::Red)
            .and_then(|rec| {
                job_for(
                    k,
                    name,
                    &rec,
                    &code_path.to_string_lossy(),
                    sh.facts.get(k),
                    &sh.o.xlate,
                )
            });
        match made {
            Ok(j) => {
                let mut copy = None;
                if let Some(sid) = identity(sh, k, &j.job, &j.code) {
                    match sh.groups.claim(sid, m, || sched.park()) {
                        Claim::First => {
                            firsts.insert(k.to_string(), sid);
                        }
                        Claim::Wait => {
                            parked.insert(k.to_string());
                            continue;
                        }
                        Claim::Same(first) => copy = copy_of(sh, first, k),
                        Claim::Apart => {}
                    }
                }
                for n in &j.notes {
                    sh.log(n);
                }
                if let Some(c) = copy {
                    copies.insert(k.to_string(), c);
                    continue;
                }
                if in_mem {
                    codes.insert(k.to_string(), j.code);
                } else if let Err(e) = std::fs::write(&code_path, &j.code) {
                    pre_fail.insert(
                        k.to_string(),
                        (
                            "translation failed".into(),
                            format!("{}: {e}", code_path.display()),
                        ),
                    );
                    continue;
                }
                jobs.insert(k.to_string(), (j.job, j.c1));
                order.push(k);
            }
            Err(JobError::Red(m)) => {
                sh.log(&m);
                pre_fail.insert(
                    k.to_string(),
                    ("translation failed".into(), head_chars(&m, 160)),
                );
            }
            Err(JobError::Unported(m)) => {
                pre_fail.insert(k.to_string(), (format!("unported: {m}"), String::new()));
            }
        }
    }
    if !order.is_empty() && !sh.stopping() {
        if in_mem {
            let mut dedup_hashes: HashMap<&str, [u8; 32]> = HashMap::with_capacity(order.len());
            let mut uncached: Vec<&str> = Vec::with_capacity(order.len());
            {
                let cache = sh.xlate_dedup.lock().unwrap();
                for &k in &order {
                    if let Some(code) = codes.get(k) {
                        let h = xlate_dedup_hash(&jobs[k].0, code);
                        if let Some(item) = cache.get(&h, k) {
                            mem_items.insert(k.to_string(), item);
                            sh.xlate_dedup_hits.fetch_add(1, Ordering::Relaxed);
                            continue;
                        }
                        dedup_hashes.insert(k, h);
                    }
                    uncached.push(k);
                }
            }
            if !uncached.is_empty() {
                let text = format!(
                    "[{}]",
                    uncached
                        .iter()
                        .map(|k| dumps(&Value::Object(jobs[*k].0.clone()), &Opts::DEFAULT))
                        .collect::<Vec<_>>()
                        .join(", ")
                );
                let code_refs: Vec<(&str, &[u8])> = uncached
                    .iter()
                    .filter_map(|k| codes.get(*k).map(|c| (*k, c.as_slice())))
                    .collect();
                if let Some(mx) = sh.tools.xlate_mem(&text, &code_refs) {
                    parse_xlate_errors(&mx.stderr, &mut xerr);
                    for &k in &uncached {
                        if !mx.items.contains_key(k) && !xerr.contains_key(k) {
                            xerr.insert(k.to_string(), no_output(mx.rc, &mx.stderr));
                        }
                    }
                    {
                        let mut cache = sh.xlate_dedup.lock().unwrap();
                        for (k, item) in &mx.items {
                            if let Some(&h) = dedup_hashes.get(k.as_str()) {
                                cache.insert(h, k.clone(), item.clone());
                            }
                        }
                    }
                    mem_items.extend(mx.items);
                } else {
                    let _ = std::fs::create_dir_all(&dir);
                    for &k in &uncached {
                        if let Some(c) = codes.get(k) {
                            let _ = std::fs::write(dir.join(format!("{k}.bin")), c);
                        }
                    }
                    let jp = dir.join("job.json");
                    if std::fs::write(&jp, &text).is_ok() {
                        let r = sh.tools.xlate(&[
                            jp.to_string_lossy().into_owned(),
                            dir.to_string_lossy().into_owned(),
                        ]);
                        parse_xlate_errors(&r.stderr, &mut xerr);
                        note_silent(&uncached, &dir, &r, &mut xerr);
                    }
                }
            }
        } else {
            let text = format!(
                "[{}]",
                order
                    .iter()
                    .map(|k| dumps(&Value::Object(jobs[*k].0.clone()), &Opts::DEFAULT))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            let jp = dir.join("job.json");
            match std::fs::write(&jp, text) {
                Err(e) => {
                    for k in &order {
                        xerr.insert(k.to_string(), format!("{}: {e}", jp.display()));
                    }
                }
                Ok(()) => {
                    let r = sh.tools.xlate(&[
                        jp.to_string_lossy().into_owned(),
                        dir.to_string_lossy().into_owned(),
                    ]);
                    parse_xlate_errors(&r.stderr, &mut xerr);
                    note_silent(&order, &dir, &r, &mut xerr);
                }
            }
        }
    }
    Group {
        dir,
        jobs,
        codes,
        mem_items,
        pre_fail,
        xerr,
        firsts,
        parked,
        copies,
    }
}

/// The identity of what this build makes of a shader (`share::share_id`), `None` for one that is made for itself: the finisher does not say what it reads, a stage whose files name more than the
/// shader (geometry, task, mesh), or a paired shader whose own locations are not settled yet
fn identity(sh: &Shared, key: &str, job: &Map<String, Value>, code: &[u8]) -> Option<ShareId> {
    let stage = job.get("stage")?.as_str()?;
    if !matches!(stage, "vs" | "ps" | "cs" | "hs" | "ds") || job.contains_key("mesh_stage") {
        return None;
    }
    if sh.o.air_emit && !wants_air(sh.o, key) {
        return None; // its files are not those of the same program under another key
    }
    let own = sh.env.finisher.own_facts(key)?;
    let pairs = sh.pairs.get(key);
    let settled = |ps: &BTreeSet<String>| ps.iter().all(|p| !sh.pairs.contains_key(p));
    if !pairs.is_none_or(settled) || own.pairs.is_some_and(|p| Some(p) != pairs) {
        return None;
    }
    let locs = pairs.map(|_| partner_locs(sh, key));
    Some(share_id(
        &xlate_dedup_hash(job, code),
        locs.as_ref(),
        own.pairs.and(locs.as_ref()),
        own.bf_want,
        sh.mesh_vs_keys.contains(key),
    ))
}

/// The shaders the cache holds are the first of their groups (`share.rs`): what is left of a paused or partial build is made from them where it can be
fn known_firsts(sh: &Shared, hits: &[String]) {
    let tables = sh.o.tables && sh.o.keys.is_none(); // what `fin` puts in an entry
    hits.par_iter().for_each(|k| {
        if sh.stopping() {
            return;
        }
        let Some(st) = sh.stored.lock().unwrap().get(k).cloned() else {
            return;
        };
        // a paired shader this build has yet to make: the locations the entry was made with are not all known
        let settled = sh.pairs.get(k).is_none_or(|ps| {
            let locs = sh.locs.lock().unwrap();
            ps.iter()
                .all(|p| locs.contains_key(p) || !sh.map.loc.contains_key(p))
        });
        if !settled || st.meta.tables != tables {
            return;
        }
        let name = &sh.map.loc[k].0;
        let Ok(rec) = sh.packs.record(name, k) else {
            return;
        };
        let Ok(j) = job_for(k, name, &rec, "", sh.facts.get(k), &sh.o.xlate) else {
            return;
        };
        let compute = j.job.get("stage").and_then(Value::as_str) == Some("cs");
        if let Some(id) = identity(sh, k, &j.job, &j.code)
            && let Some(first) = First::of_entry(k, &st, sh.o.air_emit, compute)
        {
            sh.groups.known(id, first);
        }
    });
}

/// The locations the pixel shaders paired with `key` read, of those that are finished
fn partner_locs(sh: &Shared, key: &str) -> BTreeSet<u32> {
    let locs = sh.locs.lock().unwrap();
    sh.pairs
        .get(key)
        .into_iter()
        .flatten()
        .filter_map(|p| locs.get(p))
        .flatten()
        .copied()
        .collect()
}

fn copy_of(sh: &Shared, first: Arc<First>, key: &str) -> Option<SharedFiles> {
    let stored = sh.stored.lock().unwrap().get(&first.key).cloned()?;
    let (meta, files) = files_of(sh.env.finisher, &first, &stored, key)?;
    Some(SharedFiles { first, meta, files })
}

/// the working files of a finished shader (`<key>.bin` / `.spv` / `.res.json` / `.metal`, the geometry variants' `<key>_g<n>.*`, `job1_<key>.json`)
fn remove_work_files(dir: &Path, key: &str) {
    let job1 = format!("job1_{key}");
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if n.starts_with(key) || n.starts_with(&job1) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}

/// The shader's entry goes to the store: (status, detail, entry)
fn commit(
    sh: &Shared,
    key: &str,
    meta: &Meta,
    files: &[(String, Vec<u8>)],
    ps_locs: BTreeSet<u32>,
) -> (String, String, Option<Arc<Stored>>) {
    // a vertex shader built without a paired pixel shader's MSL (that shader failed, or was not built) is not cached: its padding is incomplete
    // (`publish_cache`'s rule); pairs naming a shader the map does not hold have no MSL in the Python either, and do not stop the cache
    let cacheable = sh
        .pairs
        .get(key)
        .map(|ps| {
            ps.iter()
                .filter(|p| sh.map.loc.contains_key(*p))
                .all(|p| sh.locs.lock().unwrap().contains_key(p))
        })
        .unwrap_or(true);
    match sh.store.commit(&sh.digests[key], meta, files, cacheable) {
        Ok(st) => {
            sh.locs.lock().unwrap().insert(key.to_string(), ps_locs);
            ("ok".into(), String::new(), Some(Arc::new(st)))
        }
        Err(e) => (
            "library write failed".into(),
            head_chars(&e.to_string(), 160),
            None,
        ),
    }
}

/// `shader_pipelined_prep`: the app prepares the source of a compute or priority shader while the build runs
fn notify_prep(sh: &Shared, key: &str, compute: bool, files: &[(String, Vec<u8>)]) {
    if !ibuilder_pipeline::shaderpack::pipelined_prep()
        || !(compute || sh.marks.is_priority(key))
        || sh.live_prep_count.load(Ordering::Relaxed) >= 1500
    {
        return;
    }
    let b_name = format!("{key}_b.metal");
    if let Some((_, data)) = files.iter().find(|(n, _)| *n == b_name)
        && sh.live_prep_count.fetch_add(1, Ordering::Relaxed) < 1500
    {
        ibuilder_pipeline::shaderpack::live_prep_notify(&sh.o.game_id, &format!("{key}_b"), data);
    }
}

/// `fin` of a shader that takes the files of the first of its group: counted and logged as if it had been made
fn fin_copy(sh: &Shared, key: &str, c: SharedFiles) -> (String, String, Option<Arc<Stored>>) {
    let f = &c.first;
    for l in f.log_of(key) {
        sh.log(&l);
    }
    if f.direct_air {
        sh.air_direct_hits.fetch_add(1, Ordering::Relaxed);
    }
    if let Some(r) = &f.air_fallback {
        record_air_fallback(sh, key, r.clone());
    }
    for r in &f.side_fallbacks {
        record_air_side_fallback(sh, key, r.clone());
    }
    sh.fp16_relaxed.fetch_add(f.fp16_relaxed, Ordering::Relaxed);
    sh.shared.fetch_add(1, Ordering::Relaxed);
    notify_prep(sh, key, f.compute, &c.files);
    let locs = c.meta.locs.iter().copied().collect();
    commit(sh, key, &c.meta, &c.files, locs)
}

/// The translator's SPIR-V of a pixel shader (in memory, else its file) without the discard `first_sample` knows; `false`: the shader does not have it, and nothing was written
fn drop_first_sample_kill(mem: Option<&mut Vec<u8>>, file: &Path) -> bool {
    match mem {
        Some(spv) => crate::first_sample::without_first_sample_kill(spv)
            .map(|n| *spv = n)
            .is_some(),
        None => std::fs::read(file)
            .ok()
            .and_then(|b| crate::first_sample::without_first_sample_kill(&b))
            .is_some_and(|n| std::fs::write(file, n).is_ok()),
    }
}

/// `fin(key, wb)` for a miss. Returns what the others of its group need to take its files (`None`: it failed)
fn fin(sh: &Shared, b: &mut Group, key: &str) -> Option<First> {
    let mut said = First {
        key: key.to_string(),
        ..First::default()
    };
    let outcome = (|| -> (String, String, Option<Arc<Stored>>) {
        if let Some(c) = b.copies.remove(key) {
            return fin_copy(sh, key, c);
        }
        if let Some((st, d)) = b.pre_fail.get(key) {
            return (st.clone(), d.clone(), None);
        }
        if let Some(e) = b.xerr.get(key) {
            return ("translation failed".into(), e.clone(), None);
        }
        let mut mem_item = b.mem_items.remove(key);
        let mem_code = b.codes.remove(key);
        let spv = b.dir.join(format!("{key}.spv"));
        if mem_item.is_none() && !spv.exists() {
            return ("translation failed".into(), "no spv".into(), None);
        }
        let Some((job, c1)) = b.jobs.remove(key) else {
            return ("translation failed".into(), "no job".into(), None);
        };
        if sh.first_sample_drop
            && job.get("stage").and_then(|v| v.as_str()) == Some("ps")
            && drop_first_sample_kill(mem_item.as_mut().map(|m| &mut m.spv), &spv)
        {
            sh.first_sample_dropped.fetch_add(1, Ordering::Relaxed);
        }
        let mut job = Value::Object(job);
        if sh.mesh_vs_keys.contains(key) {
            job[ibuilder_shader::finish::KEEP_PLAIN_VS] = Value::Bool(true);
        }
        if !sh.o.pv_fallback && job.get("stage").and_then(|v| v.as_str()) == Some("ps") {
            job[ibuilder_shader::finish::NO_PV_PRIM] = Value::Bool(true);
        }
        let package_of = |ps: &str| sh.map.loc.get(ps).map(|l| l.0.clone());
        let partners = RecordPartners {
            packs: sh.packs,
            package_of: &package_of,
            locs: &sh.locs,
        };
        let need_tables = sh.o.tables && sh.o.keys.is_none();
        let direct_inputs: Option<DirectInputs<'_>> =
            if wants_air(sh.o, key) && !sh.mesh_vs_keys.contains(key) {
                if let (Some(item), Some(code)) = (&mem_item, &mem_code) {
                    Some((
                        std::borrow::Cow::Borrowed(item.spv.as_slice()),
                        std::borrow::Cow::Borrowed(item.res_json.as_slice()),
                        std::borrow::Cow::Borrowed(code.as_slice()),
                    ))
                } else if let (Ok(spv_b), Ok(res_b)) = (
                    std::fs::read(&spv),
                    std::fs::read(b.dir.join(format!("{key}.res.json"))),
                ) {
                    let code_b = std::fs::read(b.dir.join(format!("{key}.bin")))
                        .or_else(|_| {
                            job.get("code")
                                .and_then(|v| v.as_str())
                                .map(std::fs::read)
                                .unwrap_or_else(|| Err(std::io::ErrorKind::NotFound.into()))
                        })
                        .unwrap_or_default();
                    Some((
                        std::borrow::Cow::Owned(spv_b),
                        std::borrow::Cow::Owned(res_b),
                        std::borrow::Cow::Owned(code_b),
                    ))
                } else {
                    None
                }
            } else {
                None
            };
        let direct_partner_locs: Option<BTreeSet<u32>> =
            if direct_inputs.is_some() && job.get("stage").and_then(|v| v.as_str()) == Some("vs") {
                Some(partner_locs(sh, key))
            } else {
                None
            };
        let direct_hit = if let Some((spv_b, res_b, code_b)) = &direct_inputs
            && let Some(plan) = sh.env.finisher.try_direct_air(
                key,
                &job,
                &c1,
                crate::finish::MemShaderInput {
                    spv: spv_b,
                    reader_spv: mem_item.as_ref().and_then(|m| m.reader_spv.as_deref()),
                    res_json: res_b,
                    code: code_b,
                },
                need_tables,
                direct_partner_locs.as_ref(),
            )
            && let Ok(outputs) = try_emit_air_direct(key, &plan)
        {
            let mut meta = if need_tables {
                Meta {
                    c1: if plan.c1_unproven {
                        vec![format!("{key}_b.metal")]
                    } else {
                        Vec::new()
                    },
                    cb: plan.cb_tokens.map(|t| (key.to_string(), t)),
                    tables: true,
                    locs: Vec::new(),
                }
            } else {
                Meta::default()
            };
            meta.locs = plan.ps_locs.iter().copied().collect();
            sh.air_direct_hits.fetch_add(1, Ordering::Relaxed);
            said.direct_air = true;
            let f = Finished {
                status: "ok".into(),
                detail: String::new(),
                refl: Some(plan.refl),
                outputs,
                ps_locs: plan.ps_locs,
                log: Vec::new(),
                final_spv: None,
            };
            Some((f, meta))
        } else {
            None
        };
        let (f, meta) = if let Some((f, meta)) = direct_hit {
            (f, meta)
        } else {
            let fnr = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if let (Some(item), Some(code)) = (&mem_item, &mem_code) {
                    sh.env.finisher.finish_with_mem(
                        key,
                        &b.dir,
                        &mut job,
                        &c1,
                        sh.tools,
                        &partners,
                        crate::finish::MemShaderInput {
                            spv: &item.spv,
                            reader_spv: item.reader_spv.as_deref(),
                            res_json: &item.res_json,
                            code,
                        },
                    )
                } else {
                    sh.env
                        .finisher
                        .finish_with(key, &b.dir, &mut job, &c1, sh.tools, &partners)
                }
            }));
            let mut f: Finished = match fnr {
                Ok(f) => f,
                Err(p) => {
                    let msg = p
                        .downcast_ref::<String>()
                        .cloned()
                        .or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string()))
                        .unwrap_or_default();
                    Finished::failed("finish panicked", head_chars(&msg, 160))
                }
            };
            for l in &f.log {
                sh.log(l);
            }
            if !f.is_ok() {
                return (f.status, f.detail, None);
            }
            let mut meta = if need_tables {
                rows_of(&f.outputs)
            } else {
                Meta::default()
            };
            meta.locs = f.ps_locs.iter().copied().collect();
            said.log = std::mem::take(&mut f.log);
            let mut fell_back = |reason: String| {
                record_air_fallback(sh, key, reason.clone());
                said.air_fallback = Some(reason);
            };
            if sh.o.air_emit {
                let stage = job.get("stage").and_then(|v| v.as_str()).unwrap_or("");
                if !wants_air(sh.o, key) {
                    fell_back(AIR_REFUSED.into());
                } else if !matches!(stage, "vs" | "ps" | "cs" | "hs" | "ds") {
                    fell_back(format!("stage:{stage}"));
                } else {
                    let spv_cow: Option<std::borrow::Cow<'_, [u8]>> = f
                        .final_spv
                        .as_deref()
                        .map(std::borrow::Cow::Borrowed)
                        .or_else(|| {
                            mem_item
                                .as_ref()
                                .map(|m| std::borrow::Cow::Borrowed(m.spv.as_slice()))
                        })
                        .or_else(|| std::fs::read(&spv).ok().map(std::borrow::Cow::Owned));
                    let metal_name = format!("{key}_b.metal");
                    let metal_src = f
                        .outputs
                        .iter()
                        .find(|(n, _)| *n == metal_name)
                        .map(|(_, d)| d.as_slice());
                    // the source the mesh library is composed from, kept beside the `.metallib`: `finish` already gave it when `_b.metal` is a unit
                    let meshsrc_name = format!("{key}_b.meshsrc");
                    let mesh_msl: Option<Vec<u8>> = if sh.mesh_vs_keys.contains(key)
                        && !f.outputs.iter().any(|(n, _)| *n == meshsrc_name)
                    {
                        metal_src.map(|d| d.to_vec())
                    } else {
                        None
                    };
                    if let Err(reason) =
                        air_ineligible_reason(key, &job, f.refl.as_ref(), metal_src)
                            .map_or(Ok(()), Err)
                    {
                        fell_back(reason);
                    } else if let Some(spv_bytes) = spv_cow.as_deref() {
                        let vs_pad_locs: Vec<u32> = if stage == "vs" {
                            partner_locs(sh, key).into_iter().collect()
                        } else {
                            Vec::new()
                        };
                        let mut side_fallbacks = Vec::new();
                        match try_emit_air_for_shader(
                            key,
                            stage,
                            spv_bytes,
                            &vs_pad_locs,
                            f.refl.as_ref(),
                            &mut f.outputs,
                            Some(&mut side_fallbacks),
                        ) {
                            Ok(()) => {
                                if let Some(msl_bytes) = mesh_msl {
                                    f.outputs.push((format!("{key}_b.meshsrc"), msl_bytes));
                                }
                                for r in &side_fallbacks {
                                    record_air_side_fallback(sh, key, r.clone());
                                }
                                said.side_fallbacks = side_fallbacks;
                            }
                            Err(reason) => {
                                for r in &side_fallbacks {
                                    record_air_side_fallback(sh, key, r.clone());
                                }
                                said.side_fallbacks = side_fallbacks;
                                fell_back(reason);
                            }
                        }
                    } else {
                        fell_back("no_spv".into());
                    }
                }
            }
            let is_ps = job.get("stage").and_then(|v| v.as_str()) == Some("ps");
            let need_fp16 = sh.o.fp16_fast && is_ps;
            let need_relax = sh.o.fp16_relax && is_ps;
            if need_fp16 || need_relax || sh.o.minify_msl {
                let mut processed: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
                for (name, data) in &mut f.outputs {
                    if !name.ends_with(".metal") {
                        continue;
                    }
                    if let Some((_, cached)) = processed.iter().find(|(orig, _)| orig == data) {
                        *data = cached.clone();
                        continue;
                    }
                    let Ok(text) = std::str::from_utf8(data) else {
                        continue;
                    };
                    let orig = data.clone();
                    let mut cur = text.to_string();
                    if need_relax {
                        // before the minifier: the relaxation reads the translator's one-statement-per-line layout
                        let r = ibuilder_shader::fp16_relax::relax_fragment_msl(
                            &cur,
                            ibuilder_shader::fp16_relax::Fp16Options {
                                enabled: true,
                                skip_derivatives: true,
                            },
                        );
                        if r.applied && r.relaxed_lines > 0 {
                            sh.fp16_relaxed.fetch_add(1, Ordering::Relaxed);
                            said.fp16_relaxed += 1;
                        }
                        cur = r.msl;
                    }
                    if need_fp16 {
                        cur = ibuilder_shader::minify::promote_ps_fast_math(&cur);
                    }
                    if sh.o.minify_msl {
                        cur = ibuilder_shader::minify::minify_msl(&cur);
                    }
                    let out_bytes = cur.into_bytes();
                    *data = out_bytes.clone();
                    processed.push((orig, out_bytes));
                }
            }
            if sh.o.struct_dedup {
                struct_dedup_outputs(sh, key, &mut f.outputs);
            }
            (f, meta)
        };
        said.compute = job.get("stage").and_then(|v| v.as_str()) == Some("cs");
        notify_prep(sh, key, said.compute, &f.outputs);
        // `meta` was already computed from the pre-AIR `.metal` outputs above.
        commit(sh, key, &meta, &f.outputs, f.ps_locs)
    })();
    if b.dir.exists() {
        remove_work_files(&b.dir, key);
    }
    let made = outcome.2.is_some();
    if let Some(st) = outcome.2 {
        sh.stored.lock().unwrap().insert(key.to_string(), st);
    }
    sh.record_result(key, &outcome.0, &outcome.1);
    sh.marks.finished(key, sh.env.log);
    sh.finished_one();
    made.then_some(said)
}

/// The build ends because of a stop. What it made for this run only (the stage folder of hard links, the batches' folders) goes; every shader that finished is in the translation cache, whole.
/// The error text is the one `BuildEnv::cancel` has always given.
/// What a build that could not write its outputs leaves: nothing of its own but the cache entries (the stage, the work files, the mesh outputs and the tables it wrote go;
/// `keep_work` keeps the work folders for a look)
fn clean_failed_build(
    o: &BuildOptions,
    store: &Store,
    tmp: &Path,
    mesh_dir: Option<&Path>,
    tables: &[PathBuf],
) {
    if !o.keep_work {
        store.remove_stage();
        rmtree(tmp);
        if let Some(m) = mesh_dir {
            rmtree(m);
        }
    }
    for t in tables {
        let _ = std::fs::remove_file(t);
    }
}

/// Library bytes per byte of split record when the build has nothing to measure it on (`space_need`): the least, and a usual value. Measured on whole libraries (2026-12-21): 12.1, 17.4 and
/// 17.9 for three games of 544 to 20,956 shaders (10.4, 14.2 and 12.9 without their pulling libraries), about 10.4 for Pokopia's partial one (7.5 without), about 21 for Ocarina of Time.
/// 2026-12-29: 15.6 for HOGWARTS LEGACY and 16.0 for RESIDENT EVIL 4 GOLD, the usual value.
const LIBRARY_PER_CODE: (f64, f64) = (7.0, 16.0);
/// Bytes of files per byte of split record, what a cache that takes them as they are writes when the build has nothing to measure it on. Before the library shares identical files:
/// 21.8 for HOGWARTS LEGACY (12.05 GB of 65,047 shaders, 2026-12-29; the side libraries that stay Metal source are the heavy ones), 23.6 for RESIDENT EVIL 4 GOLD (17.95 GB of 42,313),
/// about 21 for Ocarina of Time, 15.5 for Super Mario Odyssey, 16 for DARKSIDERS
const FILES_PER_CODE: f64 = 24.0;
/// Below this many finished shaders their sizes say nothing about the rest
const MEASURE_MIN: usize = 256;
/// The least share of the files' bytes a deduplicated library keeps: measured whole, five libraries keep 0.17, 0.60, 0.61, 0.73 and 0.86 of them (`unique_share`, which sees each shader
/// alone, says 0.72, 0.78, 0.81, 0.75 and 0.86 for the same). A build is refused only when even this does not fit
const LEAST_UNIQUE: f64 = 0.17;
/// What a kept single-file cache takes for the files it packs (Pokopia: 2.11 GiB for 9.24)
const CACHE_PACKED: f64 = 0.2;
/// What the records take when a build that keeps nothing compresses them to fit and its libraries are AIR, which packs worse than Metal source: zstd-1 keeps 0.30 of the 2,038 shaders'
/// `.metallib` and `.json` measured (Plants vs. Zombies, compiled by Apple's compiler), taken with a margin. Too low a share would start a build that fills the drive
const RECORDS_PACKED_AIR: f64 = 0.4;

/// The shaders this build already has (the cache's, the previous library's): how many, their split records' bytes, their library files' bytes
#[derive(Default)]
struct Made {
    n: usize,
    code: u64,
    files: u64,
}

impl Made {
    fn add(&mut self, code: u64, files: u64) {
        self.n += 1;
        self.code += code;
        self.files += files;
    }
    fn measured(&self) -> bool {
        self.n >= MEASURE_MIN && self.code > 0
    }
}

/// What this build still writes, `(at least, likely)` bytes: the whole library (the one it replaces stays until the new one is in place) and the cache entries of the shaders left, `left` bytes
/// of split records. A shader's files follow the size of its record, so the rest of a game is told by the shaders it has (a partial library, a paused build), `at least` being 10 % under
/// that; with none, by the range other games gave. `unique`: the share of the files' bytes the library keeps, `(at least, likely)`. `cache`: what the cache takes per byte of files.
fn space_need(made: &Made, left: u64, unique: (f64, f64), cache: f64) -> (u64, u64) {
    let need = |per_code: f64, unique: f64, cached_per_code: f64| {
        (made.files as f64 + left as f64 * per_code) * unique
            + left as f64 * cached_per_code * cache
    };
    let (least, likely) = if made.measured() {
        let per_code = made.files as f64 / made.code as f64;
        (
            0.9 * need(per_code, unique.0, per_code),
            need(per_code, unique.1, per_code),
        )
    } else {
        // a raw cache takes every file, the ones the library will share included
        let cached = if cache == 1.0 {
            FILES_PER_CODE
        } else {
            LIBRARY_PER_CODE.1
        };
        (
            need(LIBRARY_PER_CODE.0, unique.0, LIBRARY_PER_CODE.0),
            need(LIBRARY_PER_CODE.1, unique.1, cached),
        )
    };
    (least as u64, likely as u64)
}

/// `space_need` for a build whose cache takes `cache` per byte of files, unless its records can be compressed (`packed`: what they would then take) and it does not fit as it is: raw
/// records cost less time, so they stay while there is room, purgeable space not counted (`have`: `unpurged`). `(at least, likely, compress)`
fn space_plan(
    made: &Made,
    left: u64,
    unique: (f64, f64),
    cache: f64,
    packed: Option<f64>,
    have: u64,
) -> (u64, u64, bool) {
    let (least, likely) = space_need(made, left, unique, cache);
    match packed {
        Some(packed) if have < likely => {
            let (least, likely) = space_need(made, left, unique, packed);
            (least, likely, true)
        }
        _ => (least, likely, false),
    }
}

/// `have` without the purgeable space in it (`free_space_strict`; `have` when that cannot be read)
fn unpurged(o: &BuildOptions, dir: &Path, have: u64) -> u64 {
    o.free_space_strict
        .and_then(|free| u64::try_from(free(dir)).ok())
        .map_or(have, |strict| strict.min(have))
}

/// Whether what is left of the build no longer fits with raw records: its library (every file, the finished shaders' too) and the records still to append, both told by the sizes of
/// the finished shaders. `false` while too few are finished to say
fn raw_records_outgrow(made: &Made, left: u64, have: u64) -> bool {
    made.measured() && have < space_need(made, left, (1.0, 1.0), 1.0).1
}

/// The share of the files' bytes left when each shader's identical files are stored once, over a few hundred shaders spread over `made`. Files shared between shaders are not counted (they save
/// more on top: 14 to 83 % in all on five libraries, against 14 to 28 % inside the shaders, `LEAST_UNIQUE`).
fn unique_share(made: &[&Arc<Stored>]) -> f64 {
    let step = made.len().div_ceil(MEASURE_MIN).max(1);
    let (all, unique) = made
        .par_iter()
        .step_by(step)
        .filter_map(|st| st.read_all().ok())
        .map(|files| {
            let mut seen: HashSet<&[u8]> = HashSet::new();
            let all: u64 = files.iter().map(|f| f.1.len() as u64).sum();
            let unique: u64 = files
                .iter()
                .filter(|f| seen.insert(&f.1))
                .map(|f| f.1.len() as u64)
                .sum();
            (all, unique)
        })
        .reduce(|| (0, 0), |a, b| (a.0 + b.0, a.1 + b.1));
    if all == 0 {
        1.0
    } else {
        unique as f64 / all as f64
    }
}

/// The second half of a failed build's red line: what the next build reuses, and what to do (upstream's wording)
fn failed_build_hint(store: &Store, disk_full: bool) -> String {
    let reuse = if store.cache_full.load(Ordering::Relaxed) {
        "The shader cache filled up earlier in this build, so only the shaders cached before that will be reused"
    } else if disk_full {
        "The shaders compiled so far are in the shader cache, and a build again takes them from there"
    } else {
        "The shaders compiled so far are in the shader cache (kept while it stays within its size limit)"
    };
    let action = if disk_full {
        "free space on the drive and build again"
    } else {
        "fix the error and build again"
    };
    format!("{reuse}: {action}")
}

fn stopped_build(o: &BuildOptions, store: &Store, tmp: &Path) -> String {
    if !o.keep_work {
        store.remove_stage();
        rmtree(tmp);
    }
    "cancelled".to_string()
}

/// `dmsh_build.build_keys`: a partial build takes its paired pixel shaders along (vs_pad reads their MSL); a full build every shader of the map
fn build_keys(
    want: Option<&Vec<String>>,
    map: &ShaderMap,
    pairs: &HashMap<String, BTreeSet<String>>,
) -> Result<Vec<String>, String> {
    match want {
        None => {
            let mut k: Vec<String> = map.loc.keys().cloned().collect();
            k.sort();
            Ok(k)
        }
        Some(w) => {
            let mut set: BTreeSet<String> = w.iter().cloned().collect();
            for k in w {
                if !map.loc.contains_key(k) {
                    return Err(format!("[RED] {k} is not in the shader map"));
                }
                for ps in pairs.get(k).into_iter().flatten() {
                    if map.loc.contains_key(ps) {
                        set.insert(ps.clone());
                    }
                }
            }
            Ok(set.into_iter().collect())
        }
    }
}

/// The identity of the tools for the digest: what `spirv-cross --version` says (the Python's `tool_fingerprint`); the chain id covers the translator's sources. Also the answer itself
/// (the tool memo takes SPIRV-Cross's identity from it)
fn tools_fingerprint(t: &dyn ShaderTools) -> (String, ToolRun) {
    let r = t.spirv_cross(&["--version".to_string()]);
    (
        format!("spirv-cross {}\0{}", r.stdout.trim(), r.stderr.trim()),
        r,
    )
}

/// Plan the complete current RT catalog (one library per RTCore fingerprint); fail hard only on requested groups (`dmsh_build.py plan_rt`).
#[allow(clippy::type_complexity)]
fn plan_rt(
    map: &ShaderMap,
    packs: &Packages,
    want_rt: &HashSet<String>,
    log: &dyn Fn(&str),
) -> Result<(Vec<(String, rt_build::BuiltJob)>, Vec<(String, String)>), String> {
    let mut rt_keys: Vec<&String> = map.rt_keys.iter().collect();
    rt_keys.sort();
    let mut records = Vec::with_capacity(rt_keys.len());
    for key in rt_keys {
        let Some((pkg_name, _)) = map.loc.get(key) else {
            return Err(format!(
                "[RED] RT library inputs: {key} is not in the shader map"
            ));
        };
        let raw = packs
            .record(pkg_name, key)
            .map_err(|e| format!("[RED] RT library inputs: {e}"))?;
        let rec = rt_compile::package_record(key, &raw)
            .map_err(|e| format!("[RED] RT library inputs: {e}"))?;
        records.push(rec);
    }
    let (groups, unparsed) = match rt_build::group_records(records) {
        Ok(g) => g,
        Err(e) => {
            if !want_rt.is_empty() {
                return Err(format!("[RED] RT library inputs: {e}"));
            }
            log(&format!("[RED] RT library skipped: {e}"));
            return Ok((Vec::new(), vec![(rt_compile::KEY.to_string(), e)]));
        }
    };
    let want_int: HashSet<u64> = want_rt
        .iter()
        .filter_map(|k| u64::from_str_radix(k, 16).ok())
        .collect();
    let mut plans = Vec::new();
    let mut skips = Vec::new();
    if !unparsed.is_empty() {
        for (mod_key, err) in &unparsed {
            if want_int.contains(mod_key) {
                return Err(format!("[RED] RT library inputs: {err}"));
            }
        }
        if groups.is_empty() {
            let err = unparsed[0].1.clone();
            log(&format!("[RED] RT library skipped: {err}"));
            return Ok((Vec::new(), vec![(rt_compile::KEY.to_string(), err)]));
        }
        for (mod_key, err) in &unparsed {
            log(&format!("[RED] RT module {mod_key:016x} skipped: {err}"));
            skips.push((format!("{}:{mod_key:016x}", rt_compile::KEY), err.clone()));
        }
    }
    let multi = groups.len() > 1 || !unparsed.is_empty();
    let mut seen_keys = HashSet::new();
    for (fp, group) in groups {
        let requested = !want_int.is_empty() && group.iter().any(|r| want_int.contains(&r.key));
        let key = if multi {
            rt_compile::library_key(&fp)
        } else {
            rt_compile::KEY.to_string()
        };
        if !seen_keys.insert(key.clone()) {
            return Err(format!(
                "[RED] RT library inputs: duplicate library key {key}"
            ));
        }
        match rt_build::make_job(group) {
            Ok(job) => plans.push((key, job)),
            Err(e) => {
                if requested {
                    return Err(format!("[RED] RT library inputs: {e}"));
                }
                let label = if multi {
                    format!(" {key}")
                } else {
                    String::new()
                };
                log(&format!("[RED] RT library{label} skipped: {e}"));
                skips.push((key, e));
            }
        }
    }
    Ok((plans, skips))
}

pub fn build(o: &BuildOptions, env: &BuildEnv) -> Result<BuildReport, String> {
    // the chain this stage implements is the one it stamps: a build for another (the host's) is refused by name, before anything is read or written
    if let Some(why) = ibuilder_shader::chain_mismatch(&o.chain) {
        (env.log)(&why);
        return Err(why);
    }
    let t_start = Instant::now();
    let log = env.log;
    let nj = o.jobs.max(1);
    let out_dir = if o.out_dir.is_absolute() {
        o.out_dir.clone()
    } else {
        std::env::current_dir()
            .map_err(|e| e.to_string())?
            .join(&o.out_dir)
    };
    let work = out_dir.join("_work");
    rmtree(&work);
    let tmp = work.join("tmp");
    let prof = work.join("profile");
    for d in [&tmp, &prof] {
        std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
    }
    // the profile folder is copied first, nothing in it is changed (the tables go into the copy)
    let src = game_dir(&o.profile_dir, &o.game_id);
    if !src.join("game.tsv").is_file() {
        return Err(format!(
            "{} holds no profile of game {} (<dir>/{}/game.tsv)",
            o.profile_dir.display(),
            o.game_id,
            o.game_id
        ));
    }
    let gdir = prof.join(&o.game_id);
    copy_tree(&src, &gdir).map_err(|e| format!("copy of the profile {}: {e}", src.display()))?;
    let game = Game::load(&gdir)?;
    let inputs = game.inputs_digest();
    let first_sample_drop = crate::first_sample::wanted(&game).unwrap_or_else(|| {
        log(&format!(
            "{}/game.tsv: {} takes keep or drop; keep",
            o.game_id,
            crate::first_sample::KEY
        ));
        false
    });
    let map = ShaderMap::load(&game.table("shader_map.tsv"))?;
    let facts_path = game.table("shader_facts.tsv");
    if !facts_path.exists() {
        return Err(format!(
            "[RED] no answer table {} (it comes with the game profile; an empty table = every query answered with defaults)",
            facts_path.display()
        ));
    }
    let facts = load_facts(&facts_path)?;
    let pairs = load_pairs(&game, &o.pkg_dir)?;
    let bf_want = load_key_set(&game.table("bf_want.tsv"), false);
    let total_map_shaders = map.loc.len();
    let fast_prio = if o.keys.is_none() && o.fast_boot != order::FastBootMode::Off {
        Priority::load(&game)
    } else {
        None
    };
    let fast_subset = if o.keys.is_none() {
        order::select_fast_boot_keys(&map, fast_prio.as_ref(), &pairs, o.fast_boot)
    } else {
        None
    };
    let is_partial = fast_subset.is_some();
    if let Some(sub) = &fast_subset {
        let keep_set: std::collections::HashSet<&str> = sub.iter().map(String::as_str).collect();
        let map_path = game.table("shader_map.tsv");
        if let Ok(raw) = std::fs::read_to_string(&map_path) {
            let mut filtered = String::with_capacity(raw.len() / 2);
            for ln in raw.lines() {
                if ln.starts_with('#') || ln.starts_with("package\t") {
                    filtered.push_str(ln);
                    filtered.push('\n');
                    continue;
                }
                let k = ln.split('\t').nth(3).unwrap_or("");
                if keep_set.contains(k) {
                    filtered.push_str(ln);
                    filtered.push('\n');
                }
            }
            let _ = write_atomic(&map_path, filtered.as_bytes());
        }
        // what the pipeline reads as "this library is partial" (`pack.txt` `partial 1`); the next build of the game completes it
        let marker = format!(
            "mode\t{:?}\nbuilt\t{}\ntotal\t{}\n",
            o.fast_boot,
            sub.len(),
            total_map_shaders
        );
        let _ = write_atomic(&game.table("fast_boot.tsv"), marker.as_bytes());
        log(&format!(
            "fast-boot shaders: building {}/{} shaders ({:?}); the rest translate on demand until the next build completes the pack",
            sub.len(),
            total_map_shaders,
            o.fast_boot
        ));
    }
    let keys_input = fast_subset.as_ref().or(o.keys.as_ref());
    let keys = build_keys(keys_input, &map, &pairs)?;
    // `keys = [key for key in keys if key not in RT_KEYS]`: the ray-tracing modules are not shaders of the per-shader path (the Python gives them one universal library per RTCore fingerprint)
    let rt_modules = map.rt_keys.len();
    let want_rt: HashSet<String> = keys_input
        .map(|ks| {
            ks.iter()
                .filter(|k| map.rt_keys.contains(k.as_str()))
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    let build_rt = !map.rt_keys.is_empty() && (keys_input.is_none() || !want_rt.is_empty());
    let keys: Vec<String> = keys
        .into_iter()
        .filter(|k| !map.rt_keys.contains(k))
        .collect();
    let counting = CountingTools::new(env.tools);
    let (mut tools_fp, cross_version) = tools_fingerprint(&counting);
    let mut rt_tools_fp = tools_fp.clone();
    if o.minify_msl {
        // 2: 1 left the `template<...>` clause of a removed helper behind, and what it wrote does not compile
        tools_fp.push_str("\0minify=2");
    }
    if o.lazy_variants {
        tools_fp.push_str("\0lazy_var=1");
    }
    if o.fp16_fast {
        tools_fp.push_str("\0fp16_fast=1");
    }
    if o.fp16_relax {
        tools_fp.push_str("\0fp16_relax=1");
    }
    if o.struct_dedup {
        // 2: 1 compared the names of the shaders too, and merged nothing
        tools_fp.push_str("\0struct_dedup=2");
    }
    if o.air_emit {
        tools_fp.push_str(&format!("\0air_emit={}", ibuilder_air::COMPILER_FP));
    }
    // the direct SPIR-V → AIR path's kill-switch (`IBUILDER_AIR_DIRECT=0`, spv_direct.rs): AIR of the MSL-only path is never served for the direct one, nor the
    // reverse (review C-4). Only the switched-off case adds a word, so the caches already built (direct path on, the default) keep their keys.
    if o.air_emit && std::env::var_os("IBUILDER_AIR_DIRECT").is_some_and(|v| v == "0") {
        tools_fp.push_str("\0air_direct=0");
    }
    // with the tool memo, the translator states its identity (`--source-sha`): the memo keys on it, and so does every shader's digest (the chain id covers the translator's sources too,
    // but a chain given by hand on the Mac may not; without the memo nothing changes, the translator is not asked)
    let xlate_id = o.tool_memo.then(|| {
        let r = env.tools.xlate(&["--source-sha".to_string()]);
        let xlate_part = format!("\0xlate {}\0{}", r.stdout.trim(), r.rc);
        tools_fp.push_str(&xlate_part);
        rt_tools_fp.push_str(&xlate_part);
        toolmemo::xlate_identity(&r)
    });
    let base = DigestBase::new(
        &o.chain,
        &env.finisher.fingerprint(),
        &tools_fp,
        o.pulling,
        &o.xlate,
        &game,
    );
    let packs = Packages::new(&o.pkg_dir);
    let (rt_plans, rt_skips) = if build_rt {
        plan_rt(&map, &packs, &want_rt, &|l| log(l))?
    } else {
        (Vec::new(), Vec::new())
    };

    let swept = Store::sweep_other_chains(&o.cas, &o.chain);
    for n in &swept {
        log(&format!(
            "shader cache: {n} removed (another chain version: none of its entries can match)"
        ));
    }
    let mut store = Store::open(&o.cas, &o.chain, &work.join("stage"))
        .map_err(|e| format!("shader cache {}: {e}", o.cas.display()))?;
    store.keep = o.cache_keep;
    if o.single_file_cas {
        match store.enable_single_file(&o.cas, &o.chain, o.pack_limit_bytes) {
            Ok(()) => log("shader cache: single-file append-only CAS (.pack) enabled"),
            Err(e) => log(&format!(
                "shader cache: single-file CAS cannot be opened ({e}): the folder cache is used"
            )),
        }
    }
    if o.cache_keep {
        log(
            "shader cache: kept after this build (entries packed with zstd, least recently used pruned past the limit)",
        );
    }
    // the second level: the tools' own answers, keyed by the tools' identities and their exact inputs (`toolmemo`); a tool that states no identity is not memoized
    let memo = xlate_id.map(|xid| {
        toolmemo::sweep(&store.cache);
        let cid = toolmemo::cross_identity(&cross_version);
        let mut m = MemoTools::new(&counting, &store.cache, &o.chain, xid, cid);
        m.keep = o.cache_keep;
        log(&format!(
            "tool memo: on (translator {}, SPIRV-Cross {})",
            if m.translator_memoized() {
                "kept"
            } else {
                "not kept: it gave no --source-sha"
            },
            if m.spirv_cross_memoized() {
                "kept"
            } else {
                "not kept: its --version gave no commit line"
            }
        ));
        m
    });
    let tools: &dyn ShaderTools = match &memo {
        Some(m) => m,
        None => &counting,
    };

    // ---- digests ---------------------------------------------------------------------------------------------------------------------
    let mut mesh_vs_keys: HashSet<String> = game
        .mesh_pairs(Some(&o.pkg_dir))
        .into_iter()
        .map(|(vk, _)| vk)
        .collect();
    let t_dig = Instant::now();
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(nj)
        .start_handler(|_| ibuilder_pipeline::sys::qos::lower_worker_qos())
        .build()
        .map_err(|e| e.to_string())?;
    // a shader's digest, and its record's size in the split (what `space_need` estimates from)
    let air_opt = o.air_emit.then(air_opt::wanted);
    let plain = |k: &str, keep_vs: bool| -> Result<(String, u64, pvmesh::Kind), String> {
        if stop_asked(env, o) {
            return Err("cancelled".into()); // one read of the process-wide byte per shader: the 22,000 digests are a long loop too
        }
        let (name, _) = &map.loc[k];
        let rec = packs.record(name, k)?;
        let digest = base.shader_digest(
            name,
            &rec,
            map.rows.get(k).map(|v| v.as_slice()),
            map.conflict_rows.get(k).map(|v| v.as_slice()),
            facts.get(k).map(|v| (k, v)),
            pairs.get(k),
            bf_want.contains(k),
            keep_vs,
        );
        let kind = pvmesh::kind_of(&rec);
        let digest = if kind == pvmesh::Kind::PerVertexPixel && !o.pv_fallback {
            pair_keyed(&digest, &["no_pv_prim".to_string()]) // its entry has no `_bpv`
        } else {
            digest
        };
        let digest = match air_opt {
            Some(opt) => opt.key(digest, kind, &rec),
            None => digest,
        };
        Ok((digest, rec.len() as u64, kind))
    };
    let mut plain_digests: Vec<Result<(String, u64, pvmesh::Kind), String>> = pool.install(|| {
        keys.par_iter()
            .map(|k| plain(k, mesh_vs_keys.contains(k)))
            .collect()
    });
    // A game with an LDTRAM pixel shader, on a GPU before Apple10: a mesh library is composed from every vertex shader's own source too, once the shaders are finished
    let mut pvm_vs: HashSet<String> = HashSet::new();
    let mut pvm_ms: Vec<String> = Vec::new(); // its native mesh shaders: their `_b.metal` is always their own source
    if o.pv_fallback
        && (!o.live_pv_locs.is_empty()
            || plain_digests
                .iter()
                .any(|r| matches!(r, Ok((_, _, pvmesh::Kind::PerVertexPixel)))))
    {
        pool.install(|| {
            keys.par_iter()
                .zip(plain_digests.par_iter_mut())
                .filter(|(k, r)| {
                    matches!(r, Ok((_, _, pvmesh::Kind::Vertex))) && !mesh_vs_keys.contains(*k)
                })
                .for_each(|(k, r)| *r = plain(k, true))
        });
        pvm_vs = keys
            .iter()
            .zip(&plain_digests)
            .filter(|(_, r)| matches!(r, Ok((_, _, pvmesh::Kind::Vertex))))
            .map(|(k, _)| k.clone())
            .collect();
        pvm_ms = keys
            .iter()
            .zip(&plain_digests)
            .filter(|(_, r)| matches!(r, Ok((_, _, pvmesh::Kind::Mesh))))
            .map(|(k, _)| k.clone())
            .collect();
    }
    if stop_asked(env, o) {
        log(
            "[stop] the shader build was asked to stop while the digests were made: nothing was translated yet",
        );
        return Err(stopped_build(o, &store, &tmp));
    }
    let pv_pixel_keys: Vec<String> = keys
        .iter()
        .zip(&plain_digests)
        .filter(|(_, r)| matches!(r, Ok((_, _, pvmesh::Kind::PerVertexPixel))))
        .map(|(k, _)| k.clone())
        .collect();
    let mut digests: HashMap<String, String> = HashMap::with_capacity(keys.len());
    let mut code_sizes: Vec<u64> = Vec::with_capacity(keys.len());
    for (k, d) in keys.iter().zip(plain_digests) {
        let (digest, code, _) = d?;
        digests.insert(k.clone(), digest);
        code_sizes.push(code);
    }
    for k in &keys {
        if let Some(ps) = pairs.get(k) {
            let mut pd = Vec::new();
            for p in ps {
                pd.push(match digests.get(p) {
                    Some(d) => d.clone(),
                    None if map.loc.contains_key(p) => plain(p, mesh_vs_keys.contains(p))?.0, // a paired pixel shader that is not built this time
                    None if p == crate::live::LIVE_COVER_KEY && !o.live_cover_locs.is_empty() => {
                        format!(
                            "cover:{}",
                            o.live_cover_locs
                                .iter()
                                .map(u32::to_string)
                                .collect::<Vec<_>>()
                                .join(",")
                        )
                    }
                    None => "missing".to_string(),
                });
            }
            let d = pair_keyed(&digests[k], &pd);
            digests.insert(k.clone(), d);
        }
    }
    if o.air_emit {
        for k in &o.air_refused {
            if let Some(d) = digests.get_mut(k) {
                *d = pair_keyed(d, &["air_refused".to_string()]); // after the pairs: a paired vertex shader does not change with its pixel shader's file type
            }
        }
    }
    mesh_vs_keys.extend(pvm_vs.iter().cloned()); // from here on: the vertex shaders whose own source a later step composes from
    pvm_vs.extend(pvm_ms);
    let digest_s = t_dig.elapsed().as_secs_f64();

    // ---- the cache -------------------------------------------------------------------------------------------------------------------
    let progress = Progress::new(log);
    progress.step("cache check", 0, keys.len(), true);
    let looked: Vec<Option<Stored>> = pool.install(|| {
        keys.par_iter()
            .map(|k| {
                if stop_asked(env, o) {
                    None
                } else {
                    store.lookup(&digests[k])
                }
            })
            .collect()
    });
    if stop_asked(env, o) {
        log(
            "[stop] the shader build was asked to stop during the cache check: nothing was translated yet",
        );
        return Err(stopped_build(o, &store, &tmp));
    }
    let tables_wanted = o.tables && o.keys.is_none() && !is_partial;
    let (stored, mut locs_map, hits) =
        collect_cache_hits(&keys, looked, tables_wanted, &mesh_vs_keys);
    if !o.live_cover_locs.is_empty() {
        locs_map.insert(
            crate::live::LIVE_COVER_KEY.to_string(),
            o.live_cover_locs.clone(),
        );
    }
    progress.step("cache check", keys.len(), keys.len(), true);
    let hit_set: BTreeSet<&String> = hits.iter().collect();
    let misses: Vec<String> = keys
        .iter()
        .filter(|k| !hit_set.contains(k))
        .cloned()
        .collect();
    let mut raw_records = false;
    if let Some(have) = o
        .free_space
        .map(|free| free(&out_dir))
        .and_then(|b| u64::try_from(b).ok())
        && !misses.is_empty()
    {
        let (mut made, mut left) = (Made::default(), 0u64);
        for (k, code) in keys.iter().zip(&code_sizes) {
            match stored.get(k) {
                Some(st) => made.add(*code, st.total_bytes()),
                None => left += code,
            }
        }
        let unique = if !o.dedup_extents {
            (1.0, 1.0)
        } else if made.measured() {
            let made: Vec<&Arc<Stored>> = keys.iter().filter_map(|k| stored.get(k)).collect();
            let u = pool.install(|| unique_share(&made));
            (u.min(LEAST_UNIQUE), u)
        } else {
            (LEAST_UNIQUE, 1.0)
        };
        // the cache grows by the shaders left: packed as they come in a kept single-file cache, else plain until the build ends
        let cache = if o.cache_keep && o.single_file_cas {
            CACHE_PACKED
        } else {
            1.0
        };
        // a cache that is not kept takes its records raw, at the files' size: compressed for this build if that is what it takes to fit
        let packed = store.writes_raw_records().then_some(if o.air_emit {
            RECORDS_PACKED_AIR
        } else {
            CACHE_PACKED
        });
        let strict = unpurged(o, &out_dir, have);
        let (least, likely, compress) = space_plan(&made, left, unique, cache, packed, strict);
        raw_records = packed.is_some() && !compress;
        let gb = |n: u64| n as f64 / (1u64 << 30) as f64;
        if compress {
            store.compress_pack();
            log(&format!(
                "shader cache: {:.1} GB free is short for this build: its entries are compressed, which takes longer and less space",
                gb(strict)
            ));
        }
        log(&format!(
            "shader build: about {:.1} GB to write ({} shaders to translate of {}), {:.1} GB free",
            gb(likely),
            misses.len(),
            keys.len(),
            gb(have)
        ));
        if have < least {
            clean_failed_build(o, &store, &tmp, None, &[]);
            return Err(format!(
                "{} {:.1} GB free, the shaders of this game need about {:.1} GB",
                ibuilder_pipeline::shaders::NO_SPACE,
                gb(have),
                gb(likely)
            ));
        }
        if have < likely {
            log(
                "[ORANGE] the shader library may not fit: free some space while it builds (what is translated is kept if it does not)",
            );
        }
    }
    // the order of the work (`order.rs`): the game's own shaders first. It changes when a shader is made, never what is made
    let (misses, classes) = match o.priority.then(|| Priority::load(&game)).flatten() {
        Some(p) if !misses.is_empty() => {
            let (m, c) = p.arrange(misses);
            let n = order::counts(&c);
            log(&format!(
                "shader order: {} of {} shaders to translate are in shader_seen.tsv, {} more in pso_manifest.tsv, {} the rest: the game's own first",
                n[0],
                m.len(),
                n[1],
                n[2]
            ));
            (m, c)
        }
        _ => {
            let c = order::no_priority(misses.len());
            (misses, c)
        }
    };
    // when the head of each class is finished (the log's answer to "how soon does a stopped build cover what the game asks for")
    let marks = Marks::new(&misses, &classes);

    let shared = Shared {
        env,
        tools,
        o,
        map: &map,
        facts: &facts,
        pairs: &pairs,
        packs: &packs,
        store: &store,
        tmp: tmp.clone(),
        digests: &digests,
        stored: Mutex::new(stored),
        locs: Mutex::new(locs_map),
        results: Mutex::new(
            hits.iter()
                .map(|k| ShaderResult {
                    key: k.clone(),
                    status: "ok".into(),
                    detail: String::new(),
                })
                .collect(),
        ),
        done: AtomicUsize::new(hits.len()),
        total: keys.len(),
        progress: Progress::new(log),
        stopped: AtomicBool::new(false),
        marks,
        live_prep_count: AtomicUsize::new(0),
        mesh_vs_keys,
        air_direct_hits: AtomicUsize::new(0),
        air_fallback_reasons: Mutex::new(HashMap::new()),
        air_side_fallback: AtomicUsize::new(0),
        air_side_fallback_reasons: Mutex::new(HashMap::new()),
        xlate_dedup: Mutex::new(XlateDedupCache::new()),
        xlate_dedup_hits: AtomicUsize::new(0),
        struct_sources: Mutex::new(StructDedupCache::new()),
        struct_dedup_hits: AtomicUsize::new(0),
        first_sample_drop,
        first_sample_dropped: AtomicUsize::new(0),
        fp16_relaxed: AtomicUsize::new(0),
        groups: Groups::default(),
        shared: AtomicUsize::new(0),
        raw_records: AtomicBool::new(raw_records),
        keys: &keys,
        code_sizes: &code_sizes,
        hit: hits.len(),
    };

    // ---- translate and finish --------------------------------------------------------------------------------------------------------
    // One stream: every worker takes a few shaders, translates them in one call and finishes them, until none is left. The paired vertex shaders read their pixel shaders' MSL
    // (vs_pad): each waits for its own partners only (`Sched`), not for every shader without pairs.
    let sched = Sched::new(&misses, &pairs, nj, o.xlate_group, &classes);
    let group_ids = AtomicUsize::new(0);
    if !misses.is_empty() {
        pool.install(|| known_firsts(&shared, &hits));
    }
    std::thread::scope(|s| {
        for i in 0..nj {
            let (shared, sched, misses, group_ids) = (&shared, &sched, &misses, &group_ids);
            // a worker runs the finisher's scanners over 20-45 KB texts with recursive descent in places: more than the default 2 MiB stack, as virtual address space only
            std::thread::Builder::new()
                .name(format!("shaderbuild-{i}"))
                .stack_size(WORKER_STACK)
                .spawn_scoped(s, move || {
                    ibuilder_pipeline::sys::qos::lower_worker_qos();
                    let _break = BreakOnPanic(sched);
                    while let Some(taken) = sched.take(shared) {
                        let keys: Vec<&str> = taken.iter().map(|&m| misses[m].as_str()).collect();
                        let mut g = translate_group(
                            shared,
                            sched,
                            group_ids.fetch_add(1, Ordering::Relaxed),
                            &taken,
                            &keys,
                        );
                        for (&m, &k) in taken.iter().zip(&keys) {
                            if shared.stopping() {
                                break; // a stop: no shader is started any more (the one in hand was finished above)
                            }
                            if g.parked.contains(k) {
                                continue; // taken again once the first of its group is done
                            }
                            let first = fin(shared, &mut g, k);
                            if let Some(id) = g.firsts.get(k) {
                                sched.unpark(shared.groups.end(id, first));
                            }
                            sched.done(m);
                        }
                    }
                })
                .expect("spawn a shader build worker");
        }
    });
    counting.clear_dedup();
    if shared.stopping() {
        // every shader that was finished is in the cache whole (an entry is written beside its name and renamed into place by the worker that made it, before that worker takes the next one)
        log(&format!(
            "[stop] shader build stopped: {} of {} shaders are finished and kept in the shader cache ({} of them from before this build); the next build restores them",
            shared.done.load(Ordering::SeqCst),
            keys.len(),
            hits.len()
        ));
        return Err(stopped_build(o, &store, &tmp));
    }
    shared.progress.step(
        "compiling",
        shared.done.load(Ordering::SeqCst),
        keys.len(),
        true,
    );

    // ---- universal ray-tracing libraries (`dmsh_build.py finish_rt_step`) -------------------------------------------------------------
    let mut rt_digests: HashMap<String, String> = HashMap::new();
    let mut rt_built: Vec<(String, rt_build::BuiltJob)> = Vec::new();
    let mut rt_cache_hits = 0usize;
    let mut rt_cache_misses = 0usize;
    if !rt_skips.is_empty() || !rt_plans.is_empty() {
        {
            let mut res_guard = shared.results.lock().unwrap();
            for (key, err) in &rt_skips {
                res_guard.push(ShaderResult {
                    key: key.clone(),
                    status: "RT failed".into(),
                    detail: err.clone(),
                });
            }
        }
        if !rt_plans.is_empty() {
            let rt_work = tmp.join("rt");
            let profile_rows = game.profile_rows();
            let code_fp = rt_compile::rt_code_fingerprint(
                &env.finisher.fingerprint(),
                o.xlate.debug,
                o.xlate.reduced,
                &o.chain,
            );
            let total_rt = rt_plans.len();
            log(&format!("compiling RT library: 0/{total_rt} shaders"));
            for (idx, (key, plan)) in rt_plans.into_iter().enumerate() {
                if stop_asked(env, o) {
                    return Err(stopped_build(o, &store, &tmp));
                }
                let digest =
                    rt_compile::cache_digest(&plan, &rt_tools_fp, &code_fp, &profile_rows, &key);
                let requested = !want_rt.is_empty()
                    && (key == rt_compile::KEY
                        || plan
                            .modules
                            .iter()
                            .any(|m| want_rt.contains(&format!("{:016x}", m.key))));
                let cached = store.lookup(&digest);
                let step_result: Result<Stored, String> = if let Some(st) = cached {
                    rt_cache_hits += 1;
                    Ok(st)
                } else {
                    rt_cache_misses += 1;
                    match rt_compile::build_library(
                        &plan,
                        &rt_work,
                        tools,
                        &o.chain,
                        o.xlate.debug,
                        o.xlate.reduced,
                        &key,
                    ) {
                        Ok((source, refl)) => {
                            let refl_bytes = dumps(&refl, &Opts::INDENT1).into_bytes();
                            let out_files = vec![
                                (format!("{key}_b.metal"), source.into_bytes()),
                                (format!("{key}_b.json"), refl_bytes),
                            ];
                            store
                                .commit(&digest, &Meta::default(), &out_files, true)
                                .map_err(|e| format!("library write failed: {e}"))
                        }
                        Err(e) => Err(e),
                    }
                };
                match step_result {
                    Ok(st) => {
                        rt_digests.insert(key.clone(), digest);
                        shared
                            .stored
                            .lock()
                            .unwrap()
                            .insert(key.clone(), Arc::new(st));
                        shared.results.lock().unwrap().push(ShaderResult {
                            key: key.clone(),
                            status: "ok".into(),
                            detail: String::new(),
                        });
                        rt_built.push((key, plan));
                    }
                    Err(e) => {
                        if requested {
                            clean_failed_build(o, &store, &tmp, None, &[]);
                            return Err(format!("[RED] {e}"));
                        }
                        let label = if key != rt_compile::KEY {
                            format!(" {key}")
                        } else {
                            String::new()
                        };
                        log(&format!("[RED] RT library{label} skipped: {e}"));
                        shared.results.lock().unwrap().push(ShaderResult {
                            key,
                            status: "RT failed".into(),
                            detail: e,
                        });
                    }
                }
                log(&format!(
                    "compiling RT library: {}/{total_rt} shaders",
                    idx + 1
                ));
            }
        }
    }

    // ---- summary ---------------------------------------------------------------------------------------------------------------------
    let results = shared.results.lock().unwrap().clone();
    let mut by_status: BTreeMap<String, usize> = BTreeMap::new();
    for r in &results {
        *by_status.entry(r.status.clone()).or_default() += 1;
    }
    let ok = by_status.get("ok").copied().unwrap_or(0);
    let failed: BTreeMap<String, usize> = by_status
        .iter()
        .filter(|(k, _)| *k != "ok")
        .map(|(k, v)| (k.clone(), *v))
        .collect();
    log(&format!(
        "shaders {}: ok {ok}{}",
        results.len(),
        failed
            .iter()
            .map(|(k, v)| format!(", {k} {v}"))
            .collect::<String>()
    ));
    log(&format!(
        "shader cache: hit {}, rebuilt {}",
        hits.len(),
        misses.len()
    ));
    if !misses.is_empty() {
        log(&format!("  new key {}", misses.len()));
    }
    for st in failed.keys() {
        let mut reasons: BTreeMap<&str, usize> = BTreeMap::new();
        for r in results.iter().filter(|r| &r.status == st) {
            *reasons.entry(r.detail.as_str()).or_default() += 1;
        }
        let mut v: Vec<(&str, usize)> = reasons.into_iter().collect();
        v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
        for (d, n) in v.into_iter().take(10) {
            log(&format!("  [{st}] {n:5}  {d}"));
        }
    }
    // an entry that could not be written (a full drive): the library would miss shaders that did build, which is worse than no library (the Python rolled the batch back and went on from files; here the
    // finished entries are in the cache, so the rerun after freeing space resumes)
    if let Some(n) = failed.get("library write failed") {
        let why = results
            .iter()
            .find(|r| r.status == "library write failed")
            .map(|r| r.detail.clone())
            .unwrap_or_default();
        // the stage and the work files go (the next build starts from an empty work folder anyway), so a full drive gets that space back now
        clean_failed_build(o, &store, &tmp, None, &[]);
        return Err(format!(
            "[RED] {n} finished shader(s) could not be written ({why}): is the drive full? {}",
            failed_build_hint(
                &store,
                why.contains("No space left")
                    || why.contains("Disk quota")
                    || why.contains("os error 28")
                    || why.contains("os error 69")
                    || why.contains("StorageFull")
                    || why.contains("QuotaExceeded")
            )
        ));
    }
    // a stop that came after the last shader: the library is not composed (every shader is in the cache, the next build only has to compose it)
    if stop_asked(env, o) {
        log(
            "[stop] the shader build was asked to stop after the last shader: every shader is in the shader cache, the library is not composed",
        );
        return Err(stopped_build(o, &store, &tmp));
    }
    // `mesh_finish`: passthrough geometry as mesh shaders, once every shader is finished (dmsh_build.py l.1080-1117)
    let mesh_dir = work.join("mesh");
    let (mesh_files, mesh_stats) = build_mesh_libs(
        &shared.stored.lock().unwrap(),
        &game.mesh_pairs(Some(&o.pkg_dir)),
        &game.asked_mesh_pairs(),
        &mesh_dir,
        &pool,
        &|l| log(l),
    );
    log(&mesh_stats.line());
    // `pvm_finish`: the vertex shaders as mesh shaders for the GPUs before Apple10, in a game with LDTRAM pixel shaders (dmsh_build.py, `_bm`)
    let pvm = build_pvm_libs(
        &shared.stored.lock().unwrap(),
        &pairs,
        &pvm_vs,
        &o.live_pv_locs,
        &mesh_dir,
        &pool,
        &|l| log(l),
    );
    if let Some(l) = pvm.line() {
        log(&l);
    }

    // ---- tables, stamp, library ------------------------------------------------------------------------------------------------------
    let t_lib = Instant::now();
    let stored = shared.stored.into_inner().unwrap();
    let has_apple10_only_pv = !o.pv_fallback
        && pv_pixel_keys.iter().any(|k| {
            !stored.get(k).is_some_and(|st| {
                let bpv_m = format!("{k}_bpv.metal");
                let bpv_l = format!("{k}_bpv.metallib");
                st.files.iter().any(|(n, _, _)| n == &bpv_m || n == &bpv_l)
            })
        });
    let apple10_marker = game.table("apple10_only.tsv");
    if has_apple10_only_pv {
        let _ = write_atomic(&apple10_marker, b"apple10_only\t1\n");
    } else {
        let _ = std::fs::remove_file(&apple10_marker);
    }
    let mut entries: Vec<(&String, &Arc<Stored>)> = stored.iter().collect();
    entries.sort_by(|a, b| a.0.cmp(b.0));
    let mut files: Vec<(String, Source)> = Vec::new();
    let mut precomputed_origins = if rt_digests.is_empty() {
        collect_precomputed_origins(&entries, shared.digests)
    } else {
        let mut all_digests = shared.digests.clone();
        all_digests.extend(rt_digests);
        collect_precomputed_origins(&entries, &all_digests)
    };
    let mut total_names = 0usize;
    for (key, st) in &entries {
        if pvm.reflections.contains_key(*key) {
            // its reflection in the library is not the entry's: a later build must not take the entry back from there
            for (n, _, _) in &st.files {
                precomputed_origins.remove(n);
            }
        }
        for (n, off, len) in &st.files {
            if n.ends_with(".meshsrc") {
                continue;
            }
            if let Some(json) = pvm.reflections.get(*key).filter(|_| n.ends_with("_b.json")) {
                files.push((n.clone(), Source::Bytes(json.clone())));
                total_names += 1;
                continue;
            }
            let (path, off, len) = (st.path.clone(), *off, *len);
            let src = if let Some((pack, digest)) = &st.pack_cas {
                Source::PackCas {
                    pack: Arc::clone(pack),
                    digest: digest.clone(),
                    name: n.clone(),
                    len,
                }
            } else if st.packed {
                Source::Packed { path, off, len }
            } else {
                Source::Range { path, off, len }
            };
            files.push((n.clone(), src));
            total_names += 1;
        }
    }
    let _ = total_names;
    files.extend(mesh_files);
    files.extend(pvm.files);
    if !rt_built.is_empty() && rt_built.iter().any(|(k, _)| k != rt_compile::KEY) {
        let index = rt_compile::index_document(&rt_built, &o.chain);
        let index_bytes = dumps(&index, &Opts::INDENT1).into_bytes();
        files.push((rt_compile::INDEX.into(), Source::Bytes(index_bytes)));
    }
    let (mut c1_n, mut cb_n) = (0usize, 0usize);
    if tables_wanted {
        let head = table_head(&o.chain, &inputs);
        let c1 = c1_lines(entries.iter().map(|(_, s)| s.meta.c1.clone()));
        let cb = cb_lines(entries.iter().map(|(_, s)| s.meta.cb.clone()));
        c1_n = c1.len();
        cb_n = cb.len();
        let mut c1_text = head.clone();
        for l in &c1 {
            c1_text.push_str(l);
            c1_text.push('\n');
        }
        let mut cb_text = head;
        cb_text.push_str(CB_COMMENT);
        for l in &cb {
            cb_text.push_str(l);
            cb_text.push('\n');
        }
        // whole or not at all: stage 3 of the pipeline copies these two out of the build's profile copy after the build returns
        write_atomic(&game.table("c1_full.tsv"), c1_text.as_bytes()).map_err(|e| e.to_string())?;
        write_atomic(&game.table("cb_extent.tsv"), cb_text.as_bytes())
            .map_err(|e| e.to_string())?;
        files.push(("c1_full.tsv".into(), Source::Bytes(c1_text.into_bytes())));
        files.push(("cb_extent.tsv".into(), Source::Bytes(cb_text.into_bytes())));
        let slots: usize = cb.iter().map(|r| r.matches(':').count()).sum();
        let ro: usize = cb
            .iter()
            .map(|r| {
                r.split_once('\t')
                    .map(|x| x.1)
                    .unwrap_or("")
                    .split_whitespace()
                    .filter(|w| {
                        w.starts_with('s')
                            && w[1..].bytes().all(|b| b.is_ascii_digit())
                            && w.len() > 1
                    })
                    .count()
            })
            .sum();
        log(&format!("library stamp: game {}, inputs {inputs}", game.id));
        log(&format!("c1_full.tsv: not proven bounded: {c1_n} shaders"));
        log(&format!(
            "cb_extent.tsv: bounded uniform reads: {slots} slots; storage slots never written: {ro}; {cb_n} shaders"
        ));
    }
    files.push((
        STAMP.into(),
        Source::Bytes(stamp_text(&game.id, &inputs).into_bytes()),
    ));
    let img = out_dir.join(format!("b-{}.img", o.chain));
    struct PackPinGuard<'a>(&'a Store);
    impl Drop for PackPinGuard<'_> {
        fn drop(&mut self) {
            self.0.clear_pack_pins();
        }
    }
    let pin_guard = PackPinGuard(&store);
    // nxnative e3f2d21f: a library that cannot be written (a full drive at the end of a build) leaves no partial output (write_image removes its .part; the stage, the work
    // files, the mesh outputs and this build's two tables go) and stops with one red line that says what to do
    let (size, nfiles) = if o.dedup_extents {
        let (sz, nf, saved) =
            write_image_dedup_with_origins(files, &img, Some(&precomputed_origins), o.lib_pack)
                .map_err(|e| {
                    let tables: Vec<PathBuf> = if tables_wanted {
                        vec![game.table("c1_full.tsv"), game.table("cb_extent.tsv")]
                    } else {
                        Vec::new()
                    };
                    clean_failed_build(o, &store, &tmp, Some(&mesh_dir), &tables);
                    format!(
                        "[RED] could not write {}: {e}. {}",
                        img.display(),
                        failed_build_hint(&store, crate::cache::is_disk_full(&e))
                    )
                })?;
        if saved > 0 {
            log(&format!(
                "library dedup: shared identical extents saved {:.1} MiB",
                saved as f64 / 1048576.0
            ));
        }
        (sz, nf)
    } else {
        write_image_with_origins(files, &img, Some(&precomputed_origins), o.lib_pack).map_err(
            |e| {
                let tables: Vec<PathBuf> = if tables_wanted {
                    vec![game.table("c1_full.tsv"), game.table("cb_extent.tsv")]
                } else {
                    Vec::new()
                };
                clean_failed_build(o, &store, &tmp, Some(&mesh_dir), &tables);
                format!(
                    "[RED] could not write {}: {e}. {}",
                    img.display(),
                    failed_build_hint(&store, crate::cache::is_disk_full(&e))
                )
            },
        )?
    };
    drop(pin_guard);
    if !o.discard_cache {
        store.compact_pack_if_over_limit();
    }
    let library_s = t_lib.elapsed().as_secs_f64();
    log(&format!(
        "{}: {nfiles} files, {size} bytes, {:.0} s",
        img.display(),
        t_start.elapsed().as_secs_f64()
    ));

    if !o.keep_work {
        store.remove_stage();
        rmtree(&tmp);
        rmtree(&mesh_dir);
    }
    if o.cache_keep {
        // the library is composed and the stage is gone: the entries this build wrote or hit go packed (the drive gets the plain bytes back), on the build's own threads
        let t_pack = Instant::now();
        let (n, plain, packed) = store.pack_pending(nj);
        if n > 0 {
            log(&format!(
                "shader cache: {n} entries packed in {:.1} s ({:.2} GiB of plain entries became {:.2} GiB)",
                t_pack.elapsed().as_secs_f64(),
                plain as f64 / 1073741824.0,
                packed as f64 / 1073741824.0
            ));
        }
    }
    if let Some((n, bytes)) = store.pack_counts() {
        log(&format!(
            "shader cache: single-file CAS holds {n} entries, {:.2} GiB",
            bytes as f64 / 1073741824.0
        ));
    }
    if let Some(e) = store.pack_error() {
        log(&format!(
            "shader cache: single-file CAS write failed ({e}): those entries went to the folder cache"
        ));
    }
    let failures: Vec<ShaderResult> = results
        .iter()
        .filter(|r| r.status != "ok")
        .take(1000)
        .cloned()
        .collect();
    let st = &counting.stats;
    let dedup_hits = st.spirv_dedup_hits.load(Ordering::Relaxed);
    if dedup_hits > 0 {
        log(&format!(
            "spirv-cross dedup: {dedup_hits} duplicate SPIR-V calls skipped"
        ));
    }
    if o.fp16_relax {
        log(&format!(
            "fp16 relax: {} pixel shader source(s) relaxed",
            shared.fp16_relaxed.load(Ordering::Relaxed)
        ));
    }
    if shared.first_sample_drop {
        log(&format!(
            "first-sample discard ({} drop): gone from {} pixel shader(s)",
            crate::first_sample::KEY,
            shared.first_sample_dropped.load(Ordering::Relaxed)
        ));
    }
    if o.struct_dedup {
        log(&format!(
            "struct dedup: {} .metal source(s) replaced by a structurally identical one",
            shared.struct_dedup_hits.load(Ordering::Relaxed)
        ));
    }
    let same = shared.shared.load(Ordering::Relaxed);
    if same > 0 {
        log(&format!(
            "same shaders: {same} of {} are another one under a second key and took its files",
            misses.len()
        ));
    }
    let xlate_dedup_hits = shared.xlate_dedup_hits.load(Ordering::Relaxed);
    if xlate_dedup_hits > 0 {
        log(&format!(
            "xlate dedup: {xlate_dedup_hits} duplicate translation calls skipped"
        ));
    }
    let air_counts = if o.air_emit {
        count_air_outputs(entries.iter().map(|(_, st)| st.files.as_slice()))
    } else {
        AirOutputCounts::default()
    };
    let air_emitted = air_counts.emitted;
    let air_direct_hits = shared.air_direct_hits.load(Ordering::Relaxed);
    let air_bx_emitted = air_counts.bx;
    let air_bf_emitted = air_counts.bf;
    let air_bv_emitted = air_counts.bv;
    let air_fallback = air_counts.fallback;
    let all_core = sorted_reasons(&shared.air_fallback_reasons);
    let all_side = sorted_reasons(&shared.air_side_fallback_reasons);
    let top8 = |v: &[(String, usize, String)]| -> Vec<(String, usize)> {
        v.iter().take(8).map(|(r, n, _)| (r.clone(), *n)).collect()
    };
    let air_fallback_reasons = top8(&all_core);
    let air_side_fallback = shared.air_side_fallback.load(Ordering::Relaxed);
    let air_side_fallback_reasons = top8(&all_side);
    if o.air_emit {
        // every reason, for the pack (`pack.txt`'s neighbour) and the report the app sends; best effort: a build does not fail for it
        let tsv = air_fallback_tsv(&all_core, &all_side, misses.len(), hits.len());
        if let Err(e) = crate::cache::write_atomic(&out_dir.join(AIR_FALLBACK_TSV), tsv.as_bytes())
        {
            log(&format!("air emit: {AIR_FALLBACK_TSV} not written: {e}"));
        }
        let mut msg = format!(
            "air emit: {air_emitted} .metallib ({air_direct_hits} direct, {air_bx_emitted} _bx, {air_bf_emitted} _bf, {air_bv_emitted} _bv), {air_fallback} .metal fallback"
        );
        if !air_fallback_reasons.is_empty() {
            let top: Vec<String> = air_fallback_reasons
                .iter()
                .map(|(r, c)| format!("{r}={c}"))
                .collect();
            msg.push_str(&format!("; top fallbacks: {}", top.join(", ")));
        }
        log(&msg);
        if air_side_fallback > 0 {
            let top: Vec<String> = air_side_fallback_reasons
                .iter()
                .map(|(r, c)| format!("{r}={c}"))
                .collect();
            log(&format!(
                "air side fallbacks: {air_side_fallback} .metal ({})",
                top.join(", ")
            ));
        }
    }
    let memo_n = |f: fn(&toolmemo::MemoStats) -> &AtomicU64| {
        memo.as_ref()
            .map_or(0, |m| f(&m.stats).load(Ordering::Relaxed))
    };
    if let Some(m) = &memo {
        log(&m.stats.line());
    }
    Ok(BuildReport {
        image: img,
        shaders: results.len(),
        ok,
        failed,
        failures,
        cache_hit: hits.len() + rt_cache_hits,
        cache_miss: misses.len() + rt_cache_misses,
        files: nfiles,
        bytes: size,
        c1_unproven: c1_n,
        cb_shaders: cb_n,
        inputs_digest: inputs,
        mesh_built: mesh_stats.built,
        mesh_missing: mesh_stats.missing,
        mesh_not_composed: mesh_stats.not_composed,
        rt_modules,
        rt_libraries: rt_built.len(),
        translate_calls: st.xlate_calls.load(Ordering::Relaxed),
        translate_s: st.xlate_ns.load(Ordering::Relaxed) as f64 / 1e9,
        spirv_cross_calls: st.spirv_calls.load(Ordering::Relaxed),
        spirv_cross_s: st.spirv_ns.load(Ordering::Relaxed) as f64 / 1e9,
        wall_s: t_start.elapsed().as_secs_f64(),
        digest_s,
        library_s,
        memo_xlate_hits: memo_n(|s| &s.xlate_hits),
        memo_xlate_misses: memo_n(|s| &s.xlate_misses),
        memo_cross_hits: memo_n(|s| &s.cross_hits),
        memo_cross_misses: memo_n(|s| &s.cross_misses),
        partial: is_partial,
        total_map_shaders,
        air_emitted,
        air_fallback,
        air_fallback_reasons,
    })
}

/// Returns `None` when the shader does not rely on `post.rs`/multi-entry/mesh-stage rewrites
/// that are not lowered directly into AIR, or `Some(reason)` with a low-cardinality bucket label.
///
/// The reflection is checked against an allowlist: every top-level key must be one whose meaning the AIR
/// emitter reproduces (or one that only describes the shader or a side library that keeps its own file).
/// A key written by an MSL-only rewrite, or one this list does not know yet, keeps the shader on its MSL.
fn parse_layer_from(v: &Value) -> Option<(u32, u8)> {
    let loc = u32::try_from(v.get("loc")?.as_u64()?).ok()?;
    let comp = match v.get("comp")?.as_str()? {
        "x" => 0,
        "y" => 1,
        "z" => 2,
        "w" => 3,
        _ => return None,
    };
    Some((loc, comp))
}

fn air_ineligible_reason(
    _key: &str,
    job: &Value,
    refl: Option<&Value>,
    metal_src: Option<&[u8]>,
) -> Option<String> {
    let stage = job.get("stage").and_then(|v| v.as_str()).unwrap_or("");
    if !matches!(stage, "vs" | "ps" | "cs" | "hs" | "ds") {
        return Some(format!("stage:{stage}"));
    }
    if job
        .get("mesh_stage")
        .and_then(|v| v.as_object())
        .is_some_and(|m| !m.is_empty())
    {
        return Some("mesh_stage".into());
    }
    if stage == "vs" {
        if job
            .get("int_inputs")
            .and_then(|v| v.as_array())
            .is_some_and(|a| !a.is_empty())
        {
            return Some("vs_int_inputs".into());
        }
        if job.get("has_tf").and_then(|v| v.as_bool()) == Some(true) || job.get("tf").is_some() {
            return Some("vs_tf".into());
        }
    }
    if let Some(msl) = metal_src {
        const MSL_PATTERNS: &[(&[u8], &str)] = &[
            (b"dm_pool_read_1d", "msl:dm_pool_read_1d"),
            (b"[[buffer(25)]]", "msl:buffer25"),
            (b"[[buffer(27)]]", "msl:buffer27"),
            (b"dmsh_hmma16816_f16", "msl:dmsh_hmma16816_f16"),
            (
                b"simdgroup_multiply_accumulate",
                "msl:simdgroup_multiply_accumulate",
            ),
        ];
        for &(pat, label) in MSL_PATTERNS {
            // a hull kernel's [[buffer(25)]] / [[buffer(27)]] are the engine's capture records and patch outputs
            // (tess_lower_for_air), not a size table
            if stage == "hs" && matches!(label, "msl:buffer25" | "msl:buffer27") {
                continue;
            }
            if memchr::memmem::find(msl, pat).is_some() {
                return Some(label.into());
            }
        }
    }
    if matches!(stage, "hs" | "ds")
        && let Err(e) = tess_refl(stage, refl)
    {
        return Some(e);
    }
    if let Some(r) = refl {
        let Some(obj) = r.as_object() else {
            return Some("refl:non_object".into());
        };
        let is_str = |v: &Value, s: &str| v.as_str() == Some(s);
        let entry_u_side = r.get("entry_u_side").and_then(|v| v.as_bool()) == Some(true);
        for (k, v) in obj {
            let ok = match k.as_str() {
                // what the shader is, and facts the host reads off it (finish/mod.rs `refl`, finalize)
                "key" | "route" | "chain" | "dm_ctl" | "source" | "pc_paired" | "stage"
                | "msl_entry_kind" | "threadgroup_size" | "c1" | "notes" | "drv_reads"
                | "drv_unfillable" | "bindings" | "vertex_inputs" | "raster" | "vs_pad"
                | "chain_metal" | "chain_compiler" | "chain_metal_cut" => true,
                // the AIR emitter writes main0 only
                "entry" => is_str(v, "main0"),
                // vs: main0_z (emit_vs_depth_variants) and main0_gs (emit_vs_geometry_capture) are emitted; a layer write is
                // the shader's own [[render_target_array_index]] output. `pull` (`<key>_bp`) and `vin` (`<key>_bv`) describe side
                // libraries with files of their own: `_bp` stays a source, `_bv` is emitted from `vin` or stays a source
                // ds: the same two entries (tess_lower_for_air makes the domain a vertex function); tess: checked by tess_refl
                "entry_z" => matches!(stage, "vs" | "ds") && is_str(v, "main0_z"),
                "entry_geometry_capture" => matches!(stage, "vs" | "ds") && is_str(v, "main0_gs"),
                "tess" => matches!(stage, "hs" | "ds"),
                "entry_discard" => stage == "vs" && is_str(v, "main0_discard"),
                "entry_layer" => {
                    stage == "vs"
                        && is_str(v, "main0_l")
                        && obj.get("layer_from").and_then(parse_layer_from).is_some()
                }
                "entry_layer_z" => {
                    stage == "vs"
                        && is_str(v, "main0_lz")
                        && obj.get("layer_from").and_then(parse_layer_from).is_some()
                }
                "layer_from" => {
                    stage == "vs"
                        && parse_layer_from(v).is_some()
                        && obj.get("entry_layer").is_some_and(|x| is_str(x, "main0_l"))
                }
                // `bias_depth` (`<key>_bd`, the bias-clamp depth-only library, vsunit.rs) names a side library with a file of its own, as
                // `pull` does: `_bd` stays a source the host loads next to the base (nvn_mtl.m bc_vs_fn), so the base `_b` can still be emitted
                "layer_out" | "pull" | "vin" | "bias_depth" => stage == "vs",
                // ps: blend_zero is lowered by enable_blend_zero; alpha / logic / fetch / entry_u_side describe the `_bx` / `_bf`
                // side libraries (emitted by try_emit_air_ps_side, or left as sources). main0_u inline in `_b` is not emitted
                "blend_zero" | "alpha" | "logic" | "fetch" | "entry_u_side" | "entry_u_alpha"
                | "entry_u_logic" | "entry_u_dual" | "entry_u_depth" | "early_read_only" => {
                    stage == "ps"
                }
                "entry_early" => stage == "ps" && is_str(v, "main0_early"),
                // the attributes read per vertex (TranslateOptions::per_vertex), and whether there is a `<key>_bpv`
                "per_vertex" | "per_vertex_lib" => stage == "ps",
                "entry_u" => stage == "ps" && entry_u_side,
                // post.rs viewport_mask: an MSL rewrite of the viewport index output
                "viewport_mask" => v.as_bool() == Some(false),
                // first_store: the host writes these words before the dispatch, the shader no longer stores them. Since 100a5f2 the translator takes the
                // stores out (FirstStoreHoist) before the SPIR-V the AIR emitter reads, but that path was never checked on a device: such shaders keep the source
                "first_store" => v.as_array().is_some_and(|a| a.is_empty()),
                // shared memory past Metal's 32 KiB, in the host's dm_tg (cs.rs tg_spill): TranslateOptions::tg_spill; loop_sites is lowered in AIR for cs
                "tg_spill" => {
                    v.as_u64() == Some(0)
                        || (stage == "cs" && v.as_u64().is_some_and(|n| u32::try_from(n).is_ok()))
                }
                "loop_sites" => {
                    v.as_array().is_some_and(|a| a.is_empty()) || (stage == "cs" && v.is_array())
                }
                // Everything else names an entry point or rewrite only the MSL has: entry_tf / tf_strides,
                // geometry, tess, mesh_stage / mesh_spill / entry_object, inline entry_u, entry_d / entry_wl / entry_z_wl,
                // and keys added after this list
                _ => false,
            };
            if !ok {
                return Some(format!("refl:{k}"));
            }
        }
    }
    None
}

/// The three inputs of the direct SPIR-V → AIR path, borrowed when they can be.
type DirectInputs<'a> = (
    std::borrow::Cow<'a, [u8]>,
    std::borrow::Cow<'a, [u8]>,
    std::borrow::Cow<'a, [u8]>,
);

/// What the cache gave: stored entries by key, their tables by key, and the keys still to build.
type CacheHits = (
    HashMap<String, Arc<Stored>>,
    HashMap<String, BTreeSet<u32>>,
    Vec<String>,
);

fn collect_cache_hits(
    keys: &[String],
    looked: Vec<Option<Stored>>,
    tables_wanted: bool,
    mesh_vs_keys: &HashSet<String>,
) -> CacheHits {
    let mut stored: HashMap<String, Arc<Stored>> = HashMap::new();
    let mut locs_map: HashMap<String, BTreeSet<u32>> = HashMap::new();
    let mut hits: Vec<String> = Vec::new();
    for (k, st) in keys.iter().zip(looked) {
        if let Some(mut st) = st {
            if mesh_vs_keys.contains(k) {
                let m_name = format!("{k}_b.metal");
                let s_name = format!("{k}_b.meshsrc");
                if !st
                    .files
                    .iter()
                    .any(|(n, _, _)| n == &m_name || n == &s_name)
                {
                    continue;
                }
            }
            if tables_wanted && !st.meta.tables {
                // `rows_of` parses `.metal` source to build `c1_full.tsv` and `cb_extent.tsv`.
                // A `.metallib`-only cache entry (e.g. written by live-shaders or a `--no-tables` AIR build)
                // has no mac-side `.metal` file, so reconstructing tables from it would silently emit empty
                // guard rows: treat it as a cache miss so this build re-computes its tables accurately.
                if !crate::cache::entry_can_supply_tables(
                    &st.meta,
                    st.files.iter().map(|(name, _, _)| name.as_str()),
                ) {
                    continue;
                }
                // an entry made by a build without tables: its rows are made from its files now (the entry itself stays as it is), preserving its recorded ps input locations
                let locs = std::mem::take(&mut st.meta.locs);
                match st.read_all() {
                    Ok(files) => {
                        st.meta = rows_of(&files);
                        st.meta.locs = locs;
                    }
                    Err(_) => continue,
                }
            }
            hits.push(k.clone());
            locs_map.insert(k.clone(), st.meta.locs.iter().copied().collect());
            stored.insert(k.clone(), Arc::new(st));
        }
    }
    (stored, locs_map, hits)
}

fn collect_precomputed_origins(
    entries: &[(&String, &Arc<Stored>)],
    digests: &HashMap<String, String>,
) -> crate::library::PrecomputedOrigins {
    let mut precomputed_origins: crate::library::PrecomputedOrigins = HashMap::new();
    for (key, st) in entries {
        if !st.cacheable || st.files.iter().any(|(n, _, _)| n.ends_with(".meshsrc")) {
            continue;
        }
        if let Some(digest) = digests.get(*key) {
            let meta_json = String::from_utf8_lossy(&st.meta.to_json()).into_owned();
            let entry_names: Vec<String> = st.files.iter().map(|f| f.0.clone()).collect();
            let shared = Arc::new((digest.clone(), meta_json, entry_names));
            for (n, _, _) in &st.files {
                precomputed_origins.insert(n.clone(), Arc::clone(&shared));
            }
        }
    }
    precomputed_origins
}

#[cfg(test)]
fn is_air_eligible(
    key: &str,
    job: &Value,
    refl: Option<&Value>,
    metal_src: Option<&[u8]>,
    _mesh_vs_keys: &HashSet<String>,
) -> bool {
    air_ineligible_reason(key, job, refl, metal_src).is_none()
}

/// The engine's `arr_len` (nvn_refl.m): the element count of `array<T, n>`, 0 for any other type
fn msl_array_len(ty: &str) -> u32 {
    if !ty.starts_with("array<") || !ty.ends_with('>') {
        return 0;
    }
    let Some(c) = ty.rfind(", ") else {
        return 0;
    };
    let digits: String = ty[c + 2..ty.len() - 1]
        .chars()
        .take_while(|ch| ch.is_ascii_digit())
        .collect();
    digits.parse().unwrap_or(0)
}

/// What the reflection says of `spvDescriptorSetBuffer0`, for the AIR emitter.
#[derive(Debug, Default, PartialEq)]
struct ArgbufInfo {
    /// `dm_border` is a member (border_emu)
    border: bool,
    /// `max_aid + 1` as nvn_mtl.m computes it before comparing it with `encodedLength / 8`
    slots: Option<u32>,
    /// each member's slot: the emitter must put every resource there or refuse
    layout: Option<Vec<ibuilder_air::ArgSlot>>,
}

/// Reads the reflection's bindings (each one a member of `spvDescriptorSetBuffer0`, finish/reflect.rs): the slot
/// count nvn_mtl.m expects (`aid + n - 1` with n the member's array length, as nvn_refl.m reads it from `msl_type`;
/// the binding's own `n` is the offset table's length, not a slot count), whether `dm_border` is present, and the
/// slot of every member by its MSL name. `Err` when a binding cannot be placed (no name or no slot).
fn refl_argbuf_info(refl: Option<&Value>) -> Result<ArgbufInfo, String> {
    let Some(r) = refl else {
        return Ok(ArgbufInfo::default());
    };
    let bindings = match r.get("bindings") {
        None | Some(Value::Null) => &[][..],
        Some(Value::Array(a)) => a.as_slice(),
        Some(_) => return Err("bindings is not an array".into()),
    };
    let mut info = ArgbufInfo {
        slots: Some(0),
        layout: Some(Vec::with_capacity(bindings.len())),
        ..Default::default()
    };
    let mut max_aid: i64 = -1;
    for b in bindings {
        let Some(name) = b
            .get("msl_name")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
        else {
            return Err("a binding without msl_name".into());
        };
        let Some(aid) = b.get("arg_id").and_then(|v| v.as_u64()) else {
            return Err(format!("binding {name} has no arg_id"));
        };
        let aid = u32::try_from(aid).map_err(|_| format!("binding {name}: arg_id {aid}"))?;
        if name == "dm_border" {
            info.border = true;
        }
        let n = msl_array_len(b.get("msl_type").and_then(|v| v.as_str()).unwrap_or(""));
        let end = i64::from(aid) + i64::from(n.max(1)) - 1;
        max_aid = max_aid.max(end);
        if let Some(l) = info.layout.as_mut() {
            l.push(ibuilder_air::ArgSlot {
                name: name.to_string(),
                arg_id: aid,
                n,
            });
        }
    }
    if max_aid >= 0 {
        info.slots = Some(u32::try_from(max_aid + 1).map_err(|_| "slot count".to_string())?);
    }
    Ok(info)
}

/// Whether a SPIR-V module names a variable or struct member with `prefix` (OpName / OpMemberName)
fn spv_names_with_prefix(spv: &[u8], prefix: &[u8]) -> bool {
    if spv.len() < 20 || !spv.len().is_multiple_of(4) {
        return false;
    }
    let nwords = spv.len() / 4;
    let word_at = |idx: usize| -> u32 {
        let off = idx * 4;
        u32::from_le_bytes([spv[off], spv[off + 1], spv[off + 2], spv[off + 3]])
    };
    let mut i = 5;
    while i < nwords {
        let hdr = word_at(i);
        let wc = (hdr >> 16) as usize;
        let op = hdr & 0xffff;
        if wc == 0 || i + wc > nwords {
            return false;
        }
        let str_at = match op {
            5 => Some(2),
            6 => Some(3),
            _ => None,
        };
        if let Some(s) = str_at
            && s < wc
            && spv[(i + s) * 4..(i + wc) * 4].starts_with(prefix)
        {
            return true;
        }
        i += wc;
    }
    false
}

fn bucket_air_err(err: &str) -> String {
    let first = err.lines().next().unwrap_or(err).trim();
    for prefix in [
        "unsupported SPIR-V opcode ",
        "unsupported GLSL.std.450 opcode ",
        "unsupported fragment input builtin ",
        "unsupported vertex input builtin ",
        "unsupported compute input builtin ",
    ] {
        if let Some(rest) = first.strip_prefix(prefix) {
            let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if !digits.is_empty() {
                return format!("air:{prefix}{digits}");
            }
        }
    }
    let mut out = String::from("air:");
    let mut in_num = false;
    let mut in_hex = false;
    let bytes = first.as_bytes();
    let mut i = 0;
    while i < bytes.len() && out.len() < 64 {
        let b = bytes[i];
        if b == b'0' && i + 1 < bytes.len() && (bytes[i + 1] == b'x' || bytes[i + 1] == b'X') {
            if !in_hex {
                out.push('N');
                in_hex = true;
            }
            in_num = false;
            i += 2;
            while i < bytes.len() && bytes[i].is_ascii_hexdigit() {
                i += 1;
            }
            continue;
        }
        in_hex = false;
        if b.is_ascii_digit() {
            if !in_num {
                out.push('N');
                in_num = true;
            }
        } else {
            in_num = false;
            let ch = if b == b'\t' || b == b',' {
                ' '
            } else {
                b as char
            };
            out.push(ch);
        }
        i += 1;
    }
    out.trim_end().to_string()
}

/// Emit `<key>_b.metallib` (and `_bx.metallib` for PS) directly from a `DirectAirPlan` without `spirv-cross`.
fn try_emit_air_direct(
    key: &str,
    plan: &ibuilder_shader::finish::spv_direct::DirectAirPlan,
) -> Result<Vec<(String, Vec<u8>)>, String> {
    let layout: Vec<ibuilder_air::ArgSlot> = plan
        .flags
        .argbuf0_layout
        .iter()
        .map(|s| ibuilder_air::ArgSlot {
            name: s.name.clone(),
            arg_id: s.arg_id,
            n: s.n,
        })
        .collect();
    let opts = ibuilder_air::TranslateOptions {
        platform: ibuilder_air::TargetPlatform::IOS,
        min_major: 18,
        min_minor: 0,
        entry_name: "main0".into(),
        binding_mode: ibuilder_air::BindingMode::ArgumentBuffer,
        emit_vs_depth_variants: plan.flags.emit_vs_depth_variants,
        emit_vs_geometry_capture: plan.stage == "vs",
        vs_pad_locs: plan.flags.vs_pad_locs.clone(),
        enable_border_emu: plan.flags.enable_border_emu,
        enable_blend_zero: plan.flags.enable_blend_zero,
        expected_argbuf0_slots: plan.flags.expected_argbuf0_slots,
        argbuf0_layout: Some(layout.clone()),
        rewrite_vp_base_instance: plan.flags.rewrite_vp_base_instance,
        early_fragment_tests: plan.flags.early_fragment_tests,
        emit_ps_early_variant: plan.flags.emit_ps_early_variant,
        enable_metalwa: false,
        vs_layer_from: None,
        emit_vs_discard: false,
        enable_loop_guard: plan.flags.enable_loop_guard,
        tg_spill: 0,
        enable_zsnap: false,
        enable_atomic_fadd: false,
        discard_late: false,
        discard_unify: None,
        per_vertex: false,
        typed_entry: None,
        flip_vert_y: false,
        fixup_clipspace: false,
        use_opname_for_user_attr: false,
    };
    let metallib = ibuilder_air::translate_spirv(&plan.spv, &opts)?;
    let mut outputs = Vec::with_capacity(if plan.flags.has_bx { 3 } else { 2 });
    outputs.push((format!("{key}_b.metallib"), metallib));
    outputs.push((format!("{key}_b.json"), plan.json_bytes.clone()));
    if plan.flags.has_bx {
        let bx_opts = ibuilder_air::PsBxOptions {
            platform: ibuilder_air::TargetPlatform::IOS,
            min_major: 18,
            min_minor: 0,
            emit_alpha: (plan.flags.bx_mask & 0x01) != 0,
            emit_logic: (plan.flags.bx_mask & 0x02) != 0,
            emit_typed: (plan.flags.bx_mask & 0x04) != 0,
            typed_alpha: (plan.flags.bx_mask & 0x08) != 0,
            typed_logic: (plan.flags.bx_mask & 0x10) != 0,
            typed_dual: (plan.flags.bx_mask & 0x20) != 0,
            typed_depth: (plan.flags.bx_mask & 0x40) != 0,
            enable_border_emu: plan.flags.enable_border_emu,
            enable_blend_zero: plan.flags.enable_blend_zero,
            enable_metalwa: false,
            enable_zsnap: false,
            enable_atomic_fadd: false,
            discard_late: false,
            discard_unify: None,
            per_vertex: false,
            // the direct plan leaves a shader whose early tests the build decides to the Metal path: here the SPIR-V says it
            early_logic: false,
            early_typed: false,
            expected_argbuf0_slots: plan.flags.expected_argbuf0_slots,
            argbuf0_layout: Some(layout),
        };
        let bx_lib = ibuilder_air::translate_ps_bx(&plan.spv, &bx_opts)?;
        outputs.push((format!("{key}_bx.metallib"), bx_lib));
    }
    Ok(outputs)
}

/// Replace `<key>_b.metal` in `outputs` with `<key>_b.metallib` when `stage` is `vs`/`ps`/`cs`
/// and on-device SPIR-V -> AIR translation succeeds; leaves `outputs` untouched on fallback.
/// A hull or domain shader's tessellation facts in the reflection (finish/tess.rs `to_j`): `Err` is the fallback reason when
/// they are missing or the MSL path could not rewrite the shape either (`tess.unsupported`: its source is then SPIRV-Cross's
/// own tessellation stage, which the engine cannot run)
fn tess_refl<'a>(
    stage: &str,
    refl: Option<&'a Value>,
) -> Result<&'a serde_json::Map<String, Value>, String> {
    let Some(t) = refl.and_then(|r| r.get("tess")).and_then(|v| v.as_object()) else {
        return Err(format!("{stage}:no_tess_refl"));
    };
    if t.contains_key("unsupported") {
        return Err(format!("{stage}:msl_unsupported"));
    }
    let slots = |k: &str, n: u64| t.get(k).and_then(|v| v.as_u64()) == Some(n);
    if !slots("cp_slots", u64::from(ibuilder_air::tess::CP_SLOTS))
        || !slots("patch_slots", u64::from(ibuilder_air::tess::PATCH_SLOTS))
    {
        return Err(format!("{stage}:slots"));
    }
    Ok(t)
}

/// The hull (`hs`) or domain (`ds`) SPIR-V lowered to the kernel / vertex function the AIR emitter writes with the
/// engine's tessellation ABI (ibuilder_air::tess, the contract of finish/tess.rs's MSL): the hull's output control point
/// count must be the reflection's `out_cp` (nvn_mtl.m sizes the dispatch by it), the domain takes its subdivision mode
/// `md` from it (the control section's, not the SPIR-V's)
fn tess_lower_for_air(stage: &str, spv: &[u8], refl: Option<&Value>) -> Result<Vec<u8>, String> {
    let t = tess_refl(stage, refl)?;
    if stage == "hs" {
        let (low, facts) = ibuilder_air::tess::lower_hull(spv)?;
        if t.get("out_cp").and_then(|v| v.as_u64()) != Some(u64::from(facts.out_cp)) {
            return Err("hs:out_cp".into());
        }
        Ok(low)
    } else {
        if let Some(mask) = t.get("md_mask").and_then(|v| v.as_u64())
            && (mask & 0xf) != 0xf
        {
            return Err("ds:md_partial".into());
        }
        let Some(md) = t
            .get("md")
            .and_then(|v| v.as_u64())
            .and_then(|m| u32::try_from(m).ok())
        else {
            return Err("ds:md".into());
        };
        ibuilder_air::tess::lower_domain(spv, md)
    }
}

fn try_emit_air_for_shader(
    key: &str,
    stage: &str,
    spv: &[u8],
    vs_pad_locs: &[u32],
    refl: Option<&Value>,
    outputs: &mut [(String, Vec<u8>)],
    side_fallbacks: Option<&mut Vec<String>>,
) -> Result<(), String> {
    try_emit_air_on(
        air_opt::wanted(),
        key,
        stage,
        spv,
        vs_pad_locs,
        refl,
        outputs,
        side_fallbacks,
    )
}

/// `opt`: which families the emitter may take (`air_opt::wanted`)
#[allow(clippy::too_many_arguments)]
fn try_emit_air_on(
    opt: AirOpt,
    key: &str,
    stage: &str,
    spv: &[u8],
    vs_pad_locs: &[u32],
    refl: Option<&Value>,
    outputs: &mut [(String, Vec<u8>)],
    mut side_fallbacks: Option<&mut Vec<String>>,
) -> Result<(), String> {
    if !matches!(stage, "vs" | "ps" | "cs" | "hs" | "ds") {
        return Err(format!("stage:{stage}"));
    }
    let lowered;
    let spv = if matches!(stage, "hs" | "ds") {
        lowered = tess_lower_for_air(stage, spv, refl)?;
        lowered.as_slice()
    } else {
        spv
    };
    let metal_name = format!("{key}_b.metal");
    let Some(idx) = outputs.iter().position(|(n, _)| *n == metal_name) else {
        return Err("no_metal_output".into());
    };
    let metal_bytes = &outputs[idx].1;
    let has_metalwa =
        stage != "vs" && memchr::memmem::find(metal_bytes, b"// dmsh_metalwa:").is_some();
    let emit_ps_early_variant = stage == "ps"
        && refl
            .and_then(|r| r.get("entry_early"))
            .and_then(|v| v.as_str())
            == Some("main0_early");
    let early_fragment_tests = stage == "ps"
        && !emit_ps_early_variant
        && memchr::memmem::find(metal_bytes, b"[[early_fragment_tests]]").is_some();
    // 64-bit atomics on an image (post.rs, atomic.rs): no other text has a texture of `ulong`
    if !opt.wide_atomics && memchr::memmem::find(metal_bytes, b"<ulong, access::").is_some() {
        return Err("opt:wide_atomics".into());
    }
    // a pixel shader with per-vertex inputs (post.rs per_vertex, `dm_pvN_V`): Metal 4's vertex_value, in an AIR 2.8 library, which a system before 26 refuses
    let per_vertex = memchr::memmem::find(metal_bytes, b"vertex_value<").is_some();
    if per_vertex != (stage == "ps" && spv_names_with_prefix(spv, b"dm_pv")) {
        return Err("spv:dm_pv".into());
    }
    let min_major = if per_vertex { 26 } else { 18 };
    let Ok(ArgbufInfo {
        border: enable_border_emu,
        slots: expected_argbuf0_slots,
        layout: argbuf0_layout,
    }) = refl_argbuf_info(refl)
    else {
        return Err("refl:argbuf".into());
    };
    let enable_blend_zero = stage == "ps"
        && refl
            .and_then(|r| r.get("blend_zero"))
            .and_then(|v| v.as_bool())
            == Some(true);
    let emit_vs_geometry_capture = matches!(stage, "vs" | "ds")
        && refl
            .and_then(|r| r.get("entry_geometry_capture"))
            .and_then(|v| v.as_str())
            == Some("main0_gs");
    let vs_layer_from = if stage == "vs"
        && refl
            .and_then(|r| r.get("entry_layer"))
            .and_then(|v| v.as_str())
            == Some("main0_l")
    {
        refl.and_then(|r| r.get("layer_from"))
            .and_then(parse_layer_from)
    } else {
        None
    };
    let emit_vs_discard = stage == "vs"
        && refl
            .and_then(|r| r.get("entry_discard"))
            .and_then(|v| v.as_str())
            == Some("main0_discard");
    let enable_loop_guard = stage == "cs"
        && refl
            .and_then(|r| r.get("loop_sites"))
            .and_then(|v| v.as_array())
            .is_some_and(|a| !a.is_empty());
    let tg_spill = refl
        .and_then(|r| r.get("tg_spill"))
        .and_then(|v| v.as_u64())
        .filter(|_| stage == "cs")
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or(0);
    let enable_zsnap = stage == "ps" && memchr::memmem::find(metal_bytes, b"dm_zsnap").is_some();
    let enable_atomic_fadd = memchr::memmem::find(metal_bytes, b"dm_atomic_add_f32").is_some();
    let discard_late = stage == "ps" && memchr::memmem::find(metal_bytes, b"dm_late").is_some();
    // Metal 4 / AGX discard_unify (#1723 / #4115 / #4513, blend.rs): the translator makes the same change of the shader's flow, and is held to the text's shape
    let discard_unify = if memchr::memmem::find(metal_bytes, b"dm_disc").is_some() {
        let shape = std::str::from_utf8(metal_bytes)
            .ok()
            .and_then(ibuilder_air::discard_shape)
            .filter(|_| stage == "ps");
        Some(shape.ok_or("msl:dm_disc")?)
    } else {
        None
    };
    let opts = ibuilder_air::TranslateOptions {
        platform: ibuilder_air::TargetPlatform::IOS,
        min_major,
        min_minor: 0,
        entry_name: "main0".into(),
        binding_mode: ibuilder_air::BindingMode::ArgumentBuffer,
        emit_vs_depth_variants: matches!(stage, "vs" | "ds"),
        emit_vs_geometry_capture,
        vs_pad_locs: if stage == "vs" {
            vs_pad_locs.to_vec()
        } else {
            Vec::new()
        },
        enable_border_emu,
        enable_blend_zero,
        expected_argbuf0_slots,
        argbuf0_layout: argbuf0_layout.clone(),
        rewrite_vp_base_instance: stage == "vs",
        early_fragment_tests,
        emit_ps_early_variant,
        enable_metalwa: has_metalwa,
        vs_layer_from,
        emit_vs_discard,
        enable_loop_guard,
        tg_spill,
        enable_zsnap,
        enable_atomic_fadd,
        discard_late,
        discard_unify: discard_unify.clone(),
        per_vertex,
        typed_entry: None,
        flip_vert_y: false,
        fixup_clipspace: false,
        use_opname_for_user_attr: false,
    };
    if let (true, Some(why)) = (per_vertex, opt.vertex_value) {
        // `_b` keeps its text; `_bpv` is a library of iOS 18 as any other
        if let Some(r) = refl {
            try_emit_air_bpv(key, spv, r, opts, outputs, side_fallbacks);
        }
        return Err(why.into());
    }
    match ibuilder_air::translate_spirv(spv, &opts) {
        Ok(metallib) => {
            outputs[idx] = (format!("{key}_b.metallib"), metallib);
            if stage == "vs"
                && let Some(r) = refl
            {
                try_emit_air_vs_side(
                    key,
                    spv,
                    vs_pad_locs,
                    r,
                    enable_border_emu,
                    has_metalwa,
                    enable_atomic_fadd,
                    expected_argbuf0_slots,
                    argbuf0_layout.as_deref(),
                    outputs,
                    side_fallbacks.as_deref_mut(),
                );
                let bp_name = format!("{key}_bp.metal");
                if outputs.iter().any(|(n, _)| *n == bp_name)
                    && let Some(sf) = side_fallbacks.as_deref_mut()
                {
                    sf.push("side_bp".into());
                }
                let bd_name = format!("{key}_bd.metal");
                if outputs.iter().any(|(n, _)| *n == bd_name)
                    && let Some(sf) = side_fallbacks.as_deref_mut()
                {
                    sf.push("side_bd".into());
                }
            }
            if stage == "ps"
                && let Some(r) = refl
            {
                try_emit_air_ps_side(
                    key,
                    spv,
                    r,
                    enable_border_emu,
                    enable_blend_zero,
                    has_metalwa,
                    enable_zsnap,
                    enable_atomic_fadd,
                    discard_late,
                    discard_unify.as_deref(),
                    per_vertex,
                    expected_argbuf0_slots,
                    argbuf0_layout.as_deref(),
                    outputs,
                    side_fallbacks.as_deref_mut(),
                );
                if per_vertex {
                    try_emit_air_bpv(key, spv, r, opts, outputs, side_fallbacks);
                }
            }
            Ok(())
        }
        Err(e) => Err(bucket_air_err(&e.to_string())),
    }
}

/// `<key>_bpv`, the pixel shader with per-vertex inputs as a GPU before Apple10 draws it: the same module with its flat inputs (a mesh function gives them), so `opts` without
/// `per_vertex`, and `main0_u` in the same library.
fn try_emit_air_bpv(
    key: &str,
    spv: &[u8],
    refl: &Value,
    opts: ibuilder_air::TranslateOptions,
    outputs: &mut [(String, Vec<u8>)],
    side_fallbacks: Option<&mut Vec<String>>,
) {
    let name = format!("{key}_bpv.metal");
    let Some(idx) = outputs.iter().position(|(n, _)| *n == name) else {
        return;
    };
    let text = &outputs[idx].1;
    let flag = |k: &str| refl.get(k).and_then(|v| v.as_bool()) == Some(true);
    let typed_entry =
        memchr::memmem::find(text, b" main0_u(")
            .is_some()
            .then(|| ibuilder_air::TypedEntry {
                alpha: flag("entry_u_alpha"),
                logic: flag("entry_u_logic"),
                dual: flag("entry_u_dual"),
                depth: flag("entry_u_depth"),
                early: msl_entry_is_early(text, "main0_u"),
            });
    let opts = ibuilder_air::TranslateOptions {
        min_major: 18,
        per_vertex: false,
        typed_entry,
        ..opts
    };
    match ibuilder_air::translate_spirv(spv, &opts) {
        Ok(metallib) => outputs[idx] = (format!("{key}_bpv.metallib"), metallib),
        Err(e) => {
            if let Some(sf) = side_fallbacks {
                sf.push(format!("side_bpv:{}", bucket_air_err(&e)));
            }
        }
    }
}

#[allow(clippy::too_many_arguments)] // the shader's per-library options, as try_emit_air_for_shader resolved them
fn try_emit_air_vs_side(
    key: &str,
    spv: &[u8],
    vs_pad_locs: &[u32],
    refl: &Value,
    enable_border_emu: bool,
    enable_metalwa: bool,
    enable_atomic_fadd: bool,
    expected_argbuf0_slots: Option<u32>,
    argbuf0_layout: Option<&[ibuilder_air::ArgSlot]>,
    outputs: &mut [(String, Vec<u8>)],
    side_fallbacks: Option<&mut Vec<String>>,
) {
    let bv_name = format!("{key}_bv.metal");
    let Some(bv_idx) = outputs.iter().position(|(n, _)| *n == bv_name) else {
        return;
    };
    let record = |reason: String| {
        if let Some(sf) = side_fallbacks {
            sf.push(reason);
        }
    };
    let Some(vin) = refl.get("vin") else {
        record("side_bv:no_vin".into());
        return;
    };
    let Some(shadow_arr) = vin.get("shadow").and_then(|v| v.as_array()) else {
        record("side_bv:no_shadow".into());
        return;
    };
    let mut shadows = Vec::with_capacity(shadow_arr.len());
    for item in shadow_arr {
        let (Some(loc), Some(fslot)) = (
            item.get("location").and_then(|v| v.as_u64()),
            item.get("float").and_then(|v| v.as_u64()),
        ) else {
            record("side_bv:bad_shadow".into());
            return;
        };
        let (other_slot, other_is_sint) = if let Some(s) = item.get("sint").and_then(|v| v.as_u64())
        {
            (Some(s as u32), true)
        } else if let Some(u) = item.get("uint").and_then(|v| v.as_u64()) {
            (Some(u as u32), false)
        } else {
            (None, false)
        };
        shadows.push(ibuilder_air::VsShadowRule {
            location: loc as u32,
            float_slot: fslot as u32,
            other_slot,
            other_is_sint,
        });
    }
    if shadows.is_empty() {
        record("side_bv:empty_shadow".into());
        return;
    }
    let entry_name = vin
        .get("entry")
        .and_then(|v| v.as_str())
        .unwrap_or("main0")
        .to_string();
    let entry_z_name = vin
        .get("entry_z")
        .and_then(|v| v.as_str())
        .unwrap_or("main0_z")
        .to_string();
    let bv_opts = ibuilder_air::VsBvOptions {
        platform: ibuilder_air::TargetPlatform::IOS,
        min_major: 18,
        min_minor: 0,
        entry_name,
        entry_z_name,
        enable_border_emu,
        expected_argbuf0_slots,
        argbuf0_layout: argbuf0_layout.map(<[_]>::to_vec),
        vs_pad_locs: vs_pad_locs.to_vec(),
        shadows,
        rewrite_vp_base_instance: true,
        enable_metalwa,
        enable_atomic_fadd,
    };
    match ibuilder_air::translate_vs_bv(spv, &bv_opts) {
        Ok(metallib) => outputs[bv_idx] = (format!("{key}_bv.metallib"), metallib),
        Err(e) => record(format!("side_bv:{}", bucket_air_err(&e.to_string()))),
    }
}

/// Whether the fragment function `name` of the Metal source `msl` runs its depth tests first (`[[early_fragment_tests]]` before its declaration). A side library's entry points
/// take it from `main0` or leave it out (`main0_a`, a `main0_u` with an alpha test), so each one's own text says it
fn msl_entry_is_early(msl: &[u8], name: &str) -> bool {
    let call = format!(" {name}(");
    memchr::memmem::find_iter(msl, call.as_bytes()).any(|at| {
        let start = memchr::memrchr(b'\n', &msl[..at]).map_or(0, |n| n + 1);
        let head = &msl[start..at];
        memchr::memmem::find(head, b"fragment ").is_some()
            && memchr::memmem::find(head, b"[[early_fragment_tests]]").is_some()
    })
}

#[allow(clippy::too_many_arguments)] // the shader's per-library options, as try_emit_air_for_shader resolved them
fn try_emit_air_ps_side(
    key: &str,
    spv: &[u8],
    refl: &Value,
    enable_border_emu: bool,
    enable_blend_zero: bool,
    enable_metalwa: bool,
    enable_zsnap: bool,
    enable_atomic_fadd: bool,
    discard_late: bool,
    discard_unify: Option<&str>,
    per_vertex: bool,
    expected_argbuf0_slots: Option<u32>,
    argbuf0_layout: Option<&[ibuilder_air::ArgSlot]>,
    outputs: &mut [(String, Vec<u8>)],
    mut side_fallbacks: Option<&mut Vec<String>>,
) {
    let bx_name = format!("{key}_bx.metal");
    if let Some(bx_idx) = outputs.iter().position(|(n, _)| *n == bx_name) {
        let has_entry = |field: &str, name: &str| {
            refl.get(field)
                .and_then(|v| v.get("entries"))
                .and_then(|v| v.as_array())
                .is_some_and(|a| a.iter().any(|e| e.as_str() == Some(name)))
        };
        let emit_alpha = has_entry("alpha", "main0_a");
        let emit_logic = has_entry("logic", "main0_l");
        let emit_typed = refl.get("entry_u").and_then(|v| v.as_str()) == Some("main0_u")
            && refl.get("entry_u_side").and_then(|v| v.as_bool()) == Some(true);
        let typed_depth = refl.get("entry_u_depth").and_then(|v| v.as_bool()) == Some(true);
        if emit_alpha || emit_logic || emit_typed {
            let bx_opts = ibuilder_air::PsBxOptions {
                platform: ibuilder_air::TargetPlatform::IOS,
                min_major: if per_vertex { 26 } else { 18 },
                min_minor: 0,
                enable_border_emu,
                enable_blend_zero,
                expected_argbuf0_slots,
                argbuf0_layout: argbuf0_layout.map(<[_]>::to_vec),
                emit_alpha,
                emit_logic,
                emit_typed,
                typed_alpha: refl.get("entry_u_alpha").and_then(|v| v.as_bool()) == Some(true),
                typed_logic: refl.get("entry_u_logic").and_then(|v| v.as_bool()) == Some(true),
                typed_dual: refl.get("entry_u_dual").and_then(|v| v.as_bool()) == Some(true),
                typed_depth,
                enable_metalwa,
                enable_zsnap,
                enable_atomic_fadd,
                discard_late,
                discard_unify: discard_unify.map(str::to_string),
                per_vertex,
                early_logic: msl_entry_is_early(&outputs[bx_idx].1, "main0_l"),
                early_typed: msl_entry_is_early(&outputs[bx_idx].1, "main0_u"),
            };
            match ibuilder_air::translate_ps_bx(spv, &bx_opts) {
                Ok(metallib) => outputs[bx_idx] = (format!("{key}_bx.metallib"), metallib),
                Err(e) => {
                    if let Some(sf) = side_fallbacks.as_deref_mut() {
                        sf.push(format!("side_bx:{}", bucket_air_err(&e.to_string())));
                    }
                }
            }
        } else if let Some(sf) = side_fallbacks.as_deref_mut() {
            sf.push("side_bx:no_entries".into());
        }
    }

    let bf_name = format!("{key}_bf.metal");
    if let Some(bf_idx) = outputs.iter().position(|(n, _)| *n == bf_name)
        && let Some(fetch) = refl.get("fetch")
    {
        let mut reg_to_names: HashMap<i64, Vec<String>> = HashMap::new();
        if let Some(bindings) = refl.get("bindings").and_then(|v| v.as_array()) {
            for b in bindings {
                if b.get("kind").and_then(|v| v.as_str()) == Some("tex")
                    && let (Some(reg), Some(nm)) = (
                        b.get("reg").and_then(|v| v.as_i64()),
                        b.get("msl_name").and_then(|v| v.as_str()),
                    )
                    && !nm.is_empty()
                {
                    let list = reg_to_names.entry(reg).or_default();
                    if !list.iter().any(|s| s == nm) {
                        list.push(nm.to_string());
                    }
                }
            }
        }
        let mut calls = Vec::new();
        let mut calls_ok = true;
        if let Some(arr) = fetch.get("calls").and_then(|v| v.as_array()) {
            for c in arr {
                let (Some(fc), Some(reg)) = (
                    c.get("fc").and_then(|v| v.as_u64()),
                    c.get("tex_reg").and_then(|v| v.as_i64()),
                ) else {
                    calls_ok = false;
                    break;
                };
                let Some(tex_names) = reg_to_names.get(&reg) else {
                    calls_ok = false;
                    break;
                };
                let tex_name = tex_names.join(",");
                let kind = if let Some(locn) = c.get("varying_locn").and_then(|v| v.as_u64()) {
                    if c.get("proj").and_then(|v| v.as_i64()) == Some(1) {
                        ibuilder_air::FetchCallKind::Proj { locn: locn as u32 }
                    } else {
                        ibuilder_air::FetchCallKind::Varying { locn: locn as u32 }
                    }
                } else if let Some(fp) = c.get("frag_pos").and_then(|v| v.as_array())
                    && fp.len() == 2
                    && let (Some(a), Some(b)) = (fp[0].as_array(), fp[1].as_array())
                    && a.len() == 3
                    && b.len() == 3
                {
                    ibuilder_air::FetchCallKind::FragPos([
                        a[0].as_i64().unwrap_or(0) as i32,
                        a[1].as_i64().unwrap_or(0) as i32,
                        a[2].as_i64().unwrap_or(0) as i32,
                        b[0].as_i64().unwrap_or(0) as i32,
                        b[1].as_i64().unwrap_or(0) as i32,
                        b[2].as_i64().unwrap_or(0) as i32,
                    ])
                } else if c.get("tiled").and_then(|v| v.as_i64()) == Some(1) {
                    ibuilder_air::FetchCallKind::Tiled
                } else {
                    calls_ok = false;
                    break;
                };
                calls.push(ibuilder_air::FetchCall {
                    fc: fc as u32,
                    tex_name: tex_name.clone(),
                    kind,
                });
            }
        }
        let fo_colors: Vec<u32> = fetch
            .get("outputs")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|o| o.get("color").and_then(|v| v.as_u64()).map(|c| c as u32))
                    .collect()
            })
            .unwrap_or_default();
        if calls_ok && !fo_colors.is_empty() {
            let bf_opts = ibuilder_air::PsBfOptions {
                platform: ibuilder_air::TargetPlatform::IOS,
                min_major: if per_vertex { 26 } else { 18 },
                min_minor: 0,
                enable_border_emu,
                enable_blend_zero,
                expected_argbuf0_slots,
                argbuf0_layout: argbuf0_layout.map(<[_]>::to_vec),
                calls,
                fo_colors,
                enable_metalwa,
                enable_zsnap,
                enable_atomic_fadd,
                discard_late,
                discard_unify: discard_unify.map(str::to_string),
                per_vertex,
                early_fragment_tests: msl_entry_is_early(&outputs[bf_idx].1, "main0_f"),
            };
            match ibuilder_air::translate_ps_bf(spv, &bf_opts) {
                Ok(metallib) => outputs[bf_idx] = (format!("{key}_bf.metallib"), metallib),
                Err(e) => {
                    if let Some(sf) = side_fallbacks.as_deref_mut() {
                        sf.push(format!("side_bf:{}", bucket_air_err(&e.to_string())));
                    }
                }
            }
        } else if let Some(sf) = side_fallbacks {
            sf.push(if !calls_ok {
                "side_bf:bad_calls".into()
            } else {
                "side_bf:no_colors".into()
            });
        }
    }
}

#[cfg(test)]
mod air_fallback_report_tests {
    use super::*;

    #[test]
    fn the_report_lists_every_reason_with_an_example() {
        let core = vec![
            ("stage:gs".to_string(), 10, "00ab".to_string()),
            ("mesh_vs".to_string(), 1, "01cd".to_string()),
        ];
        let side = vec![(
            "side_bf:air:tiled\tfetch".to_string(),
            70,
            "02ef".to_string(),
        )];
        let t = air_fallback_tsv(&core, &side, 120, 30);
        let lines: Vec<&str> = t.lines().collect();
        assert_eq!(lines[0], "# air_fallback v1");
        assert!(lines.contains(&"# translated\t120") && lines.contains(&"# from_cache\t30"));
        assert!(lines.contains(&"core\tstage:gs\t10\t00ab"));
        assert!(lines.contains(&"core\tmesh_vs\t1\t01cd"));
        // a tab in a reason never shifts the columns
        assert!(lines.contains(&"side\tside_bf:air:tiled fetch\t70\t02ef"));
        assert_eq!(
            AIR_FALLBACK_TSV,
            ibuilder_pipeline::shaders::AIR_FALLBACK_TSV
        );
    }

    #[test]
    fn the_example_is_the_smallest_key_whatever_the_order() {
        let m = Mutex::new(HashMap::new());
        for k in ["0c", "0a", "0b"] {
            tally_reason(&m, k, "r".into());
        }
        assert_eq!(
            sorted_reasons(&m),
            vec![("r".to_string(), 3, "0a".to_string())]
        );
    }

    #[test]
    fn count_air_outputs_counts_metallib_variants_and_fallbacks() {
        let a = vec![
            ("0001_b.metallib".to_string(), 0, 10),
            ("0001_bx.metallib".to_string(), 10, 10),
            ("0001_b.json".to_string(), 20, 5),
        ];
        let b = vec![
            ("0002_b.metallib".to_string(), 0, 10),
            ("0002_bf.metallib".to_string(), 10, 10),
            ("0002_bv.metallib".to_string(), 20, 10),
        ];
        let c = vec![
            ("0003_b.metal".to_string(), 0, 10),
            ("0003_b.json".to_string(), 10, 5),
        ];
        let counts = count_air_outputs([a.as_slice(), b.as_slice(), c.as_slice()]);
        assert_eq!(
            counts,
            AirOutputCounts {
                emitted: 2,
                fallback: 1,
                bx: 1,
                bf: 1,
                bv: 1,
            }
        );
        assert_eq!(counts.emitted + counts.fallback, 3);
    }
}

#[cfg(test)]
mod order_tests {
    use super::*;

    fn keys(n: usize) -> Vec<String> {
        (0..n).map(|i| format!("{i:016x}")).collect()
    }

    /// the order the workers start the shaders without pairs in, then what is released
    fn ready_order(s: &Sched) -> Vec<usize> {
        s.m.lock().unwrap().ready.iter().copied().collect()
    }

    #[test]
    fn one_class_keeps_the_order_the_build_always_had() {
        // 0..6; shader 4 is paired with 1 and 3 (pixel shaders it waits for): they are first, then the others, in the order of `misses`
        let m = keys(6);
        let mut pairs: HashMap<String, BTreeSet<String>> = HashMap::new();
        pairs.insert(
            m[4].clone(),
            [m[1].clone(), m[3].clone()].into_iter().collect(),
        );
        let s = Sched::new(&m, &pairs, 2, 4, &[0; 6]);
        assert_eq!(ready_order(&s), vec![1, 3, 0, 2, 5]);
        assert!(s.m.lock().unwrap().released.is_empty());
    }

    #[test]
    fn the_games_own_shaders_come_first_and_a_pixel_shader_follows_the_vertex_shader_that_waits_for_it()
     {
        // classes: 0 = in shader_seen.tsv, 1 = in the manifest, 2 = nothing names it. Shader 5 (class 0) is paired with 2 (class 2): shader 2 is taken with the class-0 ones
        let m = keys(7);
        let classes = [2u8, 1, 2, 0, 2, 0, 1];
        let mut pairs: HashMap<String, BTreeSet<String>> = HashMap::new();
        pairs.insert(m[5].clone(), [m[2].clone()].into_iter().collect());
        let s = Sched::new(&m, &pairs, 2, 4, &classes);
        // class 0: the partner 2 first (a vertex shader waits for it), then 3; class 1: 1, 6; class 2: 0, 4
        assert_eq!(ready_order(&s), vec![2, 3, 1, 6, 0, 4]);
        // shader 5 is released when 2 is done, ahead of everything still waiting in the queue
        s.done(2);
        assert_eq!(
            s.m.lock()
                .unwrap()
                .released
                .iter()
                .copied()
                .collect::<Vec<_>>(),
            vec![5]
        );
    }

    #[test]
    fn the_marks_say_when_a_class_is_finished_and_only_when_there_are_several() {
        use std::sync::Mutex;
        let m = keys(4);
        let lines = Mutex::new(Vec::<String>::new());
        let log = |l: &str| lines.lock().unwrap().push(l.to_string());
        let marks = Marks::new(&m, &[0, 0, 1, 2]);
        for k in &m {
            marks.finished(k, &log);
        }
        let got = lines.lock().unwrap().clone();
        assert_eq!(got.len(), 2, "{got:?}");
        assert!(
            got[0].contains("shader_seen.tsv are all finished: 2 of 4 shaders (50%)"),
            "{got:?}"
        );
        assert!(
            got[1].contains("pso_manifest.tsv are all finished: 3 of 4"),
            "{got:?}"
        );
        // one class only: no line
        let lines2 = Mutex::new(Vec::<String>::new());
        let log2 = |l: &str| lines2.lock().unwrap().push(l.to_string());
        let one = Marks::new(&m, &[0; 4]);
        for k in &m {
            one.finished(k, &log2);
        }
        assert!(lines2.lock().unwrap().is_empty());
    }

    #[test]
    fn air_emit_replaces_metal_with_metallib_and_falls_back_cleanly() {
        let ins = |op: u16, ops: &[u32]| -> Vec<u32> {
            let mut v = vec![((ops.len() as u32 + 1) << 16) | (op as u32)];
            v.extend_from_slice(ops);
            v
        };
        let mut w = vec![0x0723_0203u32, 0x0001_0000, 0, 16, 0];
        w.extend(ins(17, &[1])); // Capability Shader
        w.extend(ins(14, &[0, 1])); // MemoryModel Logical GLSL450
        // OpEntryPoint GLCompute(5) id=2 "main"
        w.extend(ins(15, &[5, 2, 0x6E69_616D, 0]));
        w.extend(ins(16, &[2, 17, 1, 1, 1])); // LocalSize 1,1,1
        w.extend(ins(19, &[10])); // void
        w.extend(ins(33, &[11, 10])); // fn void()
        w.extend(ins(54, &[10, 2, 0, 11])); // OpFunction
        w.extend(ins(248, &[12])); // OpLabel
        w.extend(ins(253, &[])); // OpReturn
        w.extend(ins(56, &[])); // OpFunctionEnd
        let spv: Vec<u8> = w.iter().flat_map(|x| x.to_le_bytes()).collect();

        let mut outs = vec![
            ("abcd_b.metal".into(), b"kernel void main0() {}".to_vec()),
            ("abcd_b.json".into(), b"{}".to_vec()),
        ];
        assert!(try_emit_air_for_shader("abcd", "cs", &spv, &[], None, &mut outs, None,).is_ok());
        assert_eq!(outs[0].0, "abcd_b.metallib");
        assert!(outs[0].1.starts_with(b"MTLB"));
        assert_eq!(outs[1].0, "abcd_b.json");

        // Mismatched argbuf0 slot count in refl falls back cleanly (prevents nvn_mtl.m MDIE)
        let mut mismatch_outs = vec![("mm01_b.metal".into(), b"// fallback".to_vec())];
        let mismatch_refl = serde_json::json!({
            "bindings": [{"arg_id": 0, "msl_name": "extra"}]
        });
        assert!(
            try_emit_air_for_shader(
                "mm01",
                "cs",
                &spv,
                &[],
                Some(&mismatch_refl),
                &mut mismatch_outs,
                None,
            )
            .is_err()
        );
        assert_eq!(mismatch_outs[0].0, "mm01_b.metal");

        // Unsupported stage ("gs") or invalid SPIR-V falls back cleanly to .metal
        let mut gs_outs = vec![("ef01_b.metal".into(), b"// gs".to_vec())];
        assert!(
            try_emit_air_for_shader("ef01", "gs", &spv, &[], None, &mut gs_outs, None,).is_err()
        );
        assert_eq!(gs_outs[0].0, "ef01_b.metal");

        let mut bad_outs = vec![("bad1_b.metal".into(), b"// fallback".to_vec())];
        assert!(
            try_emit_air_for_shader("bad1", "ps", &[1, 2, 3], &[], None, &mut bad_outs, None,)
                .is_err()
        );
        assert_eq!(bad_outs[0].0, "bad1_b.metal");

        use serde_json::json;
        let mesh_vs: HashSet<String> = ["vs_mesh".to_string()].into_iter().collect();
        assert!(is_air_eligible(
            "ok_vs",
            &json!({"stage": "vs"}),
            None,
            None,
            &mesh_vs
        ));
        assert!(is_air_eligible(
            "vs_mesh",
            &json!({"stage": "vs"}),
            None,
            None,
            &mesh_vs
        ));
        assert!(!is_air_eligible(
            "vs_int",
            &json!({"stage": "vs", "int_inputs": [0]}),
            None,
            None,
            &mesh_vs
        ));
        assert!(is_air_eligible(
            "vs_gs",
            &json!({"stage": "vs"}),
            Some(&json!({"entry_geometry_capture": "main0_gs"})),
            None,
            &mesh_vs
        ));
        assert!(!is_air_eligible(
            "vs_vmask",
            &json!({"stage": "vs"}),
            Some(&json!({"viewport_mask": true})),
            None,
            &mesh_vs
        ));
        assert!(is_air_eligible(
            "vs_layer_full",
            &json!({"stage": "vs"}),
            Some(
                &json!({"entry_layer": "main0_l", "entry_layer_z": "main0_lz", "layer_from": {"loc": 1, "comp": "x"}})
            ),
            None,
            &mesh_vs
        ));
        assert!(!is_air_eligible(
            "vs_layer_z_only",
            &json!({"stage": "vs"}),
            Some(&json!({"entry_layer_z": "main0_lz"})),
            None,
            &mesh_vs
        ));
        assert!(!is_air_eligible(
            "ms_obj",
            &json!({"stage": "cs"}),
            Some(&json!({"entry_object": "main0_o"})),
            None,
            &mesh_vs
        ));
        assert!(!is_air_eligible(
            "vs_tf_job",
            &json!({"stage": "vs", "has_tf": true}),
            None,
            None,
            &mesh_vs
        ));
        assert!(!is_air_eligible(
            "cs_mesh",
            &json!({"stage": "cs", "mesh_stage": {"kind": "task"}}),
            None,
            None,
            &mesh_vs
        ));
        assert!(is_air_eligible(
            "vs_disc",
            &json!({"stage": "vs"}),
            Some(&json!({"entry_discard": "main0_discard"})),
            None,
            &mesh_vs
        ));
        assert!(!is_air_eligible(
            "ps_disc",
            &json!({"stage": "ps"}),
            Some(&json!({"entry_discard": "main0_discard"})),
            None,
            &mesh_vs
        ));
        assert!(!is_air_eligible(
            "vs_tf_refl",
            &json!({"stage": "vs"}),
            Some(&json!({"entry_tf": "main0_tf"})),
            None,
            &mesh_vs
        ));
        assert!(!is_air_eligible(
            "ps_dual",
            &json!({"stage": "ps"}),
            Some(&json!({"entry_d": "main0_d"})),
            None,
            &mesh_vs
        ));
        assert!(!is_air_eligible(
            "ps_inline_u",
            &json!({"stage": "ps"}),
            Some(&json!({"entry_u": "main0_u", "entry_u_side": false})),
            None,
            &mesh_vs
        ));
        // Side-library entry_u + blend_zero are supported by AIR
        assert!(is_air_eligible(
            "ps_side_u_bz",
            &json!({"stage": "ps"}),
            Some(&json!({"entry_u": "main0_u", "entry_u_side": true, "blend_zero": true})),
            None,
            &mesh_vs
        ));
        // tg_spill is an option of the AIR path, for a compute shader and a count the option holds
        for (stage, n, ok) in [
            ("cs", json!(33792), true),
            ("ps", json!(33792), false),
            ("cs", json!(1u64 << 32), false),
            ("cs", json!("33792"), false),
        ] {
            assert_eq!(
                is_air_eligible(
                    "cs_spill",
                    &json!({"stage": stage}),
                    Some(&json!({"tg_spill": n})),
                    None,
                    &mesh_vs
                ),
                ok,
                "{stage} {n}"
            );
        }
        assert!(is_air_eligible(
            "ps_pool",
            &json!({"stage": "ps"}),
            None,
            Some(b"texture2d<float> spvPool_0;"),
            &mesh_vs
        ));
        assert!(is_air_eligible(
            "ps_tbuf_pool",
            &json!({"stage": "ps"}),
            None,
            Some(b"dm_buffer_read(p, 0, c)"),
            &mesh_vs
        ));
        assert!(!is_air_eligible(
            "ps_row_pool",
            &json!({"stage": "ps"}),
            None,
            Some(b"dm_pool_read_1d(p, 0, xy, 0)"),
            &mesh_vs
        ));
        assert!(is_air_eligible(
            "vs_base_inst",
            &json!({"stage": "vs"}),
            None,
            Some(b"uint gl_BaseInstance [[base_instance]]"),
            &mesh_vs
        ));
        assert!(is_air_eligible(
            "ps_wa",
            &json!({"stage": "ps"}),
            None,
            Some(b"// dmsh_metalwa: kk3"),
            &mesh_vs
        ));
        assert!(is_air_eligible(
            "ps_wa_fc",
            &json!({"stage": "ps"}),
            None,
            Some(b"constant bool dm_mwa3_fc [[function_constant(220)]];"),
            &mesh_vs
        ));
        assert!(is_air_eligible(
            "ps_zsnap",
            &json!({"stage": "ps"}),
            None,
            Some(b"out.z = dm_zsnap(z, d, zw);"),
            &mesh_vs
        ));
        for (name, stage, pat) in [
            (
                "cs_tg_fence",
                "cs",
                b"// dmsh_tg_fence\natomic_thread_fence(mem_flags::mem_device | mem_flags::mem_threadgroup);" as &[u8],
            ),
            (
                "cs_max_threads",
                "cs",
                b"[[max_total_threads_per_threadgroup(512)]] kernel void main0() {}",
            ),
            (
                "ps_early",
                "ps",
                b"[[early_fragment_tests]] fragment float4 main0() {}",
            ),
        ] {
            assert!(
                is_air_eligible(name, &json!({"stage": stage}), None, Some(pat), &mesh_vs),
                "{name} is now AIR eligible"
            );
        }
        assert!(is_air_eligible(
            "cs_fadd",
            &json!({"stage": "cs"}),
            None,
            Some(b"dm_atomic_add_f32(p, 1.0f);"),
            &mesh_vs
        ));
        assert!(
            !is_air_eligible(
                "cs_hmma",
                &json!({"stage": "cs"}),
                None,
                Some(b"// dmsh_hmma16816_f16\nsimdgroup_multiply_accumulate(d, a, b, c);"),
                &mesh_vs,
            ),
            "cs_hmma must stay on MSL"
        );
        assert!(is_air_eligible(
            "cs_shstore",
            &json!({"stage": "cs"}),
            None,
            Some(b"// dmsh_shared_store\ndm_ushort_alias(p, 0);"),
            &mesh_vs
        ));
        assert!(is_air_eligible(
            "ps_uword",
            &json!({"stage": "ps"}),
            None,
            Some(b"uint w = dm_uword(p);"),
            &mesh_vs
        ));
        assert!(is_air_eligible(
            "ps_buf_width",
            &json!({"stage": "ps"}),
            None,
            Some(b"uint w = dm_buffer_width(b);"),
            &mesh_vs
        ));
        assert!(!is_air_eligible(
            "ps_pool_read_1d",
            &json!({"stage": "ps"}),
            None,
            Some(b"float4 v = dm_pool_read_1d(p, 0, 0);"),
            &mesh_vs
        ));
    }

    #[test]
    fn air_emit_prefers_final_spv_for_bv_in_mem_mode() {
        use serde_json::json;
        let spv_bytes =
            |words: &[u32]| -> Vec<u8> { words.iter().flat_map(|w| w.to_le_bytes()).collect() };
        let ins = |op: u16, ops: &[u32]| -> Vec<u32> {
            let mut v = Vec::with_capacity(1 + ops.len());
            v.push((((1 + ops.len()) as u32) << 16) | u32::from(op));
            v.extend_from_slice(ops);
            v
        };
        // Minimal VS SPIR-V with uint4 input at location 0 -> bitcast -> gl_Position
        let mut w = vec![0x0723_0203u32, 0x0001_0000, 0, 30, 0];
        w.extend(ins(17, &[1])); // Shader
        w.extend(ins(14, &[0, 1])); // Logical GLSL450
        w.extend(ins(15, &[0, 2, 0x6E69_616D, 0, 3, 4])); // EntryPoint Vertex "main"
        w.extend(ins(71, &[3, 30, 0])); // locn0
        w.extend(ins(71, &[4, 11, 0])); // BuiltIn Position
        w.extend(ins(19, &[10])); // void
        w.extend(ins(33, &[11, 10])); // fn()
        w.extend(ins(21, &[12, 32, 0])); // u32
        w.extend(ins(23, &[13, 12, 4])); // uint4
        w.extend(ins(22, &[14, 32])); // f32
        w.extend(ins(23, &[15, 14, 4])); // float4
        w.extend(ins(32, &[16, 1, 13])); // ptr Input uint4
        w.extend(ins(32, &[17, 3, 15])); // ptr Output float4
        w.extend(ins(59, &[16, 3, 1])); // in_u4
        w.extend(ins(59, &[17, 4, 3])); // out pos
        w.extend(ins(54, &[10, 2, 0, 11])); // fn
        w.extend(ins(248, &[20])); // label
        w.extend(ins(61, &[13, 21, 3])); // load in_u4
        w.extend(ins(124, &[15, 22, 21])); // bitcast -> float4
        w.extend(ins(62, &[4, 22])); // store pos
        w.extend(ins(253, &[])); // ret
        w.extend(ins(56, &[])); // fn end
        let final_spv = spv_bytes(&w);

        let refl = json!({
            "stage": "vs",
            "vin": {
                "entry": "main0",
                "entry_z": "main0_z",
                "shadow": [{"location": 0, "float": 16, "sint": 17}]
            }
        });
        let mut outs = vec![
            ("1234_b.metal".into(), b"// vs".to_vec()),
            ("1234_bv.metal".into(), b"// bv".to_vec()),
            ("1234_b.json".into(), b"{}".to_vec()),
        ];
        // Calling try_emit_air_for_shader with final_spv emits both _b.metallib and _bv.metallib
        assert!(
            try_emit_air_for_shader("1234", "vs", &final_spv, &[], Some(&refl), &mut outs, None,)
                .is_ok()
        );
        assert_eq!(outs[0].0, "1234_b.metallib");
        assert_eq!(outs[1].0, "1234_bv.metallib");
        assert!(outs[1].1.starts_with(b"MTLB"));

        // Verify Finished.final_spv selection logic: invalid stale 1st-pass mem_spv is bypassed when final_spv is Some
        let mut f = Finished {
            status: "ok".into(),
            refl: Some(refl.clone()),
            outputs: vec![
                ("1234_b.metal".into(), b"// vs".to_vec()),
                ("1234_bv.metal".into(), b"// bv".to_vec()),
            ],
            final_spv: Some(final_spv),
            ..Default::default()
        };
        let stale_mem_spv: &[u8] = &[0xDE, 0xAD, 0xBE, 0xEF];
        let chosen = f.final_spv.as_deref().unwrap_or(stale_mem_spv);
        assert!(
            try_emit_air_for_shader(
                "1234",
                "vs",
                chosen,
                &[],
                f.refl.as_ref(),
                &mut f.outputs,
                None,
            )
            .is_ok()
        );
        assert_eq!(f.outputs[0].0, "1234_b.metallib");
        assert_eq!(f.outputs[1].0, "1234_bv.metallib");
    }

    #[test]
    fn air_argbuf0_layout_comes_from_the_reflection() {
        use serde_json::json;
        // the binding's own `n` (the offset table's length) is not a slot count; an array's msl_type is
        let refl = json!({"bindings": [
            {"msl_name": "fp_t0", "msl_type": "texture2d<float>", "arg_id": 0},
            {"msl_name": "fp_t0Smplr", "msl_type": "sampler", "arg_id": 1},
            {"msl_name": "fp_c26", "msl_type": "constant fp_c26_t*", "arg_id": 2, "n": 8},
            {"msl_name": "fp_t2d_cb14_0", "msl_type": "array<texture2d<float>, 32>", "arg_id": 3},
            {"msl_name": "dm_border", "msl_type": "constant dm_border_t*", "arg_id": 35}
        ]});
        let info = refl_argbuf_info(Some(&refl)).unwrap();
        assert!(info.border);
        assert_eq!(info.slots, Some(36));
        let layout = info.layout.unwrap();
        assert_eq!(layout.len(), 5);
        assert_eq!(
            layout[2],
            ibuilder_air::ArgSlot {
                name: "fp_c26".into(),
                arg_id: 2,
                n: 0
            }
        );
        assert_eq!(layout[3].n, 32);
        assert_eq!(msl_array_len("array<sampler, 4>"), 4);
        assert_eq!(msl_array_len("array<array<float, 2>, 3>"), 3);
        assert_eq!(msl_array_len("constant float4*"), 0);
        // no reflection: no layout and no count; no bindings: an empty argument buffer
        assert_eq!(refl_argbuf_info(None).unwrap(), ArgbufInfo::default());
        let empty = refl_argbuf_info(Some(&json!({}))).unwrap();
        assert_eq!((empty.slots, empty.layout), (Some(0), Some(vec![])));
        // a binding the emitter cannot place keeps the MSL
        assert!(refl_argbuf_info(Some(&json!({"bindings": [{"arg_id": 0}]}))).is_err());
        assert!(refl_argbuf_info(Some(&json!({"bindings": [{"msl_name": "x"}]}))).is_err());
        assert!(refl_argbuf_info(Some(&json!({"bindings": {}}))).is_err());

        // ibuilder-air's repro: cp_t0 (binding 2) is declared before cp_i0 (binding 1); the MSL and its
        // reflection put cp_t0 at [[id(0)]], cp_t0Smplr at 1, cp_i0 at 2
        let spv = include_bytes!("../../ibuilder-air/tests/fixtures/argbuf_order/order.spv");
        let msl_order = json!({"bindings": [
            {"msl_name": "cp_t0", "msl_type": "texture2d<float>", "arg_id": 0},
            {"msl_name": "cp_t0Smplr", "msl_type": "sampler", "arg_id": 1},
            {"msl_name": "cp_i0", "msl_type": "texture2d<float, access::write>", "arg_id": 2}
        ]});
        let mut outs = vec![("ord1_b.metal".into(), b"// msl".to_vec())];
        assert!(
            try_emit_air_for_shader("ord1", "cs", spv, &[], Some(&msl_order), &mut outs, None,)
                .is_ok()
        );
        assert_eq!(outs[0].0, "ord1_b.metallib");
        // a reflection the emitter cannot match (the companion sampler missing, same slot count) keeps the MSL
        let no_smplr = json!({"bindings": [
            {"msl_name": "cp_t0", "msl_type": "texture2d<float>", "arg_id": 0},
            {"msl_name": "cp_i0", "msl_type": "texture2d<float, access::write>", "arg_id": 2}
        ]});
        let mut outs = vec![("ord2_b.metal".into(), b"// msl".to_vec())];
        assert!(
            try_emit_air_for_shader("ord2", "cs", spv, &[], Some(&no_smplr), &mut outs, None,)
                .is_err()
        );
        assert_eq!(outs[0].0, "ord2_b.metal");

        // Hogwarts Legacy (10075 shaders kept as .metal): a sampled texture_buffer (`samplerBuffer`) has no sampler in
        // the MSL's argument buffer (SPIRV-Cross declares none for a Buffer dim), so the reflection has no
        // `<name>Smplr` for it: the AIR lays it out the same way, texture only
        let spv = include_bytes!("../../ibuilder-air/tests/fixtures/argbuf_buffer/buffer.spv");
        let msl_buffer = json!({"bindings": [
            {"msl_name": "cp_t_cb3_10", "msl_type": "texture_buffer<float>", "arg_id": 0},
            {"msl_name": "cp_t_cb3_14", "msl_type": "texture2d<float>", "arg_id": 1},
            {"msl_name": "cp_t_cb3_14Smplr", "msl_type": "sampler", "arg_id": 2},
            {"msl_name": "cp_i0", "msl_type": "texture2d<float, access::write>", "arg_id": 3}
        ]});
        let mut outs = vec![("buf1_b.metal".into(), b"// msl".to_vec())];
        let r = try_emit_air_for_shader("buf1", "cs", spv, &[], Some(&msl_buffer), &mut outs, None);
        assert!(r.is_ok(), "{r:?}");
        assert_eq!(outs[0].0, "buf1_b.metallib");
        // a reflection that does name a sampler for it (a layout written by this crate's direct path) keeps it
        let with_smplr = json!({"bindings": [
            {"msl_name": "cp_t_cb3_10", "msl_type": "texture_buffer<float>", "arg_id": 0},
            {"msl_name": "cp_t_cb3_10Smplr", "msl_type": "sampler", "arg_id": 1},
            {"msl_name": "cp_t_cb3_14", "msl_type": "texture2d<float>", "arg_id": 2},
            {"msl_name": "cp_t_cb3_14Smplr", "msl_type": "sampler", "arg_id": 3},
            {"msl_name": "cp_i0", "msl_type": "texture2d<float, access::write>", "arg_id": 4}
        ]});
        let mut outs = vec![("buf2_b.metal".into(), b"// msl".to_vec())];
        let r = try_emit_air_for_shader("buf2", "cs", spv, &[], Some(&with_smplr), &mut outs, None);
        assert!(r.is_ok(), "{r:?}");
        assert_eq!(outs[0].0, "buf2_b.metallib");
    }

    /// Ryujinx's texture arrays from the driver table c2 (Luigi's Mansion 3's `fp_t2das_cb2_0`, EA SPORTS FC 27's
    /// `fp_t2d_cb196610_10570000`, 301 elements each): the reflection of their MSL (`tex_c2a` / `samp_c2a`) lays
    /// out argument buffer 0, the shader is eligible, and the AIR is emitted at those slots (ibuilder-air's
    /// `c2_texture_array_*` tests check the slots and the runtime index on the GPU).
    #[test]
    fn air_emits_c2_texture_arrays_at_the_reflection_slots() {
        use serde_json::json;
        type Case<'a> = (&'a str, &'a [u8], &'a str, &'a str, Option<i64>);
        let cases: [Case; 2] = [
            (
                "lm3c2a",
                include_bytes!("../../ibuilder-air/tests/fixtures/c2_array/lm3_ps.spv"),
                include_str!("../../ibuilder-air/tests/fixtures/c2_array/lm3_ps.metal"),
                "fp_t2das_cb2_0",
                None,
            ),
            (
                "fc27c2a",
                include_bytes!("../../ibuilder-air/tests/fixtures/c2_array/fc_ps.spv"),
                include_str!("../../ibuilder-air/tests/fixtures/c2_array/fc_ps.metal"),
                "fp_t2d_cb196610_10570000",
                Some(0x570),
            ),
        ];
        for (key, spv, msl, arr, soff) in cases {
            let binds =
                ibuilder_shader::finish::reflect::reflect(key, "ps", msl, &json!({})).unwrap();
            let binds: Vec<Value> = binds.iter().map(|b| b.to_value()).collect();
            let by = |n: &str| binds.iter().find(|b| b["msl_name"] == n).unwrap().clone();
            let (t, s) = (by(arr), by(&format!("{arr}Smplr")));
            assert_eq!(
                (t["kind"].as_str(), s["kind"].as_str()),
                (Some("tex_c2a"), Some("samp_c2a")),
                "{key}"
            );
            assert_eq!(
                (t["off"].as_i64(), t["soff"].as_i64()),
                (Some(0), soff),
                "{key}"
            );
            assert_eq!(
                s["arg_id"].as_u64(),
                Some(t["arg_id"].as_u64().unwrap() + 301),
                "{key}"
            );
            let refl = json!({"key": key, "stage": "ps", "bindings": binds});
            let info = refl_argbuf_info(Some(&refl)).unwrap();
            assert_eq!(
                info.slots,
                Some(t["arg_id"].as_u64().unwrap() as u32 + 602),
                "{key}"
            );
            assert!(
                air_ineligible_reason(
                    key,
                    &json!({"stage": "ps"}),
                    Some(&refl),
                    Some(msl.as_bytes()),
                )
                .is_none(),
                "{key}"
            );
            let mut outs = vec![(format!("{key}_b.metal"), msl.as_bytes().to_vec())];
            try_emit_air_for_shader(key, "ps", spv, &[], Some(&refl), &mut outs, None)
                .unwrap_or_else(|e| panic!("{key}: {e}"));
            assert_eq!(outs[0].0, format!("{key}_b.metallib"));
            assert!(outs[0].1.starts_with(b"MTLB"));
        }
    }

    /// A pixel killer that writes memory of its own runs its depth tests first: the build puts `[[early_fragment_tests]]` on `main0` in the Metal text (post.rs), and the side entry points
    /// that take it there must have it in their metallib too, though the SPIR-V has no such execution mode
    #[test]
    fn side_libraries_keep_the_early_tests_of_their_metal_text() {
        use serde_json::json;
        let ins = |op: u32, a: &[u32]| [&[((a.len() as u32 + 1) << 16) | op], a].concat();
        let mut w = vec![0x0723_0203u32, 0x0001_0000, 0, 16, 0];
        for (op, a) in [
            (17, &[1u32][..]),                // Shader
            (14, &[0, 1]),                    // Logical GLSL450
            (15, &[4, 1, 0x6E69_616D, 0, 7]), // Fragment "main"
            (16, &[1, 7]),                    // OriginUpperLeft
            (71, &[7, 30, 0]),                // Location 0
            (19, &[2]),
            (22, &[4, 32]),
            (23, &[5, 4, 4]),
            (32, &[6, 3, 5]),
            (43, &[4, 8, 0x3F80_0000]),
            (44, &[5, 9, 8, 8, 8, 8]),
            (33, &[3, 2]),
            (59, &[6, 7, 3]),
            (54, &[2, 1, 0, 3]),
            (248, &[10]),
            (62, &[7, 9]),
            (253, &[]),
            (56, &[]),
        ] {
            w.extend(ins(op, a));
        }
        let spv: Vec<u8> = w.iter().flat_map(|w| w.to_le_bytes()).collect();
        let early = "[[early_fragment_tests]] ";
        let logic = json!({"stage": "ps", "logic": {"entries": ["main0_l"]}});
        let typed = json!({"stage": "ps", "entry_u": "main0_u", "entry_u_side": true});
        let typed_alpha = json!({"stage": "ps", "entry_u": "main0_u", "entry_u_side": true, "entry_u_alpha": true});
        let fetch = json!({"stage": "ps", "fetch": {"calls": [], "outputs": [{"color": 0}]}});
        for (refl, lib, text, want) in [
            (
                &logic,
                "bx",
                format!("{early}fragment main0_out main0_l(main0_in in [[stage_in]])\n{{\n"),
                true,
            ),
            (
                &logic,
                "bx",
                "fragment main0_out main0_l(main0_in in [[stage_in]])\n{\n".into(),
                false,
            ),
            (
                &typed,
                "bx",
                format!("{early}fragment main0_out_u main0_u(main0_in in [[stage_in]])\n{{\n"),
                true,
            ),
            // the text of main0 is not main0_u's: an alpha test keeps it from testing depth first
            (
                &typed_alpha,
                "bx",
                format!(
                    "{early}fragment main0_out main0_l(int a)\n{{\n}}\nfragment main0_out_u main0_u(int a)\n{{\n"
                ),
                false,
            ),
            (
                &fetch,
                "bf",
                format!("{early}fragment main0_out_f main0_f(int a)\n{{\n"),
                true,
            ),
            (
                &fetch,
                "bf",
                "fragment main0_out_f main0_f(int a)\n{\n".into(),
                false,
            ),
        ] {
            let mut outs = vec![(format!("k_{lib}.metal"), text.clone().into_bytes())];
            let mut why = Vec::new();
            try_emit_air_ps_side(
                "k",
                &spv,
                refl,
                false,
                false,
                false,
                false,
                false,
                false,
                None,
                false,
                None,
                None,
                &mut outs,
                Some(&mut why),
            );
            assert_eq!(outs[0].0, format!("k_{lib}.metallib"), "{why:?}");
            let has = memchr::memmem::find(&outs[0].1, b"early_fragment_tests").is_some();
            assert_eq!(has, want, "{text}");
        }
    }

    /// SPIRV-Cross's MSL for OpArrayLength under finish/spv.rs `XC` (`--msl-argument-buffers`): the size comes from
    /// `spvBufferSizeConstants`, an argument-buffer member and a discrete `[[buffer(25)]]`. The reflection cannot name the
    /// member (kind "?", which the engine's nvn_refl.m refuses: it binds no size table) and the shader stays off AIR, so
    /// spv_to_air.cpp refuses OpArrayLength too. A reflection kind for that table would make both worth revisiting.
    #[test]
    fn array_length_size_table_has_no_engine_binding() {
        use serde_json::json;
        let msl = "\
struct spvDescriptorSetBuffer0
{
    device ssbo_t* cs_s0 [[id(0)]];
    device ssbo_t* cs_s1 [[id(1)]];
    constant uint* spvBufferSizeConstants [[id(2)]];
};

kernel void main0(constant spvDescriptorSetBuffer0& spvDescriptorSet0 [[buffer(0)]], constant uint* spvBufferSizeConstants [[buffer(25)]], uint3 gl_GlobalInvocationID [[thread_position_in_grid]])
{
    constant uint& spvDescriptorSet0_cs_s0BufferSize = spvDescriptorSet0.spvBufferSizeConstants[0];
    (*spvDescriptorSet0.cs_s1)._m0[gl_GlobalInvocationID.x] = ((spvDescriptorSet0_cs_s0BufferSize - 4) / 4) + gl_GlobalInvocationID.x;
}
";
        assert_eq!(
            air_ineligible_reason("k", &json!({"stage": "cs"}), None, Some(msl.as_bytes()))
                .as_deref(),
            Some("msl:buffer25")
        );
        let binds = ibuilder_shader::finish::reflect::reflect("k", "cs", msl, &json!({})).unwrap();
        let kind = |name: &str| {
            binds
                .iter()
                .find(|b| b.get("msl_name").and_then(|v| v.as_str()) == Some(name))
                .and_then(|b| b.get("kind").and_then(|k| k.as_str()).map(str::to_string))
        };
        assert_eq!(kind("cs_s0").as_deref(), Some("sbuf"));
        assert_eq!(kind("spvBufferSizeConstants").as_deref(), Some("?"));
    }

    /// A pixel shader with per-vertex inputs: `_b` in AIR 2.8 for a system that takes it, its Metal text for an older one, and `_bpv` in the AIR of iOS 18
    #[test]
    fn per_vertex_inputs_are_translated_for_a_system_that_takes_them() {
        let spv = include_bytes!("../../ibuilder-air/tests/fixtures/rules/pervertex.spv");
        let msl = include_str!("../../ibuilder-air/tests/fixtures/rules/pervertex.metal");
        let bpv = include_str!("../../ibuilder-air/tests/fixtures/rules/pervertex_bpv.metal");
        let refl = serde_json::json!({
            "bindings": [
                {"msl_name": "fp_t0", "msl_type": "texture2d<float>", "arg_id": 0}, {"msl_name": "fp_t0Smplr", "msl_type": "sampler", "arg_id": 1},
                {"msl_name": "fp_c1", "msl_type": "constant C*", "arg_id": 2}, {"msl_name": "fp_t0Smplr_w", "msl_type": "sampler", "arg_id": 3},
                {"msl_name": "dm_border", "msl_type": "constant dm_border_t*", "arg_id": 4}
            ],"per_vertex": [1, 3], "per_vertex_lib": true, "entry_u_alpha": true, "entry_u_logic": true, "entry_u_dual": true});
        let files = |b: &str| {
            vec![
                ("k_b.json".to_string(), refl.to_string().into_bytes()),
                ("k_b.metal".to_string(), b.as_bytes().to_vec()),
                ("k_bpv.metal".to_string(), bpv.as_bytes().to_vec()),
            ]
        };
        let names =
            |o: &[(String, Vec<u8>)]| -> Vec<String> { o.iter().map(|x| x.0.clone()).collect() };
        let on = AirOpt {
            vertex_value: None,
            wide_atomics: false,
        };
        let mut outs = files(msl);
        let mut why = Vec::new();
        try_emit_air_on(
            on,
            "k",
            "ps",
            spv,
            &[],
            Some(&refl),
            &mut outs,
            Some(&mut why),
        )
        .unwrap();
        assert_eq!(
            names(&outs),
            ["k_b.json", "k_b.metallib", "k_bpv.metallib"],
            "{why:?}"
        );
        let has = |b: &[u8], n: &[u8]| memchr::memmem::find(b, n).is_some();
        assert!(
            has(&outs[1].1, b"air.get_vertex_value") && !has(&outs[2].1, b"air.get_vertex_value")
        );
        assert!(has(&outs[2].1, b"main0_u"));

        // off, or an older system: `_b` keeps its text, and `_bpv` is a library all the same
        for why in ["opt:vertex_value", "os:vertex_value"] {
            let off = AirOpt {
                vertex_value: Some(why),
                ..on
            };
            let mut outs = files(msl);
            let e = try_emit_air_on(off, "k", "ps", spv, &[], Some(&refl), &mut outs, None);
            assert_eq!(e.unwrap_err(), why);
            assert_eq!(names(&outs), ["k_b.json", "k_b.metal", "k_bpv.metallib"]);
            assert_eq!(outs[1].1, msl.as_bytes());
        }
        // a text and a SPIR-V that do not say the same
        let mut outs = files(bpv);
        let e = try_emit_air_on(on, "k", "ps", spv, &[], Some(&refl), &mut outs, None);
        assert_eq!(e.unwrap_err(), "spv:dm_pv");
    }

    /// 64-bit atomics on an image follow the option, the other atomics do not
    #[test]
    fn wide_image_atomics_follow_the_option() {
        const WIDE: (&[u8], &str) = (
            include_bytes!("../../ibuilder-air/tests/fixtures/rules/tex_wide.spv"),
            include_str!("../../ibuilder-air/tests/fixtures/rules/tex_wide.metal"),
        );
        const CAS: (&[u8], &str) = (
            include_bytes!("../../ibuilder-air/tests/fixtures/rules/tex_cas.spv"),
            include_str!("../../ibuilder-air/tests/fixtures/rules/tex_cas.metal"),
        );
        for (wide, spv, msl, name) in [
            (false, WIDE.0, WIDE.1, "k_b.metal"),
            (true, WIDE.0, WIDE.1, "k_b.metallib"),
            (false, CAS.0, CAS.1, "k_b.metallib"),
        ] {
            let opt = AirOpt {
                vertex_value: Some("opt:vertex_value"),
                wide_atomics: wide,
            };
            let mut outs = vec![("k_b.metal".to_string(), msl.as_bytes().to_vec())];
            let r = try_emit_air_on(opt, "k", "cs", spv, &[], None, &mut outs, None);
            assert_eq!(outs[0].0, name, "{r:?}");
            if name == "k_b.metal" {
                assert_eq!(r.unwrap_err(), "opt:wide_atomics");
            }
        }
    }

    #[test]
    fn air_keeps_msl_only_rewrites_on_the_msl() {
        use serde_json::json;
        let none: HashSet<String> = HashSet::new();
        let cs = json!({"stage": "cs"});
        let ps = json!({"stage": "ps"});
        let vs = json!({"stage": "vs"});
        // what finish/mod.rs writes for a plain compute shader is eligible
        let plain = json!({
            "key": "k_b", "route": "B", "chain": "c", "dm_ctl": "k", "source": "s", "pc_paired": null,
            "stage": "cs", "entry": "main0", "msl_entry_kind": "kernel", "threadgroup_size": [8, 8, 1],
            "c1": "", "notes": [], "drv_reads": {}, "drv_unfillable": [], "bindings": [],
            "vertex_inputs": [], "raster": {}, "vs_pad": []
        });
        assert!(is_air_eligible("k", &cs, Some(&plain), None, &none));
        // post.rs first_store (cs.rs): the MSL stores the words itself
        let mut fs = plain.clone();
        fs["first_store"] = json!([{"reg": 0, "word": 0, "value": 1}]);
        assert!(!is_air_eligible("k", &cs, Some(&fs), None, &none));
        // a key no one taught the allowlist, and an entry point that is not main0
        let mut unknown = plain.clone();
        unknown["some_future_rewrite"] = json!(true);
        assert!(!is_air_eligible("k", &cs, Some(&unknown), None, &none));
        let mut entry = plain.clone();
        entry["entry"] = json!("main1");
        assert!(!is_air_eligible("k", &cs, Some(&entry), None, &none));
        assert!(is_air_eligible(
            "cs_loops",
            &cs,
            Some(&json!({"loop_sites": [{"site": 1}]})),
            None,
            &none
        ));
        for (k, v) in [
            ("entry_layer", json!("main0_l")),
            ("layer_from", json!({"loc": 1, "comp": "x"})),
            ("tess", json!({})),
            ("mesh_spill", json!(1)),
            ("tf_strides", json!([16])),
        ] {
            let mut r = plain.clone();
            r[k] = v;
            assert!(!is_air_eligible("k", &cs, Some(&r), None, &none), "{k}");
        }
        // stage-bound keys
        assert!(is_air_eligible(
            "k",
            &ps,
            Some(&json!({"fetch": {}, "alpha": {}, "blend_zero": true})),
            None,
            &none
        ));
        assert!(!is_air_eligible(
            "k",
            &cs,
            Some(&json!({"blend_zero": true})),
            None,
            &none
        ));
        assert!(is_air_eligible(
            "k",
            &vs,
            Some(&json!({"entry_z": "main0_z", "pull": {}, "vin": {}, "layer_out": true})),
            None,
            &none
        ));
        assert!(!is_air_eligible(
            "k",
            &ps,
            Some(&json!({"pull": {}})),
            None,
            &none
        ));
        assert!(!is_air_eligible(
            "k",
            &vs,
            Some(&json!({"entry_z": "main0_zz"})),
            None,
            &none
        ));
        assert!(is_air_eligible(
            "k",
            &vs,
            Some(&json!({"viewport_mask": false})),
            None,
            &none
        ));
        assert!(!is_air_eligible("k", &vs, Some(&json!([])), None, &none));

        // post.rs per_vertex: `vertex_value<float4> dm_pv1 [[user(locn1)]]` (fixtures/per_vertex.*.expect) is translated, for the systems that take it
        let vv = b"    vertex_value<float4> dm_pv1 [[user(locn1)]];";
        assert!(is_air_eligible("k", &ps, None, Some(vv), &none));
        assert!(!is_air_eligible(
            "k",
            &vs,
            Some(&json!({"per_vertex": [1]})),
            None,
            &none
        ));
        // its text and its SPIR-V have to say the same
        let ins = |op: u16, ops: &[u32]| -> Vec<u32> {
            let mut v = vec![((ops.len() as u32 + 1) << 16) | (op as u32)];
            v.extend_from_slice(ops);
            v
        };
        let name = |s: &str| -> Vec<u32> {
            let mut b = s.as_bytes().to_vec();
            b.resize((b.len() / 4 + 1) * 4, 0);
            b.chunks(4)
                .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                .collect()
        };
        let module = |n: &str, member: bool| -> Vec<u8> {
            let mut w = vec![0x0723_0203u32, 0x0001_0000, 0, 16, 0];
            w.extend(ins(17, &[1]));
            w.extend(ins(14, &[0, 1]));
            w.extend(ins(15, &[4, 2, 0x6E69_616D, 0])); // Fragment
            w.extend(ins(16, &[2, 7])); // OriginUpperLeft
            let mut ops = if member { vec![5, 0] } else { vec![5] };
            ops.extend(name(n));
            w.extend(ins(if member { 6 } else { 5 }, &ops));
            w.extend(ins(19, &[10]));
            w.extend(ins(33, &[11, 10]));
            w.extend(ins(54, &[10, 2, 0, 11]));
            w.extend(ins(248, &[12]));
            w.extend(ins(253, &[]));
            w.extend(ins(56, &[]));
            w.iter().flat_map(|x| x.to_le_bytes()).collect()
        };
        assert!(spv_names_with_prefix(&module("dm_pv3_1", false), b"dm_pv"));
        assert!(spv_names_with_prefix(&module("dm_pv3_1", true), b"dm_pv"));
        assert!(!spv_names_with_prefix(
            &module("in_var_locn3", false),
            b"dm_pv"
        ));
        assert!(!spv_names_with_prefix(&[1, 2, 3], b"dm_pv"));
        let mut outs = vec![("pv01_b.metal".into(), b"// msl".to_vec())];
        assert_eq!(
            try_emit_air_for_shader(
                "pv01",
                "ps",
                &module("dm_pv3_1", false),
                &[],
                None,
                &mut outs,
                None,
            ),
            Err("spv:dm_pv".into())
        );
        assert_eq!(outs[0].0, "pv01_b.metal");
        let mut outs = vec![("pv02_b.metal".into(), b"// msl".to_vec())];
        assert!(
            try_emit_air_for_shader(
                "pv02",
                "ps",
                &module("in_var_locn3", false),
                &[],
                None,
                &mut outs,
                None,
            )
            .is_ok()
        );
        assert_eq!(outs[0].0, "pv02_b.metallib");

        assert_eq!(
            bucket_air_err("unsupported SPIR-V opcode 209"),
            "air:unsupported SPIR-V opcode 209"
        );
        assert_eq!(
            bucket_air_err("unsupported GLSL.std.450 opcode 79"),
            "air:unsupported GLSL.std.450 opcode 79"
        );
        assert_eq!(
            bucket_air_err("unsupported fragment input builtin 5286"),
            "air:unsupported fragment input builtin 5286"
        );

        assert_eq!(
            air_ineligible_reason("k", &json!({"stage": "gs"}), None, None).as_deref(),
            Some("stage:gs")
        );
        assert!(is_air_eligible(
            "k",
            &ps,
            Some(&json!({"entry_early": "main0_early", "early_read_only": true})),
            Some(b"[[early_fragment_tests]]"),
            &none
        ));
        assert_eq!(
            air_ineligible_reason("k", &ps, Some(&json!({"entry": "main0_early"})), None)
                .as_deref(),
            Some("refl:entry")
        );
        // b8b5b5f32 (discard_late) and 3348825dc (discard_unify, simd_all too) are options of the AIR path
        assert_eq!(
            air_ineligible_reason("k", &ps, None, Some(b"bool dm_late = false;")).as_deref(),
            None
        );
        assert_eq!(
            air_ineligible_reason("k", &ps, None, Some(b"if (!simd_all(dm_disc))")).as_deref(),
            None
        );
        assert_eq!(
            bucket_air_err("failed at 123 and 0xdeadbeef"),
            "air:failed at N and N"
        );

        let cs = json!({"stage": "cs"});
        assert!(is_air_eligible(
            "k",
            &ps,
            Some(&json!({"entry_u_depth": true})),
            Some(b"dm_zsnap(gl_FragCoord.z, d, dm_zw)"),
            &none
        ));
        assert!(is_air_eligible(
            "k",
            &cs,
            None,
            Some(b"dm_atomic_add_f32(p, v)"),
            &none
        ));
        let vs_spv: Vec<u8> = {
            // a vertex shader with its BuiltIn Position output (the translator refuses one without)
            let mut w = vec![0x0723_0203u32, 0x0001_0000, 0, 17, 0];
            w.extend(ins(17, &[1]));
            w.extend(ins(14, &[0, 1]));
            w.extend(ins(15, &[0, 2, 0x6E69_616D, 0, 16])); // Vertex
            w.extend(ins(71, &[16, 11, 0])); // BuiltIn Position
            w.extend(ins(19, &[10]));
            w.extend(ins(33, &[11, 10]));
            w.extend(ins(22, &[13, 32]));
            w.extend(ins(23, &[14, 13, 4]));
            w.extend(ins(32, &[15, 3, 14])); // ptr Output float4
            w.extend(ins(59, &[15, 16, 3]));
            w.extend(ins(54, &[10, 2, 0, 11]));
            w.extend(ins(248, &[12]));
            w.extend(ins(253, &[]));
            w.extend(ins(56, &[]));
            w.iter().flat_map(|x| x.to_le_bytes()).collect()
        };
        let mut sf = Vec::new();
        let mut outs_side = vec![
            ("k_b.metal".into(), b"void main0() {}".to_vec()),
            ("k_bp.metal".into(), b"void pull() {}".to_vec()),
        ];
        assert!(
            try_emit_air_for_shader(
                "k",
                "vs",
                &vs_spv,
                &[],
                Some(&json!({})),
                &mut outs_side,
                Some(&mut sf),
            )
            .is_ok()
        );
        assert_eq!(outs_side[0].0, "k_b.metallib");
        assert!(sf.iter().any(|r| r == "side_bp"));

        // R9-M11: a vertex shader with its bias-clamp depth library (`bias_depth`, `<key>_bd`) stays eligible; `_bd` stays a source
        let vs = json!({"stage": "vs"});
        let bd_refl = json!({"bias_depth": {"entry": "main0_bc"}, "pull": {"entry": "main0_p"}});
        assert_eq!(air_ineligible_reason("k", &vs, Some(&bd_refl), None), None);
        assert_eq!(
            air_ineligible_reason(
                "k",
                &ps,
                Some(&json!({"bias_depth": {"entry": "main0_bc"}})),
                None
            )
            .as_deref(),
            Some("refl:bias_depth")
        );
        let mut sf = Vec::new();
        let mut outs_bd = vec![
            ("k_b.metal".into(), b"void main0() {}".to_vec()),
            ("k_bd.metal".into(), b"void main0_bc() {}".to_vec()),
        ];
        assert!(
            try_emit_air_for_shader(
                "k",
                "vs",
                &vs_spv,
                &[],
                Some(&bd_refl),
                &mut outs_bd,
                Some(&mut sf),
            )
            .is_ok()
        );
        assert_eq!(outs_bd[0].0, "k_b.metallib");
        assert_eq!(outs_bd[1].0, "k_bd.metal");
        assert!(sf.iter().any(|r| r == "side_bd"));
    }

    #[test]
    fn precomputed_origins_skips_uncacheable_entries() {
        let dir = std::env::temp_dir().join(format!("ib_nc_origins_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Store::open(&dir.join("cas"), "c", &dir.join("stage")).unwrap();
        let meta = crate::cache::Meta::default();
        let st_ok = Arc::new(
            store
                .commit("d_ok", &meta, &[("a.metal".into(), b"ok".to_vec())], true)
                .unwrap(),
        );
        let st_nc = Arc::new(
            store
                .commit("d_nc", &meta, &[("b.metal".into(), b"nc".to_vec())], false)
                .unwrap(),
        );
        assert!(st_ok.cacheable);
        assert!(!st_nc.cacheable);
        let k_ok = "k_ok".to_string();
        let k_nc = "k_nc".to_string();
        let mut digests = HashMap::new();
        digests.insert(k_ok.clone(), "d_ok".to_string());
        digests.insert(k_nc.clone(), "d_nc".to_string());
        let origins = collect_precomputed_origins(&[(&k_ok, &st_ok), (&k_nc, &st_nc)], &digests);
        assert!(origins.contains_key("a.metal"));
        assert!(!origins.contains_key("b.metal"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn direct_air_plan_compiles_via_spv_to_air_and_ps_bx() {
        let key = "0123456789abcdef";
        let ctx = ibuilder_shader::finish::Ctx::from_tables(
            "test-chain",
            ibuilder_shader::finish::Options::ios_source_mode(false),
            &format!("pack\tidx\tstage\tkey\tpc\ngame.bin\t0\tvs\t{key}\tfrag\n"),
            "",
            &[],
            "",
        );
        let ins = |op: u16, ops: &[u32]| -> Vec<u32> {
            let mut v = vec![(((1 + ops.len()) as u32) << 16) | u32::from(op)];
            v.extend_from_slice(ops);
            v
        };
        let mut b = Vec::new();
        b.extend(ins(17, &[1])); // OpCapability Shader
        b.extend(ins(14, &[0, 1])); // OpMemoryModel Logical GLSL450
        b.extend(ins(15, &[4, 1, 0x6E69_616D, 0, 7])); // OpEntryPoint Fragment %1 "main" %7
        b.extend(ins(16, &[1, 7])); // OpExecutionMode %1 OriginUpperLeft
        b.extend(ins(5, &[7, 0x0030_5F6D])); // OpName %7 "m_0"
        b.extend(ins(71, &[7, 30, 0])); // Location 0
        b.extend(ins(19, &[2])); // void
        b.extend(ins(22, &[4, 32])); // float
        b.extend(ins(23, &[5, 4, 4])); // vec4<float>
        b.extend(ins(32, &[6, 3, 5])); // ptr Output vec4
        b.extend(ins(43, &[4, 8, 0x3F80_0000])); // 1.0f
        b.extend(ins(44, &[5, 9, 8, 8, 8, 8])); // vec4(1.0)
        b.extend(ins(33, &[3, 2])); // fn_ty
        b.extend(ins(59, &[6, 7, 3])); // out var %7
        b.extend(ins(54, &[2, 1, 0, 3])); // OpFunction
        b.extend(ins(248, &[10])); // OpLabel
        b.extend(ins(62, &[7, 9])); // OpStore %7 %9
        b.extend(ins(253, &[])); // OpReturn
        b.extend(ins(56, &[])); // OpFunctionEnd
        let mut words = vec![0x0723_0203u32, 0x0001_0000, 0, 16, 0];
        words.extend_from_slice(&b);
        let spv: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();

        let job = serde_json::json!({ "stage": "ps" });
        ibuilder_pipeline::sys::qos::follow();
        let plan = ibuilder_shader::finish::spv_direct::try_direct_air_plan(
            &ctx,
            key,
            &job,
            &[],
            &spv,
            br#"{"notes":[]}"#,
            &[],
            true,
        )
        .expect("direct plan should succeed");
        let outputs = try_emit_air_direct(key, &plan).expect("try_emit_air_direct should succeed");
        assert!(
            outputs
                .iter()
                .any(|(n, _)| n == "0123456789abcdef_b.metallib")
        );
        assert!(outputs.iter().any(|(n, _)| n == "0123456789abcdef_b.json"));
        assert!(
            outputs
                .iter()
                .any(|(n, _)| n == "0123456789abcdef_bx.metallib")
        );
    }

    #[test]
    fn cache_hit_recomputing_tables_preserves_meta_locs() {
        let dir =
            std::env::temp_dir().join(format!("ibuilder-sb-locs-preserve-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Store::open(&dir.join("cache"), "test-chain", &dir.join("stage")).unwrap();
        let meta = Meta {
            c1: Vec::new(),
            cb: None,
            tables: false,
            locs: vec![0, 2, 5],
        };
        let digest = "0123456789abcdef0123456789abcdef01234567";
        store
            .commit(
                digest,
                &meta,
                &[("0123456789abcdef_b.metal".into(), b"// msl".to_vec())],
                true,
            )
            .unwrap();
        let hit = store.lookup(digest).expect("cached entry must be found");
        assert!(!hit.meta.tables);
        assert_eq!(hit.meta.locs, vec![0, 2, 5]);

        let keys = vec!["0123456789abcdef".to_string()];
        let (stored, locs_map, hits) =
            collect_cache_hits(&keys, vec![Some(hit)], true, &HashSet::new());
        assert_eq!(hits, keys);
        let st = stored.get("0123456789abcdef").unwrap();
        assert!(st.meta.tables, "tables flag must be updated after rows_of");
        assert_eq!(
            st.meta.locs,
            vec![0, 2, 5],
            "st.meta.locs must be preserved across rows_of recomputation"
        );
        assert_eq!(
            locs_map.get("0123456789abcdef"),
            Some(&BTreeSet::from([0u32, 2, 5])),
            "locs_map must retain cached ps input locations for vs_pad"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cache_hit_rejects_metallib_only_entry_without_tables() {
        let dir = std::env::temp_dir().join(format!(
            "ibuilder-sb-metallib-notables-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Store::open(&dir.join("cache"), "test-chain", &dir.join("stage")).unwrap();
        let meta = Meta {
            c1: Vec::new(),
            cb: None,
            tables: false,
            locs: vec![0],
        };
        let digest = "fedcba9876543210fedcba9876543210fedcba98";
        store
            .commit(
                digest,
                &meta,
                &[
                    ("fedcba9876543210_b.metallib".into(), b"MTLB".to_vec()),
                    ("fedcba9876543210_b.json".into(), b"{}".to_vec()),
                ],
                true,
            )
            .unwrap();
        let hit = store.lookup(digest).expect("cached entry must be found");
        let keys = vec!["fedcba9876543210".to_string()];
        let (stored, _, hits) = collect_cache_hits(&keys, vec![Some(hit)], true, &HashSet::new());
        assert!(
            hits.is_empty() && stored.is_empty(),
            "metallib-only entry with tables=false must be treated as a cache miss when tables are wanted"
        );
        // When tables are not wanted (e.g. partial/single-key build), the entry still hits.
        let hit2 = store.lookup(digest).unwrap();
        let (_, _, hits2) = collect_cache_hits(&keys, vec![Some(hit2)], false, &HashSet::new());
        assert_eq!(hits2, keys);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shader_digest_distinguishes_mesh_vs() {
        let game = Game {
            dir: std::env::temp_dir(),
            id: "0100000000000000".into(),
            rows: Vec::new(),
        };
        let xlate = crate::jobs::XlateOpts::default();
        let base = DigestBase::new("test-chain", "fin", "tools", false, &xlate, &game);
        let d_plain = base.shader_digest("a", b"rec", None, None, None, None, false, false);
        let d_mesh = base.shader_digest("a", b"rec", None, None, None, None, false, true);
        assert_ne!(
            d_plain, d_mesh,
            "mesh_vs_keys membership must change the shader cache digest"
        );
    }

    /// The vertex shader's `_b.metal` may be the unit, which the composition cannot take (its buffers are used): its own source, `_b.meshsrc`, is composed from
    #[test]
    fn a_mesh_library_is_composed_from_the_vertex_shaders_own_source() {
        // a vertex shader and a lean kernel that compose, from the differential cases of `ibuilder-shader`
        let cases = std::fs::read(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../ibuilder-shader/tests/data/tessmesh_cases.json"),
        )
        .unwrap();
        let cases: Vec<serde_json::Value> = serde_json::from_slice(&cases).unwrap();
        let (vs, gs, reads) = cases
            .iter()
            .filter(|c| c["step"] == "mesh_compose")
            .find_map(|c| {
                let (vs, gs) = (c["in"].as_str()?, c["args"]["gs"].as_str()?);
                let reads: Vec<i64> = c["args"]["reads"]
                    .as_array()?
                    .iter()
                    .filter_map(|x| x.as_i64())
                    .collect();
                ibuilder_shader::finish::mesh::compose(vs, gs, &reads).ok()?;
                Some((vs, gs, reads))
            })
            .expect("a case that composes");
        let dir =
            std::env::temp_dir().join(format!("ibuilder_meshsrc_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Store::open(&dir.join("cache"), "test-chain", &dir.join("stage")).unwrap();
        let meta = Meta {
            c1: Vec::new(),
            cb: None,
            tables: true,
            locs: Vec::new(),
        };
        let (vk, gk) = (
            "aaaa1111aaaa1111".to_string(),
            "bbbb2222bbbb2222".to_string(),
        );
        let unit = format!("{vs}\nstatic void dm_pull(constant int& lay [[buffer(16)]]) {{}}\n");
        let st_v = Arc::new(
            store
                .commit(
                    "d_vk",
                    &meta,
                    &[
                        (format!("{vk}_b.metal"), unit.into_bytes()),
                        (format!("{vk}_b.meshsrc"), vs.as_bytes().to_vec()),
                    ],
                    true,
                )
                .unwrap(),
        );
        let st_g = Arc::new(
            store
                .commit(
                    "d_gk",
                    &meta,
                    &[
                        (format!("{gk}_bl3.metal"), gs.as_bytes().to_vec()),
                        (
                            format!("{gk}_bl3.json"),
                            serde_json::json!({"geometry": {"capture_reads": reads}})
                                .to_string()
                                .into_bytes(),
                        ),
                    ],
                    true,
                )
                .unwrap(),
        );
        let stored: HashMap<String, Arc<Stored>> = [(vk.clone(), st_v), (gk.clone(), st_g)].into();
        let pairs: BTreeSet<(String, String)> = [(vk, gk)].into();
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .build()
            .unwrap();
        let (_, stats) = build_mesh_libs(
            &stored,
            &pairs,
            &BTreeSet::new(),
            &dir.join("mesh"),
            &pool,
            &|_| {},
        );
        assert_eq!(stats.built, 1, "{}", stats.line());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mesh_vs_emits_air_and_still_composes_mesh_library() {
        use serde_json::json;
        let mesh_vs: HashSet<String> = ["aaaa1111aaaa1111".to_string()].into_iter().collect();
        // 1. A vertex shader listed in geo_pairs.tsv (mesh_vs) is eligible for AIR emission.
        assert!(
            is_air_eligible(
                "aaaa1111aaaa1111",
                &json!({"stage": "vs"}),
                None,
                None,
                &mesh_vs,
            ),
            "mesh_vs vertex shader must be eligible for AIR"
        );
        // 2. When the VS cache entry holds _b.metallib + _b.meshsrc (no _b.metal), build_mesh_libs
        //    must still locate the VS MSL source (not report "missing a library"), and
        //    collect_precomputed_origins must skip the entry so b-<chain>.img (which omits .meshsrc)
        //    never seeds an incomplete mesh_vs cache entry.
        let dir =
            std::env::temp_dir().join(format!("ibuilder_mesh_vs_air_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Store::open(&dir.join("cache"), "test-chain", &dir.join("stage")).unwrap();
        let meta = Meta {
            c1: Vec::new(),
            cb: None,
            tables: true,
            locs: Vec::new(),
        };
        let vk = "aaaa1111aaaa1111".to_string();
        let gk = "bbbb2222bbbb2222".to_string();
        let st_v = Arc::new(
            store
                .commit(
                    "d_vk_1111",
                    &meta,
                    &[
                        (format!("{vk}_b.metallib"), b"MTLB".to_vec()),
                        (format!("{vk}_b.json"), b"{}".to_vec()),
                        (format!("{vk}_b.meshsrc"), b"// vs msl source".to_vec()),
                    ],
                    true,
                )
                .unwrap(),
        );
        let st_g = Arc::new(
            store
                .commit(
                    "d_gk_2222",
                    &meta,
                    &[
                        (format!("{gk}_bl3.metal"), b"// gs lean kernel".to_vec()),
                        (
                            format!("{gk}_bl3.json"),
                            br#"{"geometry":{"capture_reads":[]}}"#.to_vec(),
                        ),
                    ],
                    true,
                )
                .unwrap(),
        );
        let mut stored_map: HashMap<String, Arc<Stored>> = HashMap::new();
        stored_map.insert(vk.clone(), Arc::clone(&st_v));
        stored_map.insert(gk.clone(), Arc::clone(&st_g));
        let mut pairs = BTreeSet::new();
        pairs.insert((vk.clone(), gk.clone()));
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .build()
            .unwrap();
        let (_, stats) = build_mesh_libs(
            &stored_map,
            &pairs,
            &BTreeSet::new(),
            &dir.join("mesh"),
            &pool,
            &|_| {},
        );
        assert_eq!(
            stats.missing,
            0,
            "mesh_one must read _b.meshsrc when _b.metal was replaced by _b.metallib; got: {}",
            stats.line()
        );
        let digests: HashMap<String, String> = [(vk.clone(), "d_vk_1111".to_string())]
            .into_iter()
            .collect();
        let origins = collect_precomputed_origins(&[(&vk, &st_v)], &digests);
        assert!(
            origins.is_empty(),
            "entries carrying build-only .meshsrc must not be recorded in precomputed_origins"
        );
        // 3. A mesh_vs cache entry missing both _b.metal and _b.meshsrc must be treated as a cache miss.
        let vk_no_src = "cccc3333cccc3333".to_string();
        store
            .commit(
                "d-vk-nosrc",
                &meta,
                &[
                    (format!("{vk_no_src}_b.metallib"), b"MTLB".to_vec()),
                    (format!("{vk_no_src}_b.json"), b"{}".to_vec()),
                ],
                true,
            )
            .unwrap();
        let hit_no_src = store.lookup("d-vk-nosrc").unwrap();
        let mesh_vs2: HashSet<String> = [vk_no_src.clone()].into_iter().collect();
        let (st_miss, _, hits_miss) =
            collect_cache_hits(&[vk_no_src], vec![Some(hit_no_src)], true, &mesh_vs2);
        assert!(
            hits_miss.is_empty() && st_miss.is_empty(),
            "mesh_vs cache entry without _b.metal or _b.meshsrc must be a cache miss"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_room_a_build_needs_is_the_one_the_device_log_shows() {
        const GIB: f64 = (1u64 << 30) as f64;
        let gib = |n: u64| n as f64 / GIB;
        // Pokopia (iPhone 15 Pro, 2026-12-21): 131,505 shaders, 4.32 GiB of split; the partial library took 9.24 GiB for 27,046 of them, and the cache 2.11 GiB
        let split = 4.32 * GIB / 131_505.0;
        let made = Made {
            n: 27_046,
            code: (split * 27_046.0) as u64,
            files: 9_922_206_461,
        };
        let left = (split * 104_459.0) as u64;
        // completing it: 45 GiB of library and 7 of cache with no shared ranges, about 40 with the 30 % its pulling libraries repeat
        let (least, likely) = space_need(&made, left, (1.0, 1.0), CACHE_PACKED);
        assert!((51.0..53.5).contains(&gib(likely)), "{}", gib(likely));
        assert!(
            gib(least) < 53.59,
            "that phone had 53.59 GiB free: not refused"
        );
        let (least, likely) = space_need(&made, left, (LEAST_UNIQUE, 0.7), CACHE_PACKED);
        assert!((37.0..40.0).contains(&gib(likely)), "{}", gib(likely));
        assert!(gib(least) > 8.0, "the fixed 8 GiB said nothing of it");
        // what shaders share between them is not in the 0.7: 30 GiB free are warned about, not refused (they were)
        assert!(gib(least) < 30.0, "{}", gib(least));
        // its first build knew no shader of it: 11.35 GiB were written, and a phone that has them is not refused. The likely size is well over (its libraries are
        // light, 10.4 bytes per byte of split): better than under on the heavy games
        let none = Made::default();
        let (least, likely) =
            space_need(&none, (split * 27_046.0) as u64, (1.0, 1.0), CACHE_PACKED);
        assert!(
            gib(least) < 11.35 && gib(likely) > 11.35 && gib(likely) < 17.5,
            "{} {}",
            gib(least),
            gib(likely)
        );
        // an ordinary game (20,956 shaders, 125 MiB of split) stays under the fixed 8 GiB, a cache that is not packed included
        let (least, _) = space_need(&none, 131_188_768, (1.0, 1.0), 1.0);
        assert!(gib(least) < 8.0);
        // a resumed build only adds what is left
        let (_, whole) = space_need(&made, 0, (1.0, 1.0), CACHE_PACKED);
        assert_eq!(whole, made.files);
    }

    #[test]
    fn the_raw_estimate_is_near_what_hogwarts_legacy_wrote() {
        // 2026-12-29, 65,047 shaders, cache not kept: "about 13.4 GB to write", that is 26 times 553 MB of split. The library took 8,615,535,052 bytes, and its files
        // before the 3,279.0 MiB they share, which is what a raw cache holds, 12,053,815,756
        let code = 553_400_000u64;
        let wrote = (8_615_535_052u64 + 12_053_815_756) as f64;
        let (_, likely) = space_need(&Made::default(), code, (LEAST_UNIQUE, 1.0), 1.0);
        let off = likely as f64 / wrote;
        assert!((0.9..1.15).contains(&off), "{off}");
        // once its own shaders are there, too few say nothing, and enough say what the rest takes
        let made = |n: usize| Made {
            n,
            code: code / 4,
            files: 12_053_815_756 / 4,
        };
        let left = code - code / 4;
        assert!(!raw_records_outgrow(&made(MEASURE_MIN - 1), left, 1));
        assert!(raw_records_outgrow(
            &made(MEASURE_MIN),
            left,
            wrote as u64 / 2
        ));
        assert!(!raw_records_outgrow(
            &made(MEASURE_MIN),
            left,
            2 * wrote as u64
        ));
    }

    #[test]
    fn the_raw_estimate_is_not_under_what_the_measured_games_wrote() {
        // (split bytes, library bytes, bytes of its files before they are shared: what a raw cache holds). 2026-12-29, the split of all but the first told by the
        // estimate their build printed: HOGWARTS LEGACY, RESIDENT EVIL 4 GOLD, SUPER MARIO ODYSSEY, DARKSIDERS
        for (code, library, files) in [
            (553_400_000u64, 8_615_535_052u64, 12_053_815_756u64),
            (760_800_000, 12_208_494_372, 17_946_826_532),
            (160_000_000, 1_990_987_510, 2_486_240_000),
            (55_000_000, 307_121_401, 897_600_000),
        ] {
            let (_, likely) = space_need(&Made::default(), code, (LEAST_UNIQUE, 1.0), 1.0);
            let off = likely as f64 / (library + files) as f64;
            assert!(off >= 0.97, "{code}: {off}");
        }
    }

    #[test]
    fn records_are_compressed_only_when_raw_ones_do_not_fit() {
        let none = Made::default();
        let (left, unique) = (1u64 << 20, (LEAST_UNIQUE, 1.0));
        let raw = space_need(&none, left, unique, 1.0);
        let packed = space_need(&none, left, unique, RECORDS_PACKED_AIR);
        assert!(packed.0 < raw.0 && packed.1 < raw.1);
        let plan = |packed, have| space_plan(&none, left, unique, 1.0, packed, have);
        // room for the raw records: they stay
        assert_eq!(plan(Some(RECORDS_PACKED_AIR), raw.1), (raw.0, raw.1, false));
        // one byte short of the likely size: compressed, and counted so
        assert_eq!(
            plan(Some(RECORDS_PACKED_AIR), raw.1 - 1),
            (packed.0, packed.1, true)
        );
        // too little even then: still compressed, and `least` says the build is refused
        let (least, _, compress) = plan(Some(RECORDS_PACKED_AIR), 1);
        assert!(compress && least == packed.0 && least > 1);
        // a cache that cannot compress its records (kept, or the folder cache) is counted as it is
        assert_eq!(plan(None, 1), (raw.0, raw.1, false));
    }

    #[test]
    fn failed_build_hint_does_not_promise_over_limit_reuse_without_disk_full() {
        let dir = std::env::temp_dir().join(format!("ibsb-hint-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Store::open(&dir.join("cas"), "c1", &dir.join("stage")).unwrap();
        let disk = failed_build_hint(&store, true);
        let other = failed_build_hint(&store, false);
        assert!(disk.contains("free space on the drive"));
        assert!(other.contains("size limit"));
        assert!(other.contains("fix the error"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_unique_share_counts_a_shaders_own_repeats_once() {
        let dir = std::env::temp_dir().join(format!("ibsb-unique-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Store::open(&dir.join("cas"), "c1", &dir.join("stage")).unwrap();
        let st = store
            .commit(
                &"a".repeat(64),
                &Meta::default(),
                &[
                    ("k_bd.metal".into(), vec![1; 300]),
                    ("k_bp.metal".into(), vec![1; 300]),
                    ("k_b.json".into(), vec![2; 400]),
                ],
                true,
            )
            .unwrap();
        assert_eq!(unique_share(&[&Arc::new(st)]), 0.7);
        assert_eq!(unique_share(&[]), 1.0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

// hull and domain shaders: the AIR path's fallback reasons, and its output against the MSL path's on the GPU
#[cfg(test)]
#[path = "build_tess_tests.rs"]
mod tess_air_tests;
