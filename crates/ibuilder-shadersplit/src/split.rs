//! `main()` of `shader_split.py` and `shader_device.split`: read every file of the game's RomFS (an image or a folder, the update's and the DLC's too) and its `main`, find the shaders,
//! merge them by key, write `pkg/<stage>_<group>.bin` and `tables/{shader_map,shader_facts,shader_pairs,pso_pairs}.tsv`.
//!
//! Threads: the files are scanned in jobs of 16 files by `jobs` worker threads (the Python's process pool, or the phone's thread pool); a job's result is memoised on disk
//! ([`JobMemo`]) and every job goes through the caller's [`JobGate`] (the memory gate). The results are merged **in job order**, whatever order the threads finish in, so the
//! output is the same for 1, 2 or 8 threads and for a split resumed from its memo.

use crate::archive::zs_dicts_from;
use crate::carve::{CarveLimits, CarveStats, carve_source, is_media};
use crate::ctl::*;
use crate::error::{Failure, SplitError};
use crate::game::{Game, Profile};
use crate::image::{Entry, Loc, walk_root};
use crate::memo::{JobMemo, MemoSpan, write_atomic};
use crate::oodle::OodleDecoder;
use crate::scan::*;
use crate::scan_types::*;
use crate::source::Source;
use crate::spill::{ShaderLoc, ShaderStore};
use crate::unity::{self, Trees};
use crate::zstd::Zstd;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, mpsc};
use std::time::{Duration, Instant};

/// Bump when a change of this crate can change the output of a split for every game (the pipeline's work-folder signature and `split_verdict` use
/// [`split_version`]); a change of one reader bumps its revision in [`crate::record::READERS`] instead. What each number brought: this line's git log and
/// docs/SHADER-SPLIT-PORT-*.md. 10 is nxnative 4a226034 (NX2Apple v1.5.5).
pub const SPLIT_REV: u32 = 10;

/// The shader split this build runs, as a short digest (`ShaderBackend::split_version`): the GLOBAL revision. A change to one reader bumps its revision in
/// `record::READERS` instead, and only the games that need that reader are split again. The crate version in the digest is the one it started with (0.1.0): a release of the
/// crate does not re-split every game.
pub fn split_version() -> String {
    let d = JobMemo::key(&["ibuilder-shadersplit", "0.1.0", &SPLIT_REV.to_string()]);
    format!("rs{}", &d[..10])
}

/// What a memoised job is valid for: the global revision and every reader's (an interrupted split resumed by a build whose readers changed runs its jobs again)
fn memo_version() -> String {
    format!("{} {}", split_version(), crate::record::revisions())
}

/// Per-job memo version including the Oodle decoder tier (`none`, `builtin`, `builtin+game`, `game`),
/// so a fallback pass with the game's decoder never reuses a `.job` written by the built-in decoder alone (G-8.4.1).
fn job_memo_version(oodle: Option<&dyn OodleDecoder>) -> String {
    format!(
        "{} oodle={}",
        memo_version(),
        oodle.map_or("none", |d| d.memo_tag())
    )
}

/// `shader_split.py`'s `SINGLE_STAGE`: sources whose every shader is a program of one stage. The first three are ours: FromSoftware's Switch 2 bundles hold one stage a file, paired
/// at draw time like Dark Souls Remastered's. ELDEN RING left out six draws a frame: "Fragment input(s) `user(locn2)` ... not written by vertex shader".
const SINGLE_STAGE: [&str; 37] = [
    "#CGSB@",
    ".shaderbnd.dcx/",
    ".shaderbdlebnd.dcx/",
    "#GLSLC@",
    "#VIPER",
    "#CIVBSF@",
    "#UE",
    "#MTSPK@",
    "#MGFX@",
    "#NLG",
    "#PGSO",
    "#RAW@",
    "#TFXO@",
    "#NEEDLE@",
    "#SNOWDROP@",
    "#PHYRE@",
    "#SUMO@",
    "#NVNSH@",
    "#D3@",
    "#SHAD@",
    "#NXSD@",
    "#NXSH@",
    "#SHDR#",     // DrinkBox's SHADERS (df20cc25)
    "#TIGER@",    // 100a5f2: Foundation Engine Tiger libraries
    "#SCIMITAR:", // Scimitar's material templates (forge v25 / v27 / v31)
    "#RDHS4@",    // 2b67b381: REDengine 4's NVN2 caches
    "#RDHS5@",    // 100a5f2: REDengine 3 Switch 2 NVN2 caches
    "#FXP@",      // 2b67b381: Creation Engine's .fxp packs (BSA v105)
    "#PFX@",      // 2b67b381: KT Engine's PFX effects (PPKG v2)
    "#LIQUID@",   // 100a5f2: Liquid Engine (Frostpunk)
    "#HBH1@",     // 100a5f2: Level-5 HBH1 / NXGL
    "#NNDXDHSC",  // c0c465fa: Level-5 NNDXDHSC
    "#SDC@",      // 100a5f2: Saber Interactive Switch shader caches
    "#BPAK@",     // 100a5f2: Jade Engine BPAK .sbc records
    "#NVN@",      // 12809b7d: loose .nvn program files (Vengeance Hunters)
    "#CPCK",      // c0c465fa: CryEngine CPCK v10
    // a shader a format reader installed over the air gives alone
    crate::readers::SINGLE,
];

/// Lets a job through when the memory allows (the pipeline's `ShaderMemoryGate::run`)
pub trait JobGate: Sync {
    fn run(&self, f: &mut dyn FnMut());
}

pub struct NoGate;
impl JobGate for NoGate {
    fn run(&self, f: &mut dyn FnMut()) {
        f()
    }
}

/// The files of every root, by (root, path below it)
pub struct FileIndex {
    map: HashMap<(usize, String), Loc>,
}

impl FileIndex {
    /// no files at all (what the readers that look for a sibling file see in a unit test)
    pub fn empty() -> FileIndex {
        FileIndex {
            map: HashMap::new(),
        }
    }
    pub fn exists(&self, root: usize, rel: &str) -> bool {
        self.map.contains_key(&(root, rel.to_string()))
    }
    pub fn get(&self, root: usize, rel: &str) -> Option<&Loc> {
        self.map.get(&(root, rel.to_string()))
    }
}

pub struct SplitOptions<'a> {
    /// `(RomFS image or folder, main NSO)`: the base game first, then its updates (the output is the union of the versions)
    pub versions: Vec<(&'a Path, &'a Path)>,
    /// `(RomFS image or folder, main NSO)` of the other programs of a Switch 1 application (a collection's `program/<n>`): the engine builds each from its own RomFS and main,
    /// and one library serves them all. Read as versions are, tagged `<n>`; left alone for a Switch 2 target, which reads them through `sibling_roms`
    pub programs: Vec<(&'a Path, &'a Path)>,
    /// add-on content roots (`aoc/<index>.img` images or folders)
    pub dlc: Vec<&'a Path>,
    /// sibling program RomFS roots (`--sibling-roms`: Switch 1 RomFS images or folders whose NVN2 shaders
    /// a Switch 2 target reads, tagged `program/<name>/...`; only scanned when `sdk_target_nvn2` is `Some(true)`)
    pub sibling_roms: Vec<&'a Path>,
    pub pkg_dir: &'a Path,
    pub tables_dir: &'a Path,
    /// the game's own profile folder (it holds `game.tsv`) or the folder that holds `<game_id>/`
    pub profile_dir: &'a Path,
    pub game_id: &'a str,
    /// reading threads
    pub jobs: usize,
    /// where finished jobs are kept: an interrupted split resumed gives the same bytes as one that was not
    pub memo_dir: Option<&'a Path>,
    /// `DM_GLSLC_CAPTURE` / `<version dir>/glslc_capture`: GLSLC outputs the game compiles at run time, captured on the Mac (None: the folder beside the RomFS)
    pub glslc_capture: Option<&'a Path>,
    /// `DM_NRO_DIR`: NROs the game decodes at run time, scanned like main
    pub nro_dir: Option<&'a Path>,
    /// `DM_SPLIT_REGISTERED_MAP`: a registered `shader_map.tsv` whose sources are kept when the same shader is found in several places (registered packing; None: the first copy)
    pub registered: Option<&'a Path>,
    /// `sys.argv[9]` (ae5d8f51): a JSON list of GLSLC outputs the Mac host captured during play (`glslc_play`); their shaders take no key a game file, a boot capture or an add-on has
    pub glslc_play: Option<&'a Path>,
    /// where the reader record of this split is written (`record.rs`: which readers the game's files needed, for a targeted re-split); None: not written
    pub record: Option<&'a Path>,
    /// the carving fallback (`carve.rs`): shaders found by their bytes in the files no reader got one from. [`Carve::Auto`] (the default): `IBUILDER_SHADER_CARVE=1` turns it on, `=0` off,
    /// and without the variable [`CARVE_DEFAULT_ON`] decides
    pub carve: Carve,
    /// Optional Oodle / LZ5 decoder (the game's own decoder, in-process or via `dmhost`).
    pub oodle: Option<&'a dyn OodleDecoder>,
    /// The format readers installed over the air (`readers.rs`): offered the files no built-in reader recognises
    pub readers: Option<&'a crate::readers::Readers>,
    /// Optional cancellation predicate checked between passes and jobs.
    pub cancel: Option<std::sync::Arc<dyn Fn() -> bool + Send + Sync>>,
}

/// Whether the carving fallback runs
#[derive(Clone, Debug, Default)]
pub enum Carve {
    /// the environment (`IBUILDER_SHADER_CARVE`), else [`CARVE_DEFAULT_ON`]
    #[default]
    Auto,
    Off,
    /// Byte-level carving fallback when no known RomFS reader extracted shaders
    /// (unrecognized format) or when a reader left unreadable files.
    Fallback(CarveLimits),
    On(CarveLimits),
}

/// What the fallback does when nothing says (no option, no `IBUILDER_SHADER_CARVE`)
pub const CARVE_DEFAULT_ON: bool = false;

enum CarveMode {
    Off,
    Fallback(CarveLimits),
    Always(CarveLimits),
}

impl Carve {
    /// Reads `IBUILDER_SHADER_CARVE`, defaulting to [`Carve::Fallback`] when unset or set to
    /// `"fallback"` / `"auto"`. Used by the pipeline / CLI so unrecognized shader formats
    /// automatically fall back to byte-level detection without slowing down known formats.
    pub fn from_env_or_fallback() -> Carve {
        match std::env::var("IBUILDER_SHADER_CARVE")
            .ok()
            .as_deref()
            .map(str::trim)
        {
            Some("1" | "on" | "true" | "yes") => Carve::On(CarveLimits::default()),
            Some("0" | "off" | "false" | "no") => Carve::Off,
            _ => Carve::Fallback(CarveLimits::default()),
        }
    }

    fn mode(&self) -> CarveMode {
        match self {
            Carve::Off => CarveMode::Off,
            Carve::Fallback(l) => CarveMode::Fallback(l.clone()),
            Carve::On(l) => CarveMode::Always(l.clone()),
            Carve::Auto => match std::env::var("IBUILDER_SHADER_CARVE")
                .ok()
                .as_deref()
                .map(str::trim)
            {
                Some("1" | "on" | "true" | "yes") => CarveMode::Always(CarveLimits::default()),
                Some("0" | "off" | "false" | "no") => CarveMode::Off,
                Some("fallback" | "auto") => CarveMode::Fallback(CarveLimits::default()),
                _ if CARVE_DEFAULT_ON => CarveMode::Always(CarveLimits::default()),
                _ => CarveMode::Off,
            },
        }
    }
}

impl<'a> SplitOptions<'a> {
    pub fn single(
        romfs: &'a Path,
        main: &'a Path,
        pkg_dir: &'a Path,
        tables_dir: &'a Path,
        profile_dir: &'a Path,
        game_id: &'a str,
    ) -> SplitOptions<'a> {
        SplitOptions {
            versions: vec![(romfs, main)],
            programs: vec![],
            dlc: vec![],
            sibling_roms: vec![],
            pkg_dir,
            tables_dir,
            profile_dir,
            game_id,
            jobs: 8,
            memo_dir: None,
            glslc_capture: None,
            nro_dir: None,
            registered: None,
            glslc_play: None,
            record: None,
            carve: Carve::Auto,
            oodle: None,
            readers: None,
            cancel: None,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct SplitStats {
    /// rows of the shader map
    pub shaders: usize,
    pub jobs_reused: usize,
    pub jobs_ran: usize,
    /// files no reader could read (left out, as in the Python)
    pub unreadable: usize,
    /// per stage name (`vertex`, ...)
    pub by_stage: Vec<(String, usize)>,
}

fn io(e: std::io::Error) -> SplitError {
    SplitError::Io(e.to_string())
}

fn red(msg: impl Into<String>) -> SplitError {
    SplitError::Red(msg.into())
}

/// Python's `f'{n:,}'`
fn thousands(n: usize) -> String {
    let s = n.to_string();
    let mut o = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            o.push(',');
        }
        o.push(c);
    }
    o
}

/// the base name of the directory a path is in (`os.path.basename(os.path.dirname(os.path.abspath(p)))`)
fn parent_name(p: &Path) -> String {
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(p)
    };
    abs.parent()
        .and_then(|d| d.file_name())
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn nro_files(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x == "nro"))
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

/// One merged shader: where it first appeared, its stage, where its bytes live (spill or memo `.job`),
/// a content hash to skip reads on identical duplicates, and (for pixel shaders) the 32-bit generic input bitmask.
struct Held {
    label: String,
    st: St,
    loc: ShaderLoc,
    content_hash: [u8; 32],
    ps_inputs: Option<u32>,
}

fn make_held(
    label: String,
    st: St,
    ctl: &[u8],
    code: &[u8],
    loc: ShaderLoc,
    content_hash: [u8; 32],
) -> Held {
    let ps_inputs = if st == St::Ps {
        crate::scan::ps_inputs_mask(crate::ctl::nvn2_ctl(ctl), code)
    } else {
        None
    };
    Held {
        label,
        st,
        loc,
        content_hash,
        ps_inputs,
    }
}

/// Lazily registers a committed `.job` file path in [`ShaderStore`] the first time a shader from
/// that job is kept during merge.
struct PendingMemoJob {
    path: Option<PathBuf>,
    job_id: Option<u32>,
}

impl PendingMemoJob {
    fn new(path: PathBuf) -> Self {
        Self {
            path: Some(path),
            job_id: None,
        }
    }

    fn id(&mut self, store: &mut ShaderStore) -> u32 {
        if let Some(id) = self.job_id {
            id
        } else {
            let path = self.path.take().expect("memo job path registered once");
            let id = store.register_memo_file(path);
            self.job_id = Some(id);
            id
        }
    }
}

fn shader_content_hash(ctl: &[u8], code: &[u8]) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update((ctl.len() as u64).to_le_bytes());
    h.update(ctl);
    h.update((code.len() as u64).to_le_bytes());
    h.update(code);
    h.finalize().into()
}

/// The merged shaders of the whole split: `key → first copy`, and where each came from. The bytes live in committed memo `.job` files or the fallback spill file (`spill.rs`); the map holds only what the merge and the
/// package order need.
struct Merged<'r> {
    keys: HashMap<String, Held>,
    /// the keys in the order they were first found (a Python dict's order: `per_src` counts the groups in it)
    order: Vec<String>,
    pairs: BTreeSet<Pair>,
    store: ShaderStore,
    /// scratch for the first copy of a key being compared with a later one
    old: Vec<u8>,
    /// `DM_SPLIT_REGISTERED_MAP`: (key, stage name) → the source the registered shader map names
    registered: &'r Registered,
    /// copies found at their registered source, chosen once every copy is checked (`merge_keys`'s `preferred`)
    preferred: HashMap<String, Held>,
}

/// (key, stage name) → source, the rows of a registered `shader_map.tsv` (`read_registered_sources`)
pub type Registered = HashMap<(String, String), String>;

/// `read_registered_sources(path)`: the rows of a registered shader map with five columns; a missing file is an empty map (the packer checks that registered tables exist)
pub fn read_registered_sources(path: Option<&Path>) -> Result<Registered, SplitError> {
    let mut out = Registered::new();
    let Some(p) = path else { return Ok(out) };
    let text = match fs::read(p) {
        Ok(b) => String::from_utf8(b).map_err(|e| red(format!("{}: {e}", p.display())))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
        Err(e) => return Err(io(e)),
    };
    for line in text.split_inclusive('\n') {
        let line = line.strip_suffix('\n').unwrap_or(line);
        let f: Vec<&str> = line.splitn(5, '\t').collect();
        if f.len() == 5 {
            out.insert((f[3].to_string(), f[2].to_string()), f[4].to_string());
        }
    }
    Ok(out)
}

impl Merged<'_> {
    /// `merge_keys` for one non-memoized source (appends kept shaders to the fallback spill file).
    fn add(
        &mut self,
        cx: &Ctx<'_>,
        uniq: Vec<(String, Shader)>,
        pairs: Vec<Pair>,
    ) -> Result<(), SplitError> {
        self.add_with_memo(cx, uniq, pairs, None, None)
    }

    /// `merge_keys` for one file's result: a key found more than once keeps its first copy, except that the game's own copy takes the place of an add-on's (`/aoc/<index>/`), and that a copy
    /// at the source the registered map names is preferred (chosen in `finish_preferred`, once every copy has been checked).
    /// When `spans` and `memo_job` are present, kept shaders reference their bytes directly in the committed `.job` file instead of duplicating them into `Spill`.
    fn add_with_memo(
        &mut self,
        cx: &Ctx<'_>,
        uniq: Vec<(String, Shader)>,
        pairs: Vec<Pair>,
        spans: Option<&[MemoSpan]>,
        mut memo_job: Option<&mut PendingMemoJob>,
    ) -> Result<(), SplitError> {
        if let Some(sp) = spans {
            debug_assert_eq!(sp.len(), uniq.len());
        }
        self.pairs.extend(pairs);
        for (idx, (key, v)) in uniq.into_iter().enumerate() {
            let vhash = shader_content_hash(&v.ctl, &v.code);
            let span = spans.map(|sp| sp[idx]);
            let store_loc = |store: &mut ShaderStore,
                             memo_job: &mut Option<&mut PendingMemoJob>,
                             ctl: &[u8],
                             code: &[u8]|
             -> Result<ShaderLoc, SplitError> {
                if let (Some(sp), Some(mj)) = (span, memo_job.as_deref_mut()) {
                    debug_assert_eq!(sp.nctl as usize, ctl.len());
                    debug_assert_eq!(sp.ncode as usize, code.len());
                    let job_id = mj.id(store);
                    Ok(ShaderLoc::Memo {
                        job_id,
                        ctl_off: sp.ctl_off,
                        nctl: sp.nctl,
                        code_off: sp.code_off,
                        ncode: sp.ncode,
                    })
                } else {
                    store.append_spill(ctl, code).map_err(io)
                }
            };
            if let Some(old) = self.keys.get(&key) {
                let (old_loc, old_hash, old_label) = (old.loc, old.content_hash, old.label.clone());
                if vhash != old_hash {
                    let (octl, ocode) = self.store.read(old_loc, &mut self.old).map_err(io)?;
                    if !same_shader(cx.rules, (octl, ocode), (&v.ctl, &v.code))
                        .map_err(|e| red(e.to_string()))?
                    {
                        let why = format!(
                            "key {key} is the same but the control section or code area differs ({} / {})",
                            v.label, old_label
                        );
                        // a format reader installed over the air cut one of them wrongly: that costs its copy, not the whole split
                        let installed = |label: &str| label.contains(crate::readers::TAG);
                        if !installed(&v.label) && !installed(&old_label) {
                            return Err(red(why));
                        }
                        cx.print(&format!("[RED] {why}: the reader's copy is left out"));
                        if !installed(&v.label) {
                            let loc = store_loc(&mut self.store, &mut memo_job, &v.ctl, &v.code)?;
                            let v = make_held(v.label, v.st, &v.ctl, &v.code, loc, vhash);
                            self.keys.insert(key, v);
                        }
                        continue;
                    }
                }
                // nxnative 4a226034: a sibling program's copy (`/program/<name>/`) gives way to the game's own copy, as an add-on's does
                if (old_label.starts_with("/aoc/") || old_label.starts_with("/program/"))
                    && !v.label.starts_with("/aoc/")
                    && !v.label.starts_with("/program/")
                    && !v.label.starts_with("/glslc_play/")
                {
                    let loc = store_loc(&mut self.store, &mut memo_job, &v.ctl, &v.code)?;
                    self.keys
                        .insert(key, make_held(v.label, v.st, &v.ctl, &v.code, loc, vhash));
                } else if !self.registered.is_empty()
                    && v.label != old_label
                    && !self.preferred.contains_key(&key)
                    && self
                        .registered
                        .get(&(key.clone(), v.st.name().to_string()))
                        .is_some_and(|s| *s == v.label)
                {
                    let loc = store_loc(&mut self.store, &mut memo_job, &v.ctl, &v.code)?;
                    self.preferred
                        .insert(key, make_held(v.label, v.st, &v.ctl, &v.code, loc, vhash));
                }
                continue;
            }
            let loc = store_loc(&mut self.store, &mut memo_job, &v.ctl, &v.code)?;
            self.order.push(key.clone());
            self.keys
                .insert(key, make_held(v.label, v.st, &v.ctl, &v.code, loc, vhash));
        }
        Ok(())
    }

    /// the end of `merge_keys`: a preferred copy replaces the chosen one only for the same stage and the same side of the game / add-on line; then the rows per source group, counted over the
    /// keys in the order they were found (`collections.Counter(group(shader[0]) for shader in keys.values())`)
    fn finish_preferred(&mut self, prof: &Profile) -> Vec<(String, i64)> {
        for (key, v) in std::mem::take(&mut self.preferred) {
            let old = &self.keys[&key];
            if v.st == old.st
                && !v.label.starts_with("/glslc_play/")
                && v.label.starts_with("/aoc/") == old.label.starts_with("/aoc/")
            {
                self.keys.insert(key, v);
            }
        }
        let mut per_src: Vec<(String, i64)> = Vec::new();
        for k in &self.order {
            let g = prof.group(&self.keys[k].label);
            match per_src.iter_mut().find(|(x, _)| x == g) {
                Some(e) => e.1 += 1,
                None => per_src.push((g.to_string(), 1)),
            }
        }
        per_src
    }
}

/// `sdk_target_nvn2(main_v)` (nxnative 4a226034): the target's shader generation from the SDK modules beside each main: `Some(true)` when `sdk` or a `subsdk0`..`subsdk7` was built
/// for Switch 2 (`spec: Ounce` in its image), `Some(false)` when an `sdk` is there and none is, `None` when no `sdk` is beside any main
pub fn sdk_target_nvn2(mains: &[&Path]) -> Result<Option<bool>, SplitError> {
    let mut saw_sdk = false;
    for main in mains {
        let main = std::path::absolute(main).unwrap_or_else(|_| main.to_path_buf());
        let Some(exefs) = main.parent() else { continue };
        for name in std::iter::once("sdk".to_string()).chain((0..8).map(|i| format!("subsdk{i}"))) {
            let p = exefs.join(&name);
            if !p.is_file() {
                continue;
            }
            if name == "sdk" {
                saw_sdk = true;
            }
            let img = ibuilder_nso::read(&p)
                .map_err(|e| red(e.to_string()))?
                .image;
            if crate::bytes::find(&img, b"spec: Ounce", 0).is_some() {
                return Ok(Some(true));
            }
        }
    }
    Ok(saw_sdk.then_some(false))
}

/// The files of each program of a collection (the game itself with its add-ons is one) in which no reader found a shader, `found` being the roots where one did. Roots:
/// the `versions` of the game, then the `programs`, then the add-ons. Empty without `programs`.
fn silent_programs(
    files: &[FileRef],
    versions: usize,
    programs: usize,
    found: impl Iterator<Item = usize>,
) -> HashSet<(usize, String)> {
    if programs == 0 {
        return HashSet::new();
    }
    let of = |root: usize| {
        if (versions..versions + programs).contains(&root) {
            root - versions + 1
        } else {
            0
        }
    };
    let with: HashSet<usize> = found.map(of).collect();
    files
        .iter()
        .filter(|f| !with.contains(&of(f.root)))
        .map(|f| (f.root, f.rel.clone()))
        .collect()
}

/// `True if args[1].startswith('program/') else TARGET_NVN2`: a sibling program (`program/<name>/`) is always read for NVN2
fn want_nvn2(rel: &str, target: Option<bool>) -> Option<bool> {
    if rel.starts_with("program/") {
        Some(true)
    } else {
        target
    }
}

#[allow(clippy::too_many_arguments)] // one borrowed handle per input of the split context
fn make_cx<'a>(
    prof: &'a Profile,
    zstd: &'a dyn Zstd,
    common: Option<&'a HashMap<u32, String>>,
    borrowed: &'a Trees,
    zdicts: &'a HashMap<u32, Vec<u8>>,
    log: &'a (dyn Fn(&str) + Sync),
    files: &'a FileIndex,
    oodle: Option<&'a dyn OodleDecoder>,
    target_nvn2: Option<bool>,
) -> Ctx<'a> {
    Ctx {
        rules: &prof.rules,
        zstd,
        common,
        borrowed,
        zdicts,
        log,
        files,
        oodle,
        bahs_var: RefCell::new(HashMap::new()),
        target_nvn2,
    }
}

/// One job of the first pass: a batch of 16 files
struct Job {
    files: Vec<FileRef>,
}

/// A batch of plain files, or a range of one archive's members
enum Work {
    Batch(Job),
    Special(crate::jobs::Special),
    /// a range of one KIT archive's members (Unravel TWO)
    Kit(crate::kit::KitJob),
    /// a batch of one MVGL archive's .shad entries (Digimon Story)
    Mvgl(crate::mvgl::MvglJob),
    /// a shard of one Falcom .pka archive's blobs (Trails into Reverie)
    Pka(crate::falcom::PkaJob),
    /// an EA container, or a range of a BIG4 archive's members (FIFA 18)
    Ea(crate::easf::EaJob),
    /// a range of one Frostbite cas file's CompiledBytecode resources (EA SPORTS FC 27)
    Frostbite(crate::frostbite::FbJob),
    /// a range of one TT Games DAT's .nnx_shaders members, or its index's error (LEGO Star Wars: The Skywalker Saga)
    Ttdat(crate::ttdat::TtJob),
    /// 2b67b381: a range of one TT Games / Double Eleven .DATNX archive's members, or its index's error (LEGO Harry Potter Collection)
    Datnx(crate::datnx::DatnxJob),
    /// Snowdrop v43+ WEST .sdftoc indexed .mcache shader records (Star Wars Outlaws)
    Snowdrop(crate::snowdrop::SnowdropJob),
    /// 2b67b381: a 128 MiB range of one Visual Concepts numbered ZIP store
    Vc(crate::vc::VcJob),
    /// 100a5f2: Liquid Engine indexed `.idx`/`.str`/`.dat` archive (Frostpunk)
    Liquid(crate::liquid::LiquidJob),
    /// 100a5f2: Halley asset pack (Wargroove)
    Halley(crate::halley_pack::HalleyJob),
    /// 100a5f2: id Tech 6/7 IDCL v12 resource archive (Wolfenstein II)
    Idcl(crate::idcl::IdclJob),
    /// c0c465fa: id Tech 6 RES v5 resource archive (DOOM 2016)
    IdtechRes(crate::idtech_res::IdtechResJob),
    /// 12809b7d: Diesel Switch bundle (PAYDAY 2)
    Diesel(crate::diesel::DieselJob),
    /// b51de5c6: Metalhead's `.mt` archive (Super Mega Baseball 3)
    Metaltech(crate::metaltech::MtJob),
}

type Results = Vec<FileResult>;
/// One worker job's output plus optional committed `.job` file backing so `Merged` can avoid
/// writing memoized shaders a second time into `Spill`.
struct JobOut {
    results: Results,
    memo_backing: Option<(PathBuf, Vec<Vec<MemoSpan>>)>,
}
/// One main result: (the named shaders, the pairs).
type MainResult = (Vec<(String, Shader)>, Vec<Pair>);

/// Applies [`filter_target_nvn2`] while keeping parallel [`MemoSpan`] entries aligned with `r.uniq`.
fn filter_with_spans(
    r: FileResult,
    spans: Option<Vec<MemoSpan>>,
    want: Option<bool>,
) -> (FileResult, Option<Vec<MemoSpan>>) {
    let spans = match (spans, want) {
        (Some(sp), Some(w)) if !r.uniq.is_empty() && matches!(r.extra, Extra::Trees(_)) => {
            debug_assert_eq!(sp.len(), r.uniq.len());
            Some(
                r.uniq
                    .iter()
                    .zip(sp)
                    .filter(|((_, v), _)| crate::ctl::nvn2_ctl(&v.ctl) == w)
                    .map(|(_, s)| s)
                    .collect(),
            )
        }
        (sp, _) => sp,
    };
    let r = filter_target_nvn2(r, want);
    if let Some(ref sp) = spans {
        debug_assert_eq!(sp.len(), r.uniq.len());
    }
    (r, spans)
}

/// Runs `n` jobs on `nthreads` threads and hands each result to `sink` **in job order**
#[allow(clippy::too_many_arguments)]
/// the file a job reads (every kind of job but a batch of loose files reads one)
fn work_file(w: &Work) -> Option<&FileRef> {
    Some(match w {
        Work::Batch(_) => return None,
        Work::Special(s) => s.file(),
        Work::Kit(j) => &j.file,
        Work::Mvgl(j) => &j.file,
        Work::Pka(j) => &j.file,
        Work::Ea(j) => &j.file,
        Work::Frostbite(j) => &j.file,
        Work::Ttdat(j) => &j.file,
        Work::Datnx(j) => &j.file,
        Work::Snowdrop(j) => &j.file,
        Work::Vc(j) => &j.file,
        Work::Liquid(j) => &j.file,
        Work::Halley(j) => &j.file,
        Work::Idcl(j) => &j.file,
        Work::IdtechRes(j) => &j.file,
        Work::Diesel(j) => &j.file,
        Work::Metaltech(j) => &j.file,
    })
}

fn is_cancelled(cancel: Option<&(dyn Fn() -> bool + Send + Sync)>) -> bool {
    ibuilder_pipeline::stop::requested() != ibuilder_pipeline::stop::NONE
        || cancel.is_some_and(|f| f())
}

fn run_pool<T: Send>(
    nthreads: usize,
    n: usize,
    work: &(dyn Fn(usize) -> Result<T, String> + Sync),
    sink: &mut dyn FnMut(usize, T) -> Result<(), SplitError>,
    log: &(dyn Fn(&str) + Sync),
    progress: bool,
    cancel: Option<&(dyn Fn() -> bool + Send + Sync)>,
) -> Result<(), SplitError> {
    if is_cancelled(cancel) {
        return Err(SplitError::Cancelled);
    }
    let next = AtomicUsize::new(0);
    let stop = AtomicBool::new(false);
    // a worker does not start job `i` while the merge is more than `window` jobs behind it: the results that wait for their turn (the merge takes them in job order, and a
    // resumed split decodes them much faster than it merges them) are at most `window`, not all of them
    let window = nthreads.max(1) + 2;
    let ahead = (Mutex::new(0usize), Condvar::new());
    let (tx, rx) = mpsc::channel::<(usize, Result<T, String>)>();
    let total = n;
    let mut outcome: Result<(), SplitError> = Ok(());
    std::thread::scope(|sc| {
        for _ in 0..nthreads.max(1).min(n.max(1)) {
            let tx = tx.clone();
            let (next, stop, ahead) = (&next, &stop, &ahead);
            sc.spawn(move || {
                ibuilder_pipeline::sys::qos::lower_worker_qos();
                loop {
                    if stop.load(Ordering::Relaxed) || is_cancelled(cancel) {
                        stop.store(true, Ordering::Relaxed);
                        break;
                    }
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    if i >= n {
                        break;
                    }
                    if i >= window {
                        let mut merged_to = ahead.0.lock().unwrap();
                        while i >= *merged_to + window
                            && !stop.load(Ordering::Relaxed)
                            && !is_cancelled(cancel)
                        {
                            merged_to = ahead
                                .1
                                .wait_timeout(merged_to, Duration::from_millis(100))
                                .unwrap()
                                .0;
                        }
                        if stop.load(Ordering::Relaxed) || is_cancelled(cancel) {
                            stop.store(true, Ordering::Relaxed);
                            break;
                        }
                    }
                    let r = work(i);
                    if r.is_err() {
                        stop.store(true, Ordering::Relaxed);
                    }
                    if tx.send((i, r)).is_err() {
                        break;
                    }
                }
            });
        }
        drop(tx);
        let mut pending: BTreeMap<usize, T> = BTreeMap::new();
        let (mut want, mut done) = (0usize, 0usize);
        let mut shown: Option<Instant> = None;
        loop {
            match rx.recv_timeout(Duration::from_millis(500)) {
                Ok((i, r)) => {
                    if is_cancelled(cancel) {
                        if outcome.is_ok() {
                            outcome = Err(SplitError::Cancelled);
                        }
                        stop.store(true, Ordering::Relaxed);
                        ahead.1.notify_all();
                        continue;
                    }
                    match r {
                        Ok(v) => {
                            pending.insert(i, v);
                        }
                        Err(m) => {
                            if outcome.is_ok() {
                                outcome = Err(SplitError::Unsupported(m));
                            }
                            stop.store(true, Ordering::Relaxed);
                            ahead.1.notify_all();
                            continue;
                        }
                    }
                    done += 1;
                    while let Some(v) = pending.remove(&want) {
                        if is_cancelled(cancel) {
                            if outcome.is_ok() {
                                outcome = Err(SplitError::Cancelled);
                            }
                            stop.store(true, Ordering::Relaxed);
                            ahead.1.notify_all();
                            break;
                        }
                        if outcome.is_ok()
                            && let Err(e) = sink(want, v)
                        {
                            outcome = Err(e);
                            stop.store(true, Ordering::Relaxed);
                            ahead.1.notify_all();
                        }
                        want += 1;
                        *ahead.0.lock().unwrap() = want;
                        ahead.1.notify_all();
                    }
                    if progress
                        && shown.is_none_or(|t| t.elapsed() >= Duration::from_millis(500))
                        && done < total
                    {
                        log(&format!("progress: {done}/{total}"));
                        shown = Some(Instant::now());
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if is_cancelled(cancel) {
                        if outcome.is_ok() {
                            outcome = Err(SplitError::Cancelled);
                        }
                        stop.store(true, Ordering::Relaxed);
                        ahead.1.notify_all();
                    } else if progress
                        && shown.is_none_or(|t| t.elapsed() >= Duration::from_millis(500))
                        && done < total
                    {
                        log(&format!("progress: {done}/{total}"));
                        shown = Some(Instant::now());
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        if outcome.is_ok() && is_cancelled(cancel) {
            outcome = Err(SplitError::Cancelled);
        }
        if progress && outcome.is_ok() {
            log(&format!("progress: {done}/{total}"));
        }
    });
    outcome
}

/// The whole split. `zstd` decodes the game's zstd files; `gate` lets each job through; `log` gets the Python's stdout lines (`progress: n/total`, `[RED] ...`, the summary).
pub fn split(
    opts: &SplitOptions<'_>,
    zstd: &dyn Zstd,
    gate: &dyn JobGate,
    log: &(dyn Fn(&str) + Sync),
) -> Result<SplitStats, SplitError> {
    split_inner(opts, zstd, gate, log).map(|(stats, _)| stats)
}

fn split_inner(
    opts: &SplitOptions<'_>,
    zstd: &dyn Zstd,
    gate: &dyn JobGate,
    log: &(dyn Fn(&str) + Sync),
) -> Result<(SplitStats, u64), SplitError> {
    let cancel = opts.cancel.as_deref();
    if is_cancelled(cancel) {
        return Err(SplitError::Cancelled);
    }
    let game = Game::load(opts.profile_dir, opts.game_id).map_err(SplitError::Input)?;
    let prof = Profile::from_game(game).map_err(SplitError::Input)?;
    let registered = read_registered_sources(opts.registered)?;
    if opts.versions.is_empty() {
        return Err(SplitError::Input("no RomFS and main were given".into()));
    }
    // `TARGET_NVN2 = sdk_target_nvn2(main_v)` (nxnative 4a226034)
    let mains: Vec<&Path> = opts.versions.iter().map(|(_, m)| *m).collect();
    let target_nvn2 = sdk_target_nvn2(&mains)?;
    let programs: &[(&Path, &Path)] = if target_nvn2 == Some(true) {
        &[]
    } else {
        &opts.programs
    };
    // A Switch 2 program beside the Switch 1 ones (Super Mario Party Jamboree and Jamboree TV): each program runs its own generation, and Jamboree TV reads
    // the NVN2 shaders of program 0's RomFS too, so the library keeps both
    let program_mains: Vec<&Path> = programs.iter().map(|(_, m)| *m).collect();
    let target_nvn2 = match target_nvn2 {
        Some(false) if sdk_target_nvn2(&program_mains)? == Some(true) => None,
        t => t,
    };
    let memo = match opts.memo_dir {
        Some(d) => {
            let m = JobMemo::open(d).map_err(io)?;
            let hash_file_into = |p: &Path, h: &mut sha2::Sha256| -> u64 {
                use sha2::Digest;
                const FOUR: u64 = 4 * 1024 * 1024;
                let Ok(meta) = fs::metadata(p) else {
                    return 0;
                };
                let len = meta.len();
                let Ok(mut f) = fs::File::open(p) else {
                    return len;
                };
                let mut buf = vec![0u8; (len.min(FOUR)) as usize];
                let mut read_chunk = |f: &mut fs::File, h: &mut sha2::Sha256| {
                    let mut got = 0usize;
                    while got < buf.len() {
                        match std::io::Read::read(f, &mut buf[got..]) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => got += n,
                        }
                    }
                    h.update(&buf[..got]);
                };
                read_chunk(&mut f, h);
                if len > 2 * FOUR {
                    let _ = std::io::Seek::seek(&mut f, std::io::SeekFrom::Start(len - FOUR));
                }
                if len > FOUR {
                    read_chunk(&mut f, h);
                }
                len
            };
            let file_content_tag = |p: &Path| -> (u64, u64) {
                use sha2::{Digest, Sha256};
                let Ok(meta) = fs::metadata(p) else {
                    return (0, 0);
                };
                let mut h = Sha256::new();
                if meta.is_dir() {
                    // R10-12: recursively fingerprint directory contents (sorted relative paths + sizes + head/tail bytes)
                    let mut files: Vec<(String, PathBuf)> = Vec::new();
                    let mut stack = vec![(String::new(), p.to_path_buf())];
                    while let Some((prefix, dir)) = stack.pop() {
                        let Ok(rd) = fs::read_dir(&dir) else { continue };
                        for entry in rd.flatten() {
                            let ep = entry.path();
                            let name = entry.file_name().to_string_lossy().into_owned();
                            let rel = if prefix.is_empty() {
                                name
                            } else {
                                format!("{prefix}/{name}")
                            };
                            if ep.is_dir() {
                                stack.push((rel, ep));
                            } else if ep.is_file() {
                                files.push((rel, ep));
                            }
                        }
                    }
                    files.sort_by(|a, b| a.0.cmp(&b.0));
                    let mut total = 0u64;
                    for (rel, fp) in files {
                        h.update(rel.as_bytes());
                        h.update(b"\0");
                        let flen = hash_file_into(&fp, &mut h);
                        h.update(flen.to_le_bytes());
                        total = total.saturating_add(flen);
                    }
                    let digest = h.finalize();
                    let sig = u64::from_le_bytes(digest[..8].try_into().unwrap());
                    return (total, sig);
                }
                let len = hash_file_into(p, &mut h);
                let digest = h.finalize();
                let sig = u64::from_le_bytes(digest[..8].try_into().unwrap());
                (len, sig)
            };
            let mut fp_inputs: Vec<(String, u64, u64)> = Vec::new();
            for (i, (romfs, mainnso)) in opts.versions.iter().enumerate() {
                for (tag, p) in [
                    (format!("v{i}:romfs"), *romfs),
                    (format!("v{i}:main"), *mainnso),
                ] {
                    let (len, sig) = file_content_tag(p);
                    // the file's name, not its absolute path: the app's container path changes with a reinstall, and the memo of the same files must stay (review C-4)
                    let name = p
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    fp_inputs.push((format!("{tag}:{name}"), len, sig));
                }
            }
            for (i, (romfs, mainnso)) in programs.iter().enumerate() {
                for (tag, p) in [
                    (format!("p{i}:romfs"), *romfs),
                    (format!("p{i}:main"), *mainnso),
                ] {
                    let (len, sig) = file_content_tag(p);
                    // `program/<n>/`: the number tells two programs apart, both files are named alike
                    let name = parent_name(p);
                    fp_inputs.push((format!("{tag}:{name}"), len, sig));
                }
            }
            for (i, d_root) in opts.dlc.iter().enumerate() {
                let (len, sig) = file_content_tag(d_root);
                let name = d_root
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                fp_inputs.push((format!("dlc{i}:{name}"), len, sig));
            }
            if target_nvn2 == Some(true) {
                for (i, sib) in opts.sibling_roms.iter().enumerate() {
                    let (len, sig) = file_content_tag(sib);
                    let name = sib
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    fp_inputs.push((format!("sib{i}:{name}"), len, sig));
                }
            }
            let nvn2_tag = match target_nvn2 {
                Some(true) => 2u64,
                Some(false) => 1u64,
                None => 0u64,
            };
            fp_inputs.push(("target_nvn2".to_string(), nvn2_tag, 0));
            let fp_refs: Vec<(&str, u64, u64)> = fp_inputs
                .iter()
                .map(|(s, l, t)| (s.as_str(), *l, *t))
                .collect();
            let fp = JobMemo::fingerprint(&memo_version(), opts.game_id, &fp_refs);
            // the memo only saves time on a resume: a memo that cannot be checked or reset is set aside, the split itself goes on (review C-4)
            match m.validate_or_invalidate(&fp) {
                Ok(_) => Some(m),
                Err(e) => {
                    log(&format!(
                        "split memo: set aside ({e}): this split runs without resume"
                    ));
                    None
                }
            }
        }
        None => None,
    };
    let empty_trees = Trees::new();
    let empty_dicts: HashMap<u32, Vec<u8>> = HashMap::new();
    let index_placeholder = FileIndex {
        map: HashMap::new(),
    };

    // ---- main(): the roots, the mains ----------------------------------------------------------------------------------------
    let mut files: Vec<FileRef> = Vec::new();
    let mut root_names: Vec<String> = Vec::new();
    let mut results0: Vec<MainResult> = Vec::new(); // the main results (`results.append(('main', ...))`)
    let mut common: Option<HashMap<u32, String>> = None;
    let mut root_paths: Vec<PathBuf> = Vec::new();
    let mut romfs_found_any = false;
    let mut uepak_roots_with_shaders: HashSet<usize> = HashSet::new();
    for (i, (romfs, mainnso)) in opts.versions.iter().chain(programs).enumerate() {
        if is_cancelled(cancel) {
            return Err(SplitError::Cancelled);
        }
        let program = i >= opts.versions.len();
        let tag = if i > 0 {
            parent_name(romfs)
        } else {
            String::new()
        };
        let entries: Vec<Entry> = walk_root(romfs).map_err(SplitError::Input)?;
        // 2b67b381 (BL, Tactics Ogre: Reborn): `os.path.isfile(os.path.join(romfs, 'Data/Shaders/Shader.dat'))`, read whole for bl_shader_archive
        let bl_path = "Data/Shaders/Shader.dat";
        let bl_data: Option<Vec<u8>> = match entries.iter().find(|e| e.rel == bl_path) {
            Some(e) => Some(e.loc.open().and_then(|s| s.read_all()).map_err(io)?),
            None => None,
        };
        let bl_label = format!(
            "/{}{bl_path}",
            if tag.is_empty() {
                String::new()
            } else {
                format!("{tag}/")
            }
        );
        let root = root_paths.len();
        root_paths.push(romfs.to_path_buf());
        root_names.push(tag.clone());
        for e in entries {
            files.push(FileRef {
                root,
                rel: if tag.is_empty() {
                    e.rel
                } else {
                    format!("{tag}/{}", e.rel)
                },
                loc: e.loc,
            });
        }
        let module = ibuilder_nso::read(mainnso).map_err(|e| red(e.to_string()))?;
        let img = module.image;
        if i == 0 {
            common = unity::common_strings(&img);
        } else if program {
            // a game of a collection may be the Unity one, and its launcher not: the table only grows with Unity's versions, so the longest one reads them all
            let own = unity::common_strings(&img);
            if own.as_ref().map_or(0, |t| t.len()) > common.as_ref().map_or(0, |t| t.len()) {
                common = own;
            }
        }
        let lbl = format!(
            "main{}",
            if tag.is_empty() {
                String::new()
            } else {
                format!("@{tag}")
            }
        );
        let cx = make_cx(
            &prof,
            zstd,
            common.as_ref(),
            &empty_trees,
            &empty_dicts,
            log,
            &index_placeholder,
            opts.oodle,
            target_nvn2,
        );
        let bl = bl_data.as_deref().map(|d| (d, bl_label.as_str()));
        let mut found = scan_main_image(&cx, &img, &lbl, bl).map_err(|e| match e {
            Failure::Unsupported(m) => SplitError::Unsupported(m),
            e => red(e.to_string()),
        })?;
        // NROs the game decodes at run time: scanned like main, as no RomFS file holds them
        if i == 0
            && let Some(dir) = opts.nro_dir
        {
            for n in nro_files(dir) {
                let b = fs::read(&n).map_err(io)?;
                let name = n
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default();
                scan_blob(&cx, &b, &format!("main/{name}"), &mut found, 0, None).map_err(|e| {
                    match e {
                        Failure::Unsupported(m) => SplitError::Unsupported(m),
                        e => red(e.to_string()),
                    }
                })?;
            }
        }
        // GLSLC outputs the game compiles at run time, captured on the Mac (hle_glslc.c)
        let cap = match opts.glslc_capture {
            Some(c) => c.to_path_buf(),
            None => romfs
                .parent()
                .map(|p| p.join("glslc_capture"))
                .unwrap_or_else(|| PathBuf::from("glslc_capture")),
        };
        // the app's one capture folder, which every program writes, was read with the game
        if cap.is_dir() && !(program && opts.glslc_capture.is_some()) {
            let mut names: Vec<String> = fs::read_dir(&cap)
                .map_err(io)?
                .filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.ends_with(".glslc") && !n.starts_with("._"))
                .collect();
            names.sort();
            for nm in names {
                let b = fs::read(cap.join(&nm)).map_err(io)?;
                found.extend(
                    crate::glslc::glslc_shaders(&b, &format!("/glslc_capture/{nm}"), true, &[])
                        .map_err(|e| red(e.to_string()))?,
                );
            }
        }
        // Unreal Engine shader code archives: decoded on the Mac into <version dir>/ue_shaders (uepak.py job / finish), else read from the version's paks here (uepak.rs `archives`)
        {
            let ued = romfs
                .parent()
                .map(|p| p.join("ue_shaders"))
                .unwrap_or_else(|| PathBuf::from("ue_shaders"));
            let mut names: Vec<String> = if ued.is_dir() {
                fs::read_dir(&ued)
                    .map_err(io)?
                    .filter_map(|e| e.ok())
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .filter(|n| n.ends_with(".ushaderbytecode") && !n.starts_with("._"))
                    .collect()
            } else {
                Vec::new()
            };
            names.sort();
            let rerr = |e: Failure| match e {
                Failure::Unsupported(m) => SplitError::Unsupported(m),
                e => red(e.to_string()),
            };
            if !names.is_empty() {
                let before = found.len();
                for nm in names {
                    let b = fs::read(ued.join(&nm)).map_err(io)?;
                    found.extend(
                        crate::uepak::ue_shaders_file(&b, &format!("/ue_shaders/{nm}"))
                            .map_err(rerr)?,
                    );
                }
                if found.len() > before {
                    romfs_found_any = true;
                    uepak_roots_with_shaders.insert(root);
                }
            } else {
                let mine: Vec<&FileRef> = files.iter().filter(|f| f.root == root).collect();
                let tag_of = |f: &FileRef| -> String {
                    let below = if tag.is_empty() {
                        f.rel.as_str()
                    } else {
                        f.rel.strip_prefix(&format!("{tag}/")).unwrap_or(&f.rel)
                    };
                    let r = romfs.display().to_string();
                    if r.ends_with('/') {
                        format!("{r}{below}")
                    } else {
                        format!("{r}/{below}")
                    }
                };
                let top = |f: &FileRef| -> Option<String> {
                    let below = if tag.is_empty() {
                        f.rel.as_str()
                    } else {
                        f.rel.strip_prefix(&format!("{tag}/"))?
                    };
                    (!below.contains('/')).then(|| below.to_string())
                };
                let before = found.len();
                for (nm, sh) in
                    crate::uepak::archives(&mine, &tag_of, zstd, mainnso, &top, opts.oodle)?
                {
                    found.extend(
                        crate::uepak::ue_shaders(&sh, &format!("/ue_shaders/{nm}"))
                            .map_err(rerr)?,
                    );
                }
                if found.len() > before {
                    romfs_found_any = true;
                    uepak_roots_with_shaders.insert(root);
                }
            }
        }
        // nxnative 4a226034: only the target generation's shaders of main (and of what is scanned with it)
        if let Some(t) = target_nvn2 {
            found.retain(|x| crate::ctl::nvn2_ctl(&x.ctl) == t);
        }
        // `uniq_keys(found)` (the rebased engine; the older one built `{skey(c, k): (w, s, c, k) for ...}` and let the LAST copy of a key win, at the position of the first): the first copy of a key
        // in main's list stays, and a later copy that is not the same shader is `red()`
        let mut order: Vec<String> = Vec::new();
        let mut at: HashMap<String, usize> = HashMap::new();
        let mut keys: Vec<String> = Vec::with_capacity(found.len());
        for s in &found {
            keys.push(cx.skey(&s.ctl, &s.code).map_err(|e| red(e.to_string()))?);
        }
        // var_pairs(found), the same as for a file
        let pairs = {
            let bv = cx.bahs_var.borrow();
            crate::scan::var_pairs_by(
                found.iter().zip(&keys).map(|(s, k)| (s, k.as_str())),
                |label| bv.get(label).cloned(),
            )
        };
        let mut uniq: Vec<(String, Shader)> = Vec::new();
        // `uniq_keys(found, registered)`: a later copy at the source the registered map names takes the first one's place (same stage), once every copy is checked
        let mut preferred: BTreeMap<usize, Shader> = BTreeMap::new();
        for (s, key) in found.into_iter().zip(keys) {
            match at.get(&key) {
                Some(&p) => {
                    if !cx
                        .same_shader(&uniq[p].1, &s)
                        .map_err(|e| red(e.to_string()))?
                    {
                        return Err(SplitError::Red(format!(
                            "key {key} is the same but the control section or code area differs ({})",
                            s.label
                        )));
                    }
                    if !registered.is_empty()
                        && s.st == uniq[p].1.st
                        && s.label != uniq[p].1.label
                        && !preferred.contains_key(&p)
                        && registered
                            .get(&(key.clone(), s.st.name().to_string()))
                            .is_some_and(|r| *r == s.label)
                    {
                        preferred.insert(p, s);
                    }
                }
                None => {
                    at.insert(key.clone(), uniq.len());
                    order.push(key.clone());
                    uniq.push((key, s));
                }
            }
        }
        for (p, s) in preferred {
            uniq[p].1 = s;
        }
        results0.push((uniq, pairs));
    }
    for romfs in &opts.dlc {
        if is_cancelled(cancel) {
            return Err(SplitError::Cancelled);
        }
        let name = romfs
            .components()
            .next_back()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .unwrap_or_default();
        let tag = format!(
            "aoc/{}",
            if crate::image::is_image(romfs) {
                name.strip_suffix(".img").unwrap_or(&name).to_string()
            } else {
                name
            }
        );
        let root = root_paths.len();
        root_paths.push(romfs.to_path_buf());
        root_names.push(tag.clone());
        for e in walk_root(romfs).map_err(SplitError::Input)? {
            files.push(FileRef {
                root,
                rel: format!("{tag}/{}", e.rel),
                loc: e.loc,
            });
        }
    }
    let zdict_roots = root_paths.len();
    let sib_roms: &[&Path] = if target_nvn2 == Some(true) {
        &opts.sibling_roms
    } else {
        &[]
    };
    for romfs in sib_roms {
        if is_cancelled(cancel) {
            return Err(SplitError::Cancelled);
        }
        // R10-18: derive the sibling tag from `<name>` in `program/<name>/{RomFS.img,romfs}`
        // instead of the basename `RomFS.img` / `romfs` so multiple siblings never collide on `program/RomFS`.
        let name = romfs
            .components()
            .next_back()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .unwrap_or_default();
        let prog_label = {
            let comps: Vec<String> = romfs
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect();
            let from_program_dir = comps
                .windows(2)
                .rev()
                .find(|w| w[0] == "program")
                .map(|w| w[1].clone());
            if let Some(lbl) = from_program_dir
                && comps.last().map(String::as_str) != Some(lbl.as_str())
            {
                lbl
            } else if crate::image::is_image(romfs) {
                name.strip_suffix(".img").unwrap_or(&name).to_string()
            } else {
                name
            }
        };
        let tag = format!("program/{prog_label}");
        let root = root_paths.len();
        root_paths.push(romfs.to_path_buf());
        root_names.push(tag.clone());
        for e in walk_root(romfs).map_err(SplitError::Input)? {
            files.push(FileRef {
                root,
                rel: format!("{tag}/{}", e.rel),
                loc: e.loc,
            });
        }
    }
    let findex = FileIndex {
        map: files
            .iter()
            .map(|f| ((f.root, f.rel.clone()), f.loc.clone()))
            .collect(),
    };
    // sibling lookups use the path below the root: for a version or DLC root the rels carry the tag, so the index is by those rels as well

    // Tears of the Kingdom's zstd dictionaries: Pack/ZsDic.pack.zs of every version and DLC root (not sibling_roms, matching shader_split.py)
    let mut zdicts: HashMap<u32, Vec<u8>> = HashMap::new();
    for (ri, _) in root_paths[..zdict_roots].iter().enumerate() {
        let tag = &root_names[ri];
        let want = if tag.is_empty() {
            "Pack/ZsDic.pack.zs".to_string()
        } else {
            format!("{tag}/Pack/ZsDic.pack.zs")
        };
        if let Some(loc) = findex.get(ri, &want) {
            let b = loc.open().and_then(|s| s.read_all()).map_err(io)?;
            let m = zs_dicts_from(zstd, &b).map_err(|e| red(e.to_string()))?;
            zdicts.extend(m);
        }
    }
    // (the containers the Python's `*_jobs` plan are all read now: what a reader cannot decode ends the split there, `error::Failure::Unsupported`)

    // ---- first pass: every file; Unity bundles carry type trees, and the Shader trees are collected on the way -------------------
    // the archives the Python plans as jobs of their own come first (`big + files`), their files are not scanned as loose files
    // KIT archives (the rebased engine's `kit_jobs`, after the other planners): the path the Python's messages name a file by is the RomFS argument and the path below it
    let path_of = |f: &FileRef| -> String {
        let tag = &root_names[f.root];
        let below = if tag.is_empty() {
            f.rel.as_str()
        } else {
            f.rel.strip_prefix(&format!("{tag}/")).unwrap_or(&f.rel)
        };
        let root = root_paths[f.root].display().to_string();
        if root.ends_with('/') {
            format!("{root}{below}")
        } else {
            format!("{root}/{below}")
        }
    };
    // the mains of the roots, in their order (the add-on roots come after them), and the newest version's, which add-on content takes
    let mains: Vec<PathBuf> = opts
        .versions
        .iter()
        .chain(programs)
        .map(|(_, m)| m.to_path_buf())
        .collect();
    let latest = opts.versions.len() - 1;
    let env = crate::jobs::PlanEnv {
        mains: &mains,
        nro_dir: opts.nro_dir,
        zstd,
    };
    if is_cancelled(cancel) {
        return Err(SplitError::Cancelled);
    }
    // 100a5f2: Liquid Engine (.idx/.str/.dat), Visual Concepts stores, and IDCL v12 are filtered before the other planners.
    let (liquid_jobs, liquid_taken) = crate::liquid::plan(&files);
    let (vc_jobs, vc_taken) = crate::vc::plan(&files);
    let mut idcl_files: Vec<FileRef> = Vec::new();
    let mut idcl_taken: HashSet<(usize, String)> = HashSet::new();
    let mut res_heads: Vec<Vec<u8>> = Vec::with_capacity(files.len());
    // Halley packs (`version_archive_jobs`): each version uses its own main, DLC uses the newest main.
    let mut halley_jobs: Vec<crate::halley_pack::HalleyJob> = Vec::new();
    let mut halley_taken: HashSet<(usize, String)> = HashSet::new();
    for f in &files {
        let k = (f.root, f.rel.clone());
        let already_taken = vc_taken.contains(&k) || liquid_taken.contains(&k);
        let head = f
            .loc
            .open()
            .and_then(|src| src.read(0, 8))
            .unwrap_or_default();
        if head.as_slice() == crate::idcl::MAGIC.as_slice() {
            idcl_taken.insert(k);
            idcl_files.push(f.clone());
        } else if !already_taken && head.as_slice() == crate::halley_pack::MAGIC.as_slice() {
            let m = mains.get(f.root).unwrap_or(&mains[latest]).clone();
            halley_taken.insert(k);
            halley_jobs.push(crate::halley_pack::HalleyJob {
                file: f.clone(),
                main: m,
            });
        }
        res_heads.push(head);
    }
    let idcl_jobs = crate::idcl::jobs(&idcl_files);
    let (idtech_res_jobs, idtech_res_taken_idx) = crate::idtech_res::plan(&files, &res_heads);
    let idtech_res_taken: HashSet<(usize, String)> = idtech_res_taken_idx
        .into_iter()
        .map(|idx| (files[idx].root, files[idx].rel.clone()))
        .collect();
    let pfiles: Vec<FileRef> = files
        .iter()
        .filter(|f| {
            let k = (f.root, f.rel.clone());
            !vc_taken.contains(&k)
                && !liquid_taken.contains(&k)
                && !idcl_taken.contains(&k)
                && !idtech_res_taken.contains(&k)
                && !halley_taken.contains(&k)
        })
        .cloned()
        .collect();
    let files_all = files;
    let files = pfiles;
    let plan = crate::jobs::plan_env(&files, log, &path_of, &env)?;
    let (kit_jobs, kit_taken) = crate::kit::plan(&files, &path_of)?;
    // Media.Vision's MVGL archives (`mvgl_jobs`, after the CPK jobs and before the Diablo III jobs: `Plan::mvgl_at`) and Falcom's .pka archives (`falcom_pka_jobs`, the Python's last planner)
    let (mvgl_jobs, mvgl_taken) = crate::mvgl::plan(&files, &path_of);
    let (pka_jobs, pka_taken) = crate::falcom::plan(&files);
    // Frostbite's bundles (`fb_jobs`, after the ARH jobs: `Plan::fb_at`) and TT Games' DATs (`tt_jobs`, after the KIT jobs, before Falcom's)
    let (fb_jobs, fb_taken) = crate::frostbite::plan(&files, &path_of)?;
    let (tt_jobs, tt_taken) = crate::ttdat::plan(&files, &path_of)?;
    // 2b67b381: TT Games / Double Eleven .DATNX archives (`dn_jobs`, after the DAT jobs, before Falcom's)
    let (dn_jobs, dn_taken) = crate::datnx::plan(&files, &path_of)?;
    // Snowdrop v43+ WEST .sdftoc archives (Star Wars Outlaws), indexed .mcache shader records
    let (sd_jobs, sd_taken) = crate::snowdrop::plan(&files)?;
    // EA's BIG4 / EASF / chunk / NXSHADER files (`ea_jobs`, after the LINKDATA jobs and before the others); their keys come from their own version's main
    let (mut ea_jobs, ea_taken) = crate::easf::plan(&files, mains.len())?;
    for job in &mut ea_jobs {
        if job.file.root >= mains.len() {
            job.version = latest;
        }
    }
    let ea = crate::easf::EaShared::new(crate::easf::Keyring::new(mains.clone()));
    // Diesel bundles (PAYDAY 2: `bundle_db.blb` + `*_h.bundle` + `*_N.bundle`)
    let (diesel_jobs, diesel_taken) = crate::diesel::plan(&files);
    let (mt_jobs, mt_taken) = crate::metaltech::plan(&files)?;
    let plain: Vec<FileRef> = files
        .iter()
        .filter(|f| {
            let k = (f.root, f.rel.clone());
            !plan.taken.contains(&k)
                && !kit_taken.contains(&k)
                && !mvgl_taken.contains(&k)
                && !pka_taken.contains(&k)
                && !ea_taken.contains(&k)
                && !diesel_taken.contains(&k)
                && !mt_taken.contains(&k)
                && !fb_taken.contains(&k)
                && !tt_taken.contains(&k)
                && !dn_taken.contains(&k)
                && !sd_taken.contains(&k)
        })
        .cloned()
        .collect();
    let mut batches: Vec<Work> = plan.jobs.iter().cloned().map(Work::Special).collect();
    // the planners split.rs runs go to their place in the Python's order, the latest position first so that the earlier ones stay valid (0 <= ea_at <= mvgl_at <= fb_at)
    let (mvgl_at, fb_at) = (plan.mvgl_at, plan.fb_at);
    batches.splice(fb_at..fb_at, fb_jobs.into_iter().map(Work::Frostbite));
    batches.splice(mvgl_at..mvgl_at, mvgl_jobs.into_iter().map(Work::Mvgl));
    let ea_at = plan
        .jobs
        .iter()
        .position(|j| !matches!(j, crate::jobs::Special::Linkdata(..)))
        .unwrap_or(plan.jobs.len());
    batches.splice(ea_at..ea_at, diesel_jobs.into_iter().map(Work::Diesel));
    batches.splice(ea_at..ea_at, ea_jobs.into_iter().map(Work::Ea));
    // `big = liquid + linkdata + halley + mt_jobs + vc_work + ea_work + ...`
    batches.splice(ea_at..ea_at, vc_jobs.into_iter().map(Work::Vc));
    batches.splice(ea_at..ea_at, mt_jobs.into_iter().map(Work::Metaltech));
    batches.splice(ea_at..ea_at, halley_jobs.into_iter().map(Work::Halley));
    batches.splice(0..0, liquid_jobs.into_iter().map(Work::Liquid));
    batches.extend(kit_jobs.into_iter().map(Work::Kit));
    batches.extend(tt_jobs.into_iter().map(Work::Ttdat));
    batches.extend(dn_jobs.into_iter().map(Work::Datnx));
    batches.extend(sd_jobs.into_iter().map(Work::Snowdrop));
    batches.extend(pka_jobs.into_iter().map(Work::Pka));
    batches.extend(idcl_jobs.into_iter().map(Work::Idcl));
    batches.extend(idtech_res_jobs.into_iter().map(Work::IdtechRes));
    batches.extend(
        plain
            .chunks(16)
            .map(|c| Work::Batch(Job { files: c.to_vec() })),
    );
    let nj = opts.jobs.max(1);
    let mut merged = Merged {
        keys: HashMap::new(),
        order: Vec::new(),
        pairs: BTreeSet::new(),
        store: ShaderStore::create(opts.pkg_dir).map_err(io)?,
        old: Vec::new(),
        registered: &registered,
        preferred: HashMap::new(),
    };
    let mcx = make_cx(
        &prof,
        zstd,
        common.as_ref(),
        &empty_trees,
        &empty_dicts,
        log,
        &findex,
        opts.oodle,
        target_nvn2,
    );
    for (uniq, pairs) in results0 {
        merged.add(&mcx, uniq, pairs)?;
    }
    // The Unreal shader archives an add-on brings in its own paks and IoStore containers: the versions' loop above reads the game's only, and the file pass leaves these containers alone. The
    // Python misses them too (`uepak.job` runs per version). The game's copy of a shader wins, as for every add-on (`/aoc/`). An add-on that cannot be read costs its own shaders, not the build
    for (root, romfs) in root_paths.iter().enumerate() {
        let tag = &root_names[root];
        if !tag.starts_with("aoc/") {
            continue;
        }
        if is_cancelled(cancel) {
            return Err(SplitError::Cancelled);
        }
        let Some((_, mainnso)) = opts.versions.last() else {
            break;
        };
        let mine: Vec<&FileRef> = files_all.iter().filter(|f| f.root == root).collect();
        let below = |f: &FileRef| -> String {
            f.rel
                .strip_prefix(&format!("{tag}/"))
                .unwrap_or(&f.rel)
                .to_string()
        };
        let path = |f: &FileRef| format!("{}/{}", romfs.display(), below(f));
        let top = |f: &FileRef| Some(below(f)).filter(|b| !b.contains('/'));
        let missed = || opts.oodle.map_or(0, |o| o.misses());
        let missed_before = missed();
        let read = crate::uepak::archives(&mine, &path, zstd, mainnso, &top, opts.oodle).and_then(
            |archives| {
                let mut found = Vec::new();
                for (nm, sh) in archives {
                    found.extend(
                        crate::uepak::ue_shaders(&sh, &format!("/{tag}/ue_shaders/{nm}")).map_err(
                            |e| match e {
                                Failure::Unsupported(m) => SplitError::Unsupported(m),
                                e => red(e.to_string()),
                            },
                        )?,
                    );
                }
                Ok(found)
            },
        );
        // counted apart: the backend goes on without these shaders when nothing can read them
        if missed() > missed_before {
            mcx.print(&crate::builtin_oodle::addon_misses_line(
                tag,
                missed() - missed_before,
            ));
        }
        let mut found = match read {
            Ok(found) => found,
            Err(SplitError::Cancelled) => return Err(SplitError::Cancelled),
            Err(e) => {
                mcx.print(&format!(
                    "[RED] {tag}: its Unreal shader archives are left out: {e}"
                ));
                continue;
            }
        };
        if let Some(t) = target_nvn2 {
            found.retain(|x| crate::ctl::nvn2_ctl(&x.ctl) == t);
        }
        if found.is_empty() {
            continue;
        }
        romfs_found_any = true;
        uepak_roots_with_shaders.insert(root);
        let mut keys: Vec<String> = Vec::with_capacity(found.len());
        for s in &found {
            keys.push(mcx.skey(&s.ctl, &s.code).map_err(|e| red(e.to_string()))?);
        }
        let pairs = crate::scan::var_pairs_by(
            found.iter().zip(&keys).map(|(s, k)| (s, k.as_str())),
            |_| None,
        );
        merged.add(&mcx, keys.into_iter().zip(found).collect(), pairs)?;
    }
    let mut trees = Trees::new();
    // the scans to make again with the borrowed trees: a file (its index into `files`), or a CPK job's entries that needed a tree (ca4ffed4)
    enum Again {
        File(usize),
        Cpk(crate::cpk::CpkJob),
    }
    let mut defer: Vec<Again> = Vec::new();
    let mut unreadable: Vec<(String, usize)> = Vec::new();
    let mut unreadable_files: HashSet<(usize, String)> = HashSet::new();
    // the files a reader got a shader from (the carving fallback leaves them alone)
    let mut handled: HashSet<(usize, String)> = HashSet::new();
    if !uepak_roots_with_shaders.is_empty() {
        for f in &files_all {
            if uepak_roots_with_shaders.contains(&f.root) {
                let lower = f.rel.to_ascii_lowercase();
                if lower.ends_with(".pak") || lower.ends_with(".utoc") || lower.ends_with(".ucas") {
                    handled.insert((f.root, f.rel.clone()));
                }
            }
        }
    }
    let file_pos: HashMap<(usize, &str), usize> = files
        .iter()
        .enumerate()
        .map(|(i, f)| ((f.root, f.rel.as_str()), i))
        .collect();
    let scan_batch =
        |job: &Work, borrowed: &Trees, zd: &HashMap<u32, Vec<u8>>| -> Result<Results, String> {
            let cx = make_cx(
                &prof,
                zstd,
                common.as_ref(),
                borrowed,
                zd,
                log,
                &findex,
                opts.oodle,
                target_nvn2,
            );
            match job {
                Work::Batch(b) => {
                    let mut out = Vec::with_capacity(b.files.len());
                    for f in &b.files {
                        out.push(scan_file(&cx, f)?);
                    }
                    Ok(out)
                }
                Work::Special(s) => Ok(vec![crate::jobs::scan_special(&cx, s)?]),
                Work::Kit(k) => Ok(vec![crate::kit::scan(&cx, k, &files)?]),
                Work::Mvgl(m) => Ok(vec![crate::mvgl::scan(&cx, m)?]),
                Work::Pka(p) => Ok(vec![crate::falcom::scan(&cx, p)?]),
                Work::Ea(e) => Ok(vec![crate::easf::scan(&cx, e, &ea)?]),
                Work::Frostbite(j) => Ok(vec![crate::frostbite::scan(&cx, j)?]),
                Work::Ttdat(j) => Ok(vec![crate::ttdat::scan(&cx, j)?]),
                Work::Datnx(j) => Ok(vec![crate::datnx::scan(&cx, j)?]),
                Work::Snowdrop(j) => Ok(vec![crate::snowdrop::scan(&cx, j)?]),
                Work::Vc(j) => Ok(vec![crate::vc::scan(&cx, j)?]),
                Work::Liquid(j) => Ok(vec![crate::liquid::scan(&cx, j)?]),
                Work::Halley(j) => Ok(vec![crate::halley_pack::run(&cx, j)?]),
                Work::Idcl(j) => Ok(vec![crate::idcl::run(&cx, j)?]),
                Work::IdtechRes(j) => Ok(vec![crate::idtech_res::run(&cx, j)?]),
                Work::Diesel(j) => Ok(vec![crate::diesel::scan(&cx, j)?]),
                Work::Metaltech(j) => Ok(vec![crate::metaltech::scan(&cx, j)?]),
            }
        };
    let jmv = format!(
        "{};nvn2={}",
        job_memo_version(opts.oodle),
        match target_nvn2 {
            Some(true) => "2",
            Some(false) => "1",
            None => "0",
        }
    );
    let job_key = |kind: &str, fs_: &[FileRef]| -> String {
        let mut parts: Vec<String> = vec![kind.to_string(), jmv.clone()];
        for f in fs_ {
            parts.push(format!("{}:{}:{}", f.root, f.rel, f.loc.len()));
        }
        let refs: Vec<&str> = parts.iter().map(|s| s.as_str()).collect();
        JobMemo::key(&refs)
    };
    {
        let work = |i: usize| -> Result<JobOut, String> {
            let job = &batches[i];
            let key = match job {
                Work::Batch(b) => job_key("scan_batch", &b.files),
                Work::Special(sp) => {
                    let mut parts: Vec<String> = vec!["special".to_string(), jmv.clone()];
                    parts.extend(sp.identity());
                    let refs: Vec<&str> = parts.iter().map(|s| s.as_str()).collect();
                    JobMemo::key(&refs)
                }
                Work::Kit(k) => {
                    let mut parts: Vec<String> = vec!["special".to_string(), jmv.clone()];
                    parts.extend(k.identity());
                    let refs: Vec<&str> = parts.iter().map(|s| s.as_str()).collect();
                    JobMemo::key(&refs)
                }
                Work::Mvgl(m) => {
                    let mut parts: Vec<String> = vec!["special".to_string(), jmv.clone()];
                    parts.extend(m.identity());
                    let refs: Vec<&str> = parts.iter().map(|s| s.as_str()).collect();
                    JobMemo::key(&refs)
                }
                Work::Pka(p) => {
                    let mut parts: Vec<String> = vec!["special".to_string(), jmv.clone()];
                    parts.extend(p.identity());
                    let refs: Vec<&str> = parts.iter().map(|s| s.as_str()).collect();
                    JobMemo::key(&refs)
                }
                Work::Ea(e) => {
                    let mut parts: Vec<String> = vec!["special".to_string(), jmv.clone()];
                    parts.extend(e.identity());
                    let refs: Vec<&str> = parts.iter().map(|s| s.as_str()).collect();
                    JobMemo::key(&refs)
                }
                Work::Frostbite(j) => {
                    let mut parts: Vec<String> = vec!["special".to_string(), jmv.clone()];
                    parts.extend(j.identity());
                    let refs: Vec<&str> = parts.iter().map(|s| s.as_str()).collect();
                    JobMemo::key(&refs)
                }
                Work::Ttdat(j) => {
                    let mut parts: Vec<String> = vec!["special".to_string(), jmv.clone()];
                    parts.extend(j.identity());
                    let refs: Vec<&str> = parts.iter().map(|s| s.as_str()).collect();
                    JobMemo::key(&refs)
                }
                Work::Datnx(j) => {
                    let mut parts: Vec<String> = vec!["special".to_string(), jmv.clone()];
                    parts.extend(j.identity());
                    let refs: Vec<&str> = parts.iter().map(|s| s.as_str()).collect();
                    JobMemo::key(&refs)
                }
                Work::Snowdrop(j) => {
                    let mut parts: Vec<String> = vec!["special".to_string(), jmv.clone()];
                    parts.extend(j.identity());
                    let refs: Vec<&str> = parts.iter().map(|s| s.as_str()).collect();
                    JobMemo::key(&refs)
                }
                Work::Vc(j) => {
                    let mut parts: Vec<String> = vec!["special".to_string(), jmv.clone()];
                    parts.extend(j.identity());
                    let refs: Vec<&str> = parts.iter().map(|s| s.as_str()).collect();
                    JobMemo::key(&refs)
                }
                Work::Liquid(j) => {
                    let mut parts: Vec<String> = vec!["special".to_string(), jmv.clone()];
                    parts.extend(j.identity());
                    let refs: Vec<&str> = parts.iter().map(|s| s.as_str()).collect();
                    JobMemo::key(&refs)
                }
                Work::Halley(j) => {
                    let mut parts: Vec<String> = vec!["special".to_string(), jmv.clone()];
                    parts.extend(j.identity());
                    let refs: Vec<&str> = parts.iter().map(|s| s.as_str()).collect();
                    JobMemo::key(&refs)
                }
                Work::Idcl(j) => {
                    let mut parts: Vec<String> = vec!["special".to_string(), jmv.clone()];
                    parts.extend(j.identity());
                    let refs: Vec<&str> = parts.iter().map(|s| s.as_str()).collect();
                    JobMemo::key(&refs)
                }
                Work::IdtechRes(j) => {
                    let mut parts: Vec<String> = vec!["special".to_string(), jmv.clone()];
                    parts.extend(j.identity());
                    let refs: Vec<&str> = parts.iter().map(|s| s.as_str()).collect();
                    JobMemo::key(&refs)
                }
                Work::Diesel(j) => {
                    let mut parts: Vec<String> = vec!["special".to_string(), jmv.clone()];
                    parts.extend(j.identity());
                    let refs: Vec<&str> = parts.iter().map(|s| s.as_str()).collect();
                    JobMemo::key(&refs)
                }
                Work::Metaltech(j) => {
                    let mut parts: Vec<String> = vec!["special".to_string(), jmv.clone()];
                    parts.extend(j.identity());
                    let refs: Vec<&str> = parts.iter().map(|s| s.as_str()).collect();
                    JobMemo::key(&refs)
                }
            };
            if let Some(m) = &memo
                && let Some((hit, path, spans)) = m.get_with_spans(&key)
            {
                return Ok(JobOut {
                    results: hit,
                    memo_backing: Some((path, spans)),
                });
            }
            let misses_before = opts.oodle.map_or(0, |d| d.misses());
            let mut res: Option<Result<Results, String>> = None;
            gate.run(&mut || res = Some(scan_batch(job, &empty_trees, &zdicts)));
            let results = res.unwrap()?;
            let misses_after = opts.oodle.map_or(0, |d| d.misses());
            let memo_backing = if let Some(m) = &memo
                && misses_after == misses_before
            {
                m.put_with_spans(&key, &results)
            } else {
                None
            };
            Ok(JobOut {
                results,
                memo_backing,
            })
        };
        let mut sink = |i: usize, out: JobOut| -> Result<(), SplitError> {
            let (mut memo_job, mut span_iter) = match out.memo_backing {
                Some((path, all_spans)) => {
                    debug_assert_eq!(all_spans.len(), out.results.len());
                    (Some(PendingMemoJob::new(path)), Some(all_spans.into_iter()))
                }
                None => (None, None),
            };
            for r in out.results {
                let spans = span_iter.as_mut().and_then(Iterator::next);
                let want = want_nvn2(&r.rel, target_nvn2);
                let (r, spans) = filter_with_spans(r, spans, want);
                if !r.uniq.is_empty() {
                    romfs_found_any = true;
                    match (&batches[i], work_file(&batches[i])) {
                        (_, Some(f)) => {
                            handled.insert((f.root, f.rel.clone()));
                        }
                        (Work::Batch(b), None) => {
                            if let Some(f) = b.files.iter().find(|f| f.rel == r.rel) {
                                handled.insert((f.root, f.rel.clone()));
                            }
                        }
                        _ => {}
                    }
                }
                match r.extra {
                    Extra::Defer(t, entries) => {
                        // `DeferredUnity` (34a7b06): its trees are kept, its shaders (a CPK's other entries) merged here, and its scan made again in the second pass
                        for (k, v) in t {
                            trees.insert(k, v);
                        }
                        match (&batches[i], entries) {
                            (Work::Special(crate::jobs::Special::Cpk(j)), Some(es)) => {
                                defer.push(Again::Cpk(crate::cpk::CpkJob {
                                    file: j.file.clone(),
                                    path: j.path.clone(),
                                    entries: es
                                        .iter()
                                        .filter_map(|&e| j.entries.get(e).cloned())
                                        .collect(),
                                }));
                            }
                            (Work::Batch(b), _) => {
                                let p = file_pos.get(&(
                                    b.files
                                        .iter()
                                        .find(|f| f.rel == r.rel)
                                        .map(|f| f.root)
                                        .unwrap_or(0),
                                    r.rel.as_str(),
                                ));
                                if let Some(&p) = p {
                                    defer.push(Again::File(p));
                                }
                            }
                            _ => {}
                        }
                        merged.add_with_memo(
                            &mcx,
                            r.uniq,
                            r.pairs,
                            spans.as_deref(),
                            memo_job.as_mut(),
                        )?;
                    }
                    Extra::Trees(t) => {
                        for (k, v) in t {
                            trees.insert(k, v);
                        }
                        merged.add_with_memo(
                            &mcx,
                            r.uniq,
                            r.pairs,
                            spans.as_deref(),
                            memo_job.as_mut(),
                        )?;
                    }
                    Extra::Unreadable { why, count } => {
                        unreadable.push((why, count));
                        match (&batches[i], work_file(&batches[i])) {
                            (_, Some(f)) => {
                                unreadable_files.insert((f.root, f.rel.clone()));
                            }
                            (Work::Batch(b), None) => {
                                if let Some(f) = b.files.iter().find(|f| f.rel == r.rel) {
                                    unreadable_files.insert((f.root, f.rel.clone()));
                                }
                            }
                            _ => {}
                        }
                        // an Unreal pak job keeps the shaders of the packages that read (`lost or trees`): the others' results carry none
                        merged.add_with_memo(
                            &mcx,
                            r.uniq,
                            r.pairs,
                            spans.as_deref(),
                            memo_job.as_mut(),
                        )?;
                    }
                }
            }
            Ok(())
        };
        run_pool(nj, batches.len(), &work, &mut sink, log, true, cancel)?;
    }
    for n in ea.notes() {
        log(&n);
    }
    if is_cancelled(cancel) {
        return Err(SplitError::Cancelled);
    }
    // ---- second pass: Unity serialized files without type trees are scanned again with the borrowed trees -------------------------
    if !defer.is_empty() {
        // a hash no bundle supplied takes the layout unityfs.py has for it (KNOWN_TREES); only here, so files a bundle lends a tree to keep their place in the tables
        for (k, node) in unity::known_trees() {
            trees.entry(k).or_insert(Some(node));
        }
        let borrowed = &trees;
        let again = &defer;
        let work = |i: usize| -> Result<JobOut, String> {
            let key = match &again[i] {
                Again::File(p) => job_key("scan_file", std::slice::from_ref(&files[*p])),
                Again::Cpk(j) => {
                    let mut parts: Vec<String> = vec!["again".to_string(), jmv.clone()];
                    parts.extend(j.identity());
                    let refs: Vec<&str> = parts.iter().map(|s| s.as_str()).collect();
                    JobMemo::key(&refs)
                }
            };
            if let Some(m) = &memo
                && let Some((hit, path, spans)) = m.get_with_spans(&key)
            {
                return Ok(JobOut {
                    results: hit,
                    memo_backing: Some((path, spans)),
                });
            }
            let misses_before = opts.oodle.map_or(0, |d| d.misses());
            let mut res: Option<Result<Results, String>> = None;
            gate.run(&mut || {
                let cx = make_cx(
                    &prof,
                    zstd,
                    common.as_ref(),
                    borrowed,
                    &zdicts,
                    log,
                    &findex,
                    opts.oodle,
                    target_nvn2,
                );
                res = Some(match &again[i] {
                    Again::File(p) => scan_file(&cx, &files[*p]).map(|r| vec![r]),
                    Again::Cpk(j) => {
                        crate::jobs::scan_special(&cx, &crate::jobs::Special::Cpk(j.clone()))
                            .map(|r| vec![r])
                    }
                });
            });
            let results = res.unwrap()?;
            let misses_after = opts.oodle.map_or(0, |d| d.misses());
            let memo_backing = if let Some(m) = &memo
                && misses_after == misses_before
            {
                m.put_with_spans(&key, &results)
            } else {
                None
            };
            Ok(JobOut {
                results,
                memo_backing,
            })
        };
        let mut sink = |i: usize, out: JobOut| -> Result<(), SplitError> {
            let (mut memo_job, mut span_iter) = match out.memo_backing {
                Some((path, all_spans)) => {
                    debug_assert_eq!(all_spans.len(), out.results.len());
                    (Some(PendingMemoJob::new(path)), Some(all_spans.into_iter()))
                }
                None => (None, None),
            };
            for r in out.results {
                let spans = span_iter.as_mut().and_then(Iterator::next);
                let want = want_nvn2(&r.rel, target_nvn2);
                let (r, spans) = filter_with_spans(r, spans, want);
                let f = match &again[i] {
                    Again::File(p) => &files[*p],
                    Again::Cpk(j) => &j.file,
                };
                if !r.uniq.is_empty() {
                    romfs_found_any = true;
                    handled.insert((f.root, f.rel.clone()));
                }
                match r.extra {
                    Extra::Defer(..) => {
                        return Err(red(format!(
                            "{}: Unity serialized file without type trees, and no bundle has a Shader type tree of the same hash to borrow",
                            r.rel
                        )));
                    }
                    Extra::Unreadable { why, count } => {
                        unreadable.push((why, count));
                        unreadable_files.insert((f.root, f.rel.clone()));
                    }
                    Extra::Trees(_) => merged.add_with_memo(
                        &mcx,
                        r.uniq,
                        r.pairs,
                        spans.as_deref(),
                        memo_job.as_mut(),
                    )?,
                }
            }
            Ok(())
        };
        run_pool(nj, again.len(), &work, &mut sink, log, false, cancel)?;
    }
    if is_cancelled(cancel) {
        return Err(SplitError::Cancelled);
    }
    // ---- the format readers installed over the air, on the files no built-in reader recognises (readers.rs) ----------------------------------------------------
    let ota_jobs = opts
        .readers
        .map_or(Vec::new(), |set| crate::readers::plan(set, &plain, &findex));
    // the readers that ran and whether they were offered members, for the record's row
    let mut ota_tried = BTreeSet::new();
    if let (Some(set), false) = (opts.readers, ota_jobs.is_empty()) {
        let cx = || {
            make_cx(
                &prof,
                zstd,
                common.as_ref(),
                &empty_trees,
                &zdicts,
                log,
                &findex,
                opts.oodle,
                target_nvn2,
            )
        };
        let (found, tried) = readers_pass(
            (set, &ota_jobs),
            &cx,
            (memo.as_ref(), &jmv),
            (gate, nj, cancel, log),
            (&mcx, &mut merged),
        )?;
        ota_tried = tried;
        for (job, r) in ota_jobs.iter().zip(found) {
            let k = (job.file.root, job.file.rel.clone());
            match r {
                Ok(true) => {
                    romfs_found_any = true;
                    handled.insert(k);
                }
                Ok(false) => {}
                Err(why) => {
                    // each share of a file's loop refuses it: one file
                    if unreadable_files.insert(k) {
                        unreadable.push((why, 1));
                    }
                }
            }
        }
    }
    if !unreadable.is_empty() {
        log(&format!(
            "[RED] {} file(s) could not be read, their shaders are left out (first: {})",
            unreadable.iter().map(|u| u.1).sum::<usize>(),
            unreadable[0].0
        ));
    }
    let n_unreadable = unreadable.iter().map(|u| u.1).sum::<usize>();
    // ---- the carving fallback: the files no reader got a shader from, searched by their bytes (carve.rs) ------------------------------------------------
    match opts.carve.mode() {
        CarveMode::Always(lim) => {
            let env = CarveEnv {
                prof: &prof,
                zstd,
                common: common.as_ref(),
                zdicts: &zdicts,
                findex: &findex,
                gate,
                log,
                nj,
                cancel,
            };
            // every file, as the fallback mode: `files` left out the Visual Concepts stores (taken by their reader), so a store that reader got nothing
            // from was never carved; one it got shaders from is in `handled`
            carve_pass(&lim, &files_all, &handled, None, &env, &mcx, &mut merged)?;
        }
        CarveMode::Fallback(lim) => {
            // a collection: what another program's readers found says nothing of the files of one in which they found none, searched as a game alone would be
            let silent = silent_programs(
                &files_all,
                opts.versions.len(),
                programs.len(),
                handled
                    .iter()
                    .map(|(root, _)| *root)
                    .chain(uepak_roots_with_shaders.iter().copied()),
            );
            let mut searched = unreadable_files.clone();
            searched.extend(silent.iter().cloned());
            let run_only: Option<Option<&HashSet<(usize, String)>>> = if !romfs_found_any {
                log(
                    "carve: no known RomFS shader format matched — falling back to byte-level detection",
                );
                Some(None)
            } else if !searched.is_empty() {
                if !unreadable_files.is_empty() {
                    log(&format!(
                        "carve: {} unreadable file(s) — falling back to byte-level detection on them",
                        unreadable_files.len()
                    ));
                }
                if !silent.is_empty() {
                    log(&format!(
                        "carve: {} file(s) of program(s) no reader found a shader in — falling back to byte-level detection on them",
                        silent.len()
                    ));
                }
                Some(Some(&searched))
            } else {
                None
            };
            if let Some(only) = run_only {
                let env = CarveEnv {
                    prof: &prof,
                    zstd,
                    common: common.as_ref(),
                    zdicts: &zdicts,
                    findex: &findex,
                    gate,
                    log,
                    nj,
                    cancel,
                };
                carve_pass(&lim, &files_all, &handled, only, &env, &mcx, &mut merged)?;
            }
        }
        CarveMode::Off => {}
    }
    if is_cancelled(cancel) {
        return Err(SplitError::Cancelled);
    }
    // play captures (ae5d8f51): game files, boot captures and add-ons keep any key they share with them
    let mut play_pairs: Vec<Pair> = Vec::new();
    if let Some(m) = opts.glslc_play {
        let (played, pp) = glslc_play(&mcx, m, log)?;
        merged.add(&mcx, played, vec![])?;
        play_pairs = pp;
    }

    // ---- pairs --------------------------------------------------------------------------------------------------------------------
    let per_src = merged.finish_preferred(&prof);
    let Merged {
        keys,
        pairs: mut all_pairs,
        mut store,
        ..
    } = merged;
    // `any(k in keys and keys[k][0].startswith('/glslc_play/') for k in pair[:3])`: the tuple's first three items (a tag, or a mesh triple's pixel key, is the third)
    all_pairs.extend(play_pairs.into_iter().filter(|p| {
        let third = match p.kind {
            PairKind::Var => None,
            PairKind::Mesh => Some(&p.c),
            _ => None, // the tag ('prog', 'cover', 'geo') is no key
        };
        [Some(&p.a), Some(&p.b), third].iter().flatten().any(|k| {
            keys.get(*k)
                .is_some_and(|h| h.label.starts_with("/glslc_play/"))
        })
    }));
    let of = |kind: PairKind| -> BTreeSet<(String, String)> {
        all_pairs
            .iter()
            .filter(|p| p.kind == kind)
            .map(|p| (p.a.clone(), p.b.clone()))
            .collect()
    };
    // the mesh triples (mesh_pairs.tsv, 685d2aec) and the vertex / geometry pairs (geo_pairs.tsv, 610baa4d) go to their own tables
    let mesh: BTreeSet<(String, String, String)> = all_pairs
        .iter()
        .filter(|p| p.kind == PairKind::Mesh)
        .map(|p| (p.a.clone(), p.b.clone(), p.c.clone()))
        .collect();
    let geo = of(PairKind::Geo);
    let mut prog = of(PairKind::Prog);
    let mut pso_cover = of(PairKind::Cover);
    let pairs = of(PairKind::Var);
    prog = prog.difference(&pairs).cloned().collect();
    // faf91a9d: the legacy Unity pass-input covers stay apart from the real pairs (`pso_cover -= pairs | prog`)
    pso_cover.retain(|x| !pairs.contains(x) && !prog.contains(x));
    // the single-stage covers (`sp_cover = sp - pairs`), written under their own comment line
    let mut sp_cover: BTreeSet<(String, String)> = BTreeSet::new();
    // separable_pairs(keys, pairs | prog): single-stage programs and unpaired single-stage BNSH shaders
    let mut paired_vs: HashSet<&str> = HashSet::new();
    let mut paired_ps: HashSet<&str> = HashSet::new();
    for (v, p) in pairs.iter().chain(prog.iter()) {
        paired_vs.insert(v.as_str());
        paired_ps.insert(p.as_str());
    }
    let single: Vec<&String> = keys
        .iter()
        .filter(|(k, s)| {
            s.st == St::Vs
                && SINGLE_STAGE.iter().any(|x| s.label.contains(x))
                && !s.label.contains("#var")
                && !(!s.label.starts_with("main")
                    && s.label.contains("#NXSH@")
                    && paired_vs.contains(k.as_str()))
        })
        .map(|(k, _)| k)
        .collect();
    let mut sp: BTreeSet<(String, String)> = BTreeSet::new();
    let mut cover: Vec<String> = Vec::new();
    if !single.is_empty() {
        let mut ins: BTreeMap<&str, u32> = BTreeMap::new();
        for (k, s) in keys.iter().filter(|(_, s)| s.st == St::Ps) {
            let mask = s
                .ps_inputs
                .ok_or_else(|| red("IndexError: index out of range"))?;
            ins.insert(k.as_str(), mask);
        }
        cover = crate::scan::pixel_cover_of_masks(&ins);
        for v in &single {
            for p in &cover {
                sp.insert(((*v).clone(), p.clone()));
            }
        }
    }
    let mut by_var: HashMap<&str, Vec<(St, &str)>> = HashMap::new();
    for (k, s) in &keys {
        if s.label.contains("#BNSH@") && s.label.contains("#var") {
            by_var
                .entry(s.label.as_str())
                .or_default()
                .push((s.st, k.as_str()));
        }
    }
    for st_keys in by_var.values() {
        let has_ps = st_keys.iter().any(|(st, _)| *st == St::Ps);
        let has_vs_or_ms = st_keys.iter().any(|(st, _)| matches!(st, St::Vs | St::Ms));
        if has_ps && has_vs_or_ms {
            for &(st, k) in st_keys {
                if st == St::Vs {
                    paired_vs.insert(k);
                } else if st == St::Ps {
                    paired_ps.insert(k);
                }
            }
        }
    }
    let single_set: HashSet<&str> = single.iter().map(|k| k.as_str()).collect();
    let bnsh_vs: Vec<&String> = keys
        .iter()
        .filter(|(k, s)| {
            s.st == St::Vs
                && s.label.contains("#BNSH@")
                && !paired_vs.contains(k.as_str())
                && !single_set.contains(k.as_str())
        })
        .map(|(k, _)| k)
        .collect();
    let bnsh_ps_keys: Vec<(&String, &Held)> = keys
        .iter()
        .filter(|(k, s)| {
            s.st == St::Ps && s.label.contains("#BNSH@") && !paired_ps.contains(k.as_str())
        })
        .collect();
    if !bnsh_vs.is_empty() && !bnsh_ps_keys.is_empty() {
        let mut ins: BTreeMap<&str, u32> = BTreeMap::new();
        for (k, s) in bnsh_ps_keys {
            let mask = s
                .ps_inputs
                .ok_or_else(|| red("IndexError: index out of range"))?;
            ins.insert(k.as_str(), mask);
        }
        let bnsh_cover = crate::scan::pixel_cover_of_masks(&ins);
        for v in &bnsh_vs {
            for p in &bnsh_cover {
                sp.insert(((*v).clone(), p.clone()));
            }
        }
        for c in bnsh_cover {
            if !cover.contains(&c) {
                cover.push(c);
            }
        }
    }
    let sp_vs_count = sp
        .iter()
        .map(|(v, _)| v.as_str())
        .collect::<BTreeSet<_>>()
        .len();
    for x in sp {
        if !pairs.contains(&x) {
            sp_cover.insert(x);
        }
    }
    if !cover.is_empty() {
        log(&format!(
            "single-stage programs: {} vertex shaders are paired with a cover of {} pixel shader(s) ({})",
            thousands(sp_vs_count),
            cover.len(),
            cover.join(" ")
        ));
    }

    if is_cancelled(cancel) {
        return Err(SplitError::Cancelled);
    }
    // ---- the package: one record per key, sorted -------------------------------------------------------------------------------------
    fs::create_dir_all(opts.pkg_dir).map_err(io)?;
    for e in fs::read_dir(opts.pkg_dir).map_err(io)? {
        let e = e.map_err(io)?;
        if e.file_name().to_string_lossy().ends_with(".bin") {
            let _ = fs::remove_file(e.path());
        }
    }
    // sorted by (group, label, key): each shader's group is found once (`prof.group` is a scan of the profile's groups), not twice per comparison
    let mut order: Vec<(&str, &String, &Held)> = keys
        .iter()
        .map(|(k, h)| (prof.group(&h.label), k, h))
        .collect();
    order.sort_by(|a, b| (a.0, &a.2.label, a.1).cmp(&(b.0, &b.2.label, b.1)));
    let mut writers: HashMap<String, std::io::BufWriter<fs::File>> = HashMap::new();
    let mut counts: HashMap<String, usize> = HashMap::new();
    let mut rows: Vec<(String, usize, &'static str, &str, &str)> = Vec::with_capacity(order.len());
    let mut bytes: Vec<u8> = Vec::new();
    let mut stat: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut facts: BTreeMap<String, serde_json::Value> = BTreeMap::new();
    let write_result = (|| -> Result<(), SplitError> {
        for (group, key, s) in &order {
            let name = format!("{}_{}.bin", s.st.short(), group);
            let (ctl, code) = store.read(s.loc, &mut bytes).map_err(io)?;
            let rec = record(key, ctl, code).map_err(red)?;
            let idx = counts.entry(name.clone()).or_insert(0);
            rows.push((
                name.clone(),
                *idx,
                s.st.name(),
                key.as_str(),
                s.label.as_str(),
            ));
            *idx += 1;
            if !writers.contains_key(&name) {
                let f = fs::File::create(opts.pkg_dir.join(&name)).map_err(io)?;
                writers.insert(name.clone(), std::io::BufWriter::with_capacity(1 << 20, f));
            }
            writers
                .get_mut(&name)
                .unwrap()
                .write_all(&rec)
                .map_err(io)?;
            *stat.entry(s.st.short()).or_insert(0) += 1;
            if s.st == St::Cs {
                // NVN2: the thread group at +0x58; shared memory taken from +0x64
                let ([x, y, z], sh) = compute_facts(ctl)
                    .map_err(|e| red(format!("compute shader {key}: control {e} ({})", s.label)))?;
                facts.insert(
                    (*key).clone(),
                    serde_json::json!({"local": [x, y, z], "shared": sh}),
                );
            }
        }
        for (_, mut w) in writers.drain() {
            w.flush().map_err(io)?;
        }
        Ok(())
    })();
    let spill_bytes = store.spill_bytes();
    drop(store);
    if let Err(e) = write_result {
        // the Python writes nothing when a record cannot be cut: do not leave half a package behind
        drop(writers);
        for n in counts.keys() {
            let _ = fs::remove_file(opts.pkg_dir.join(n));
        }
        return Err(e);
    }

    // ---- the tables ------------------------------------------------------------------------------------------------------------------
    fs::create_dir_all(opts.tables_dir).map_err(io)?;
    let any = |pred: &dyn Fn(&str) -> bool| rows.iter().any(|r| pred(r.4));
    let unity_shader = |w: &str| {
        w.contains("#var")
            && !w.contains("#HCPS@")
            && !w.contains("#PMAP@")
            && !w.contains("#BNSH@")
            && !w.contains("#MSHD#")
            && !w.contains("#SDF#")
            && !w.contains("#GLSLC@")
            && !w.contains("#SNVN@")
            && !w.contains("#NVN2@")
            && !w.contains("#BSHD#")
    };
    let kinds: Vec<&str> = [
        (
            "BNSH / BAHS",
            any(&|w| w.contains("#BNSH@") || w.contains("#BAHS@")),
        ),
        ("Monolith HCPS / SLCT", any(&|w| w.contains("#HCPS@"))),
        ("Unity Shader", any(&unity_shader)),
        ("Retro Studios SNVN", any(&|w| w.contains("#SNVN@"))),
        ("Retro Studios NVN2", any(&|w| w.contains("#NVN2@"))),
        ("phx PMAP", any(&|w| w.contains("#PMAP@"))),
        ("MSHD", any(&|w| w.contains("#MSHD#"))),
        ("GLSLC", any(&|w| w.contains("#GLSLC@"))),
        ("RE Engine SDF", any(&|w| w.contains("#SDF#"))),
        ("MT Framework SPK", any(&|w| w.contains("#MTSPK@"))),
        ("MonoGame MGFX", any(&|w| w.contains("#MGFX@"))),
        (
            "PlatinumGames shader objects",
            any(&|w| w.contains("#PGSO")),
        ),
        (
            "Snowdrop shader objects",
            any(&|w| w.contains("#SNOWDROP@")),
        ),
        ("Liquid Engine shaders", any(&|w| w.contains("#LIQUID@"))),
        ("Saber shader caches", any(&|w| w.contains("#SDC@"))),
        ("Larian BSHD", any(&|w| w.contains("#BSHD#"))),
        ("Needle", any(&|w| w.contains("#NEEDLE@"))),
        ("Visual Concepts ZIP shaders", any(&|w| w.contains("#VC@"))),
        (
            "Unreal Engine shader code archives",
            any(&|w| w.contains("#UE")),
        ),
        ("Media.Vision NXSH", any(&|w| w.contains("#NXSH@"))),
        ("Telltale effect packs", any(&|w| w.contains("#TTFX@"))),
        ("format readers", any(&|w| w.contains(crate::readers::TAG))),
    ]
    .iter()
    .filter(|(_, hit)| *hit)
    .map(|(k, _)| *k)
    .collect();
    let t = |n: &str| opts.tables_dir.join(n);
    // each table is written whole or not at all (`<name>.part`, then renamed over it): the old one stays when this run cannot finish it (review r2, N7)
    write_atomic(&t("shader_map.tsv"), |f| {
        writeln!(f, "# kind: evidence  {} ({} in RomFS + main) \u{2192} control section + code area keys (dm/gfx/tools/shader_split.py)", prof.note, kinds.join(" / "))?;
        writeln!(f, "# column 5 records where each key first appears, a copy in the game before one in an add-on; no PC shader pairing supplied")?;
        writeln!(f, "package\tindex\tstage\tdm_ctl_sha16\tsource")?;
        for r in &rows {
            writeln!(f, "{}\t{}\t{}\t{}\t{}", r.0, r.1, r.2, r.3, r.4)?;
        }
        Ok(())
    })
    .map_err(io)?;
    // Hand-written facts the machine code cannot give (the profile's shader_facts_manual.tsv, same row format) are merged over the generated ones
    if prof.manual_facts.exists() {
        let text = fs::read_to_string(&prof.manual_facts).map_err(io)?;
        for ln in text.lines() {
            if ln.trim().is_empty() || ln.starts_with('#') {
                continue;
            }
            let (k, v) = ln.split_once('\t').ok_or_else(|| {
                red(format!(
                    "{}: a facts row without a tab: {ln:?}",
                    prof.manual_facts.display()
                ))
            })?;
            let add: serde_json::Value = serde_json::from_str(v)
                .map_err(|e| red(format!("{}: {k}: {e}", prof.manual_facts.display())))?;
            let mut base = facts
                .get(k)
                .cloned()
                .unwrap_or_else(|| serde_json::json!({}));
            if let (Some(b), Some(a)) = (base.as_object_mut(), add.as_object()) {
                for (kk, vv) in a {
                    b.insert(kk.clone(), vv.clone());
                }
            }
            facts.insert(k.to_string(), base);
        }
    }
    write_atomic(&t("shader_facts.tsv"), |f| {
        writeln!(f, "# Answer table for translation queries (generated by dm/gfx/tools/shader_split.py, do not edit): key <TAB> fact JSON. No PC shader pairing supplied: only the thread group / shared memory of compute shaders (taken from the control section); other queries get the translator defaults")?;
        for (k, v) in &facts {
            writeln!(f, "{k}\t{}", crate::pyjson::compact_sorted(v))?;
        }
        Ok(())
    })
    .map_err(io)?;
    write_atomic(&t("shader_pairs.tsv"), |f| {
        writeln!(f, "# kind: evidence  vertex / pixel shader pairs within BNSH variations (generated by dm/gfx/tools/shader_split.py, do not edit): vertex key <TAB> pixel key")?;
        for (a, b) in &pairs {
            writeln!(f, "{a}\t{b}")?;
        }
        if !sp_cover.is_empty() {
            writeln!(f, "# cover: single-stage padding pairs (for vertex output padding only; skipped by pso_offline.py and pso_prebuild)")?;
            for (a, b) in &sp_cover {
                writeln!(f, "{a}\t{b}")?;
            }
        }
        Ok(())
    })
    .map_err(io)?;
    write_atomic(&t("pso_pairs.tsv"), |f| {
        writeln!(f, "# kind: evidence  supplemental vertex / pixel shader pairs (BAHS program variations and legacy Unity pass-input covers) for vertex output padding and the pipeline prebuild (generated by dm/gfx/tools/shader_split.py, do not edit): vertex key <TAB> pixel key")?;
        for (a, b) in &prog {
            writeln!(f, "{a}\t{b}")?;
        }
        if !pso_cover.is_empty() {
            writeln!(f, "# cover: legacy Unity pass-input padding pairs (for vertex output padding only; skipped by pso_offline.py and pso_prebuild)")?;
            for (a, b) in &pso_cover {
                writeln!(f, "{a}\t{b}")?;
            }
        }
        Ok(())
    })
    .map_err(io)?;
    // beside the pair table: geo_pairs.tsv and mesh_pairs.tsv (var_pairs; 610baa4d, 685d2aec)
    write_atomic(&t("geo_pairs.tsv"), |f| {
        writeln!(f, "# kind: evidence  vertex / geometry shader pairs within shader variations, for mesh libraries (generated by dm/gfx/tools/shader_split.py, do not edit): vertex key <TAB> geometry key")?;
        for (a, b) in &geo {
            writeln!(f, "{a}\t{b}")?;
        }
        Ok(())
    })
    .map_err(io)?;
    write_atomic(&t("mesh_pairs.tsv"), |f| {
        writeln!(f, "# kind: evidence  task / mesh / pixel shader triples within shader variations, for mesh pipeline bases (generated by dm/gfx/tools/shader_split.py, do not edit): M <TAB> task key (or -) <TAB> mesh key <TAB> pixel key (or -)")?;
        for (a, b, c) in &mesh {
            writeln!(f, "M\t{a}\t{b}\t{c}")?;
        }
        Ok(())
    })
    .map_err(io)?;
    let mut ps: Vec<(String, i64)> = per_src;
    ps.sort_by_key(|a| std::cmp::Reverse(a.1)); // Counter.most_common(): by count, ties in insertion order (a stable sort)
    log(&format!(
        "shaders: {} ({}); sources {}; compute shader answers {} rows; variation pairs {}{}",
        rows.len(),
        stat.iter()
            .map(|(s, n)| format!("{} {}", St::from_short(s).unwrap().name(), n))
            .collect::<Vec<_>>()
            .join(", "),
        ps.iter()
            .map(|(g, n)| format!("{g} {n}"))
            .collect::<Vec<_>>()
            .join(", "),
        facts.len(),
        pairs.len(),
        if sp_cover.is_empty() {
            String::new()
        } else {
            format!(" (+ {} cover)", sp_cover.len())
        }
    ));
    // which readers this game needed (record.rs): written only for a split that finished
    if let Some(path) = opts.record {
        // every top-level file, the Visual Concepts stores too (their reader is in `uses` through its labels)
        let mut rec = crate::record::classify_files(&files_all);
        rec.uses.insert("generic".into()); // main is scanned by the generic readers
        rec.add_labels(rows.iter().map(|r| r.4));
        let mut text = rec.text();
        if let Some(set) = opts.readers {
            // no row for a game no reader is concerned by: its record is the one it had without them
            let row = crate::readers::row(set, &ota_jobs, &ota_tried, &rec, &files_all);
            if !row.is_empty() {
                text.push_str(&format!("ota\t{row}\n"));
            }
        }
        write_atomic(path, |f| f.write_all(text.as_bytes())).map_err(io)?;
    }
    let (reused, ran) = memo
        .as_ref()
        .map(|m| {
            (
                m.hits.load(Ordering::Relaxed),
                m.runs.load(Ordering::Relaxed),
            )
        })
        .unwrap_or((0, 0));
    Ok((
        SplitStats {
            shaders: rows.len(),
            jobs_reused: reused,
            jobs_ran: ran,
            unreadable: n_unreadable,
            by_stage: stat
                .iter()
                .map(|(s, n)| (St::from_short(s).unwrap().name().to_string(), *n))
                .collect(),
        },
        spill_bytes,
    ))
}

/// What a run of the format readers needs of the split: the gate, the threads, the stop request, the log
type Pool<'e> = (
    &'e dyn JobGate,
    usize,
    Option<&'e (dyn Fn() -> bool + Send + Sync)>,
    &'e (dyn Fn(&str) + Sync),
);

/// The jobs of the format readers ([`crate::readers::plan`]), memoised and merged in order like the others. For each job: did it give a shader, or why it could not be read. And the
/// words of every job's [`crate::readers::scan`].
#[allow(clippy::type_complexity)] // two lists, read where they come back
fn readers_pass<'a>(
    (set, jobs): (&crate::readers::Readers, &[crate::readers::Job]),
    make: &(dyn Fn() -> Ctx<'a> + Sync),
    (memo, version): (Option<&JobMemo>, &str),
    (gate, nj, cancel, log): Pool<'_>,
    (mcx, merged): (&Ctx<'_>, &mut Merged<'_>),
) -> Result<(Vec<Result<bool, String>>, BTreeSet<String>), SplitError> {
    let work = |i: usize| -> Result<JobOut, String> {
        let mut parts = jobs[i].identity(set);
        parts.push(version.to_string());
        let refs: Vec<&str> = parts.iter().map(String::as_str).collect();
        let key = JobMemo::key(&refs);
        if let Some((hit, path, spans)) = memo.and_then(|m| m.get_with_spans(&key)) {
            return Ok(JobOut {
                results: hit,
                memo_backing: Some((path, spans)),
            });
        }
        let mut results = Vec::new();
        gate.run(&mut || {
            let (found, tried, open) =
                crate::readers::scan(&make(), set, &jobs[i], &|| is_cancelled(cancel));
            // the memo keeps results: what was tried goes as the name of a second one, the stages a share hands on as its shaders
            let mut second = FileResult::empty(&tried);
            second.uniq = open;
            results = vec![found, second];
        });
        // a stopped reader is no result
        let memo_backing = memo
            .filter(|_| !is_cancelled(cancel))
            .and_then(|m| m.put_with_spans(&key, &results));
        Ok(JobOut {
            results,
            memo_backing,
        })
    };
    let (mut out, mut shaders) = (Vec::new(), 0);
    let mut tried = BTreeSet::new();
    // the stages the shares of the file in hand named as programs
    let mut open = crate::readers::Open::new();
    let mut sink = |i: usize, job: JobOut| -> Result<(), SplitError> {
        let (mut memo_job, spans) = match job.memo_backing {
            Some((path, spans)) => (Some(PendingMemoJob::new(path)), spans.into_iter().next()),
            None => (None, None),
        };
        let mut results = job.results.into_iter();
        let Some(r) = results.next() else {
            out.push(Ok(false));
            return Ok(());
        };
        let want = want_nvn2(&r.rel, mcx.target_nvn2);
        if let Some(t) = results.next() {
            tried.extend(t.rel.split_whitespace().map(String::from));
            open.extend(
                t.uniq
                    .into_iter()
                    .filter(|(_, s)| want.is_none_or(|w| crate::ctl::nvn2_ctl(&s.ctl) == w)),
            );
        }
        let (r, spans) = filter_with_spans(r, spans, want);
        shaders += r.uniq.len();
        out.push(match &r.extra {
            Extra::Unreadable { why, .. } => Err(why.clone()),
            _ => Ok(!r.uniq.is_empty()),
        });
        merged.add_with_memo(mcx, r.uniq, r.pairs, spans.as_deref(), memo_job.as_mut())?;
        if jobs[i].closes_file() && !open.is_empty() {
            merged.add(mcx, Vec::new(), crate::readers::pairs_of_shares(&open))?;
            open.clear();
        }
        Ok(())
    };
    run_pool(nj, jobs.len(), &work, &mut sink, log, false, cancel)?;
    let files: BTreeSet<&str> = jobs.iter().map(|j| j.file.rel.as_str()).collect();
    log(&format!(
        "format readers: {} file(s) no built-in reader knows were read, {} shader(s) found",
        files.len(),
        thousands(shaders)
    ));
    Ok((out, tried))
}

/// A carved file's result: the shaders that are new to the file, their pairs, and what the carve cost
type Carved = (Vec<(String, Shader)>, Vec<Pair>, CarveStats);

/// what the carving pass shares with the split
struct CarveEnv<'e> {
    prof: &'e Profile,
    zstd: &'e dyn Zstd,
    common: Option<&'e HashMap<u32, String>>,
    zdicts: &'e HashMap<u32, Vec<u8>>,
    findex: &'e FileIndex,
    gate: &'e dyn JobGate,
    log: &'e (dyn Fn(&str) + Sync),
    nj: usize,
    cancel: Option<&'e (dyn Fn() -> bool + Send + Sync)>,
}

/// The carving fallback over the files no reader got a shader from. Which files and how much of each is decided before anything is read, from sizes alone (so the same files are carved
/// whatever the threads do): a file is left when its head says it is media, and when the game's budget (`per_game_scan`) has no room for its capped size (smaller files after it may still fit).
/// The carved shaders go in only when their key is not in the split already, labelled `carve:/<file>@<offset>...`; a file whose carve cannot be keyed is left (and named).
fn carve_pass(
    lim: &CarveLimits,
    files: &[FileRef],
    handled: &HashSet<(usize, String)>,
    only_files: Option<&HashSet<(usize, String)>>,
    env: &CarveEnv<'_>,
    mcx: &Ctx<'_>,
    merged: &mut Merged<'_>,
) -> Result<(), SplitError> {
    let t0 = Instant::now();
    let (mut planned, mut over_budget, mut media) = (0u64, 0usize, 0usize);
    let mut cands: Vec<&FileRef> = Vec::new();
    for f in files {
        if is_cancelled(env.cancel) {
            return Err(SplitError::Cancelled);
        }
        let n = f.loc.len();
        let key = (f.root, f.rel.clone());
        if let Some(only) = only_files
            && !only.contains(&key)
        {
            continue;
        }
        if n < 0x40 || handled.contains(&key) {
            continue;
        }
        if f.loc
            .open()
            .and_then(|s| s.read(0, 16))
            .is_ok_and(|h| is_media(&h))
        {
            media += 1;
            continue;
        }
        let take = n.min(lim.per_file_scan);
        if planned + take > lim.per_game_scan {
            over_budget += 1;
            continue;
        }
        planned += take;
        cands.push(f);
    }
    let chunks: Vec<&[&FileRef]> = cands.chunks(8).collect();
    let empty_trees = Trees::new();
    let log = env.log;
    let target_nvn2 = mcx.target_nvn2;
    let work = |i: usize| -> Result<Vec<Carved>, String> {
        let mut res: Option<Vec<Carved>> = None;
        env.gate.run(&mut || {
            let cx = make_cx(
                env.prof,
                env.zstd,
                env.common,
                &empty_trees,
                env.zdicts,
                log,
                env.findex,
                None,
                target_nvn2,
            );
            let mut out = Vec::new();
            for f in chunks[i] {
                let Ok(src) = f.loc.open() else { continue };
                let c = carve_source(&cx, &src, &f.rel, lim);
                let mut stats = c.stats;
                if c.shaders.is_empty() {
                    out.push((Vec::new(), Vec::new(), stats));
                    continue;
                }
                match crate::scan::finish(&cx, &f.rel, c.shaders, [], Trees::new()) {
                    Ok(r) => {
                        // a file the filter left without a shader comes here too: its other generation's shaders stay out
                        let r = filter_target_nvn2(r, want_nvn2(&f.rel, target_nvn2));
                        out.push((r.uniq, r.pairs, stats));
                    }
                    Err(e) => {
                        // two different shaders under one key: nothing of this file is taken
                        log(&format!(
                            "[carve] {}: {e} (its carved shaders are left out)",
                            f.rel
                        ));
                        stats.shaders = 0;
                        stats.rejected += 1;
                        out.push((Vec::new(), Vec::new(), stats));
                    }
                }
            }
            res = Some(out);
        });
        Ok(res.unwrap_or_default())
    };
    let (mut total, mut found, mut added) = (CarveStats::default(), 0usize, 0usize);
    let mut sink = |_i: usize, results: Vec<Carved>| -> Result<(), SplitError> {
        for (uniq, pairs, stats) in results {
            total.add(&stats);
            found += uniq.len();
            // only a key the split does not have: what the readers found stays as it is
            let fresh: Vec<(String, Shader)> = uniq
                .into_iter()
                .filter(|(k, _)| !merged.keys.contains_key(k))
                .collect();
            let fresh_keys: HashSet<&str> = fresh.iter().map(|(k, _)| k.as_str()).collect();
            // a pair is kept when it names a shader this file adds
            let pairs: Vec<Pair> = pairs
                .into_iter()
                .filter(|p| {
                    fresh_keys.contains(p.a.as_str())
                        || fresh_keys.contains(p.b.as_str())
                        || (p.kind == PairKind::Mesh && fresh_keys.contains(p.c.as_str()))
                })
                .collect();
            added += fresh.len();
            merged.add(mcx, fresh, pairs)?;
        }
        Ok(())
    };
    run_pool(
        env.nj,
        chunks.len(),
        &work,
        &mut sink,
        log,
        false,
        env.cancel,
    )?;
    log(&format!(
        "carve: {} file(s) carved, {} shader(s) added ({} found, {} already known), {} bytes scanned ({} expanded from {} stream(s)), {} candidate(s) rejected, {} limit(s) hit, {} file(s) left over the budget, {} media file(s) skipped, {:.1} s",
        total.files,
        added,
        found,
        found - added,
        thousands(total.scanned as usize),
        thousands(total.expanded as usize),
        total.streams,
        total.rejected,
        total.capped,
        over_budget,
        media,
        t0.elapsed().as_secs_f64()
    ));
    Ok(())
}

/// the play captures' shaders (one per key) and their pairs
type Played = (Vec<(String, Shader)>, Vec<Pair>);

/// `glslc_play(manifest)`: the whole GLSLC outputs of the host's play capture, each file's pairs kept even when only one of their stages needs a new row; a file that cannot be read or holds
/// no whole output is named and passed over
fn glslc_play(
    cx: &Ctx<'_>,
    manifest: &Path,
    log: &(dyn Fn(&str) + Sync),
) -> Result<Played, SplitError> {
    let text = fs::read_to_string(manifest)
        .map_err(|e| SplitError::Input(format!("{}: {e}", manifest.display())))?;
    let paths: Vec<String> = serde_json::from_str(&text)
        .map_err(|e| SplitError::Input(format!("{}: {e}", manifest.display())))?;
    let (mut played, mut pairs) = (Vec::new(), Vec::new());
    for path in paths {
        let base = path.rsplit('/').next().unwrap_or(&path);
        let label = format!("/glslc_play/{base}");
        let data = match fs::read(&path) {
            Ok(d) => d,
            Err(e) => {
                // `OSError` as Python words it: [Errno n] strerror: 'path'
                let msg = e.to_string();
                let strerror = msg.split(" (os error").next().unwrap_or(&msg);
                let why = match e.raw_os_error() {
                    Some(n) => format!("[Errno {n}] {strerror}: {}", crate::casc::py_repr(&path)),
                    None => msg.clone(),
                };
                log(&format!(
                    "[RED] {path}: could not read GLSLC capture: {why}"
                ));
                continue;
            }
        };
        let whole = crate::bytes::starts(&data, &GLSLC_MAGIC)
            && crate::glslc::glslc_layout(&data, 0)
                .map_err(|e| red(e.to_string()))?
                .0
                == data.len();
        let found = if whole {
            crate::glslc::glslc_shaders_at(&data, &label, false, &[0])
                .map_err(|e| red(e.to_string()))?
        } else {
            Vec::new()
        };
        if found.is_empty() {
            log(&format!("[RED] {path}: no complete GLSLC shader output"));
            continue;
        }
        pairs.extend(crate::scan::var_pairs_of(cx, &found).map_err(|e| red(e.to_string()))?);
        played.extend(found);
    }
    let uniq = crate::scan_types::uniq_keys(cx, played).map_err(|e| red(e.to_string()))?;
    Ok((uniq, pairs))
}

#[cfg(test)]
mod run_pool_tests {
    use super::*;

    #[test]
    fn run_pool_keeps_reporting_progress_after_500ms_timeout() {
        let logs = Mutex::new(Vec::new());
        let mut seen = Vec::new();
        run_pool(
            1,
            3,
            &|i| {
                if i == 0 || i == 1 {
                    std::thread::sleep(Duration::from_millis(550));
                }
                Ok(i)
            },
            &mut |i, v| {
                assert_eq!(i, v);
                seen.push(v);
                Ok(())
            },
            &|line| logs.lock().unwrap().push(line.to_string()),
            true,
            None,
        )
        .unwrap();
        let logs = logs.into_inner().unwrap();
        assert_eq!(seen, vec![0, 1, 2]);
        assert!(
            logs.iter()
                .any(|l| l == "progress: 1/3" || l == "progress: 2/3"),
            "expected intermediate progress log after >500ms job, got {logs:?}"
        );
        assert_eq!(logs.last().map(String::as_str), Some("progress: 3/3"));
    }

    #[test]
    fn run_pool_stops_when_cancel_predicate_fires() {
        let flag = AtomicBool::new(false);
        let ran = AtomicUsize::new(0);
        let cancel = || flag.load(Ordering::Relaxed);
        let err = run_pool(
            1,
            20,
            &|i| {
                ran.fetch_add(1, Ordering::Relaxed);
                if i == 1 {
                    flag.store(true, Ordering::Relaxed);
                }
                Ok(i)
            },
            &mut |_, _| Ok(()),
            &|_| {},
            false,
            Some(&cancel),
        )
        .unwrap_err();
        assert!(matches!(err, SplitError::Cancelled));
        assert!(err.to_string().contains("cancelled"));
        assert!(ran.load(Ordering::Relaxed) < 20);
    }

    #[test]
    fn run_pool_stops_on_pipeline_stop_request() {
        ibuilder_pipeline::stop::request(ibuilder_pipeline::stop::PAUSE);
        let ran = AtomicUsize::new(0);
        let res = run_pool(
            1,
            5,
            &|i| {
                ran.fetch_add(1, Ordering::Relaxed);
                Ok(i)
            },
            &mut |_, _| Ok(()),
            &|_| {},
            false,
            None,
        );
        ibuilder_pipeline::stop::clear();
        assert!(matches!(res, Err(SplitError::Cancelled)));
        assert_eq!(ran.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn oodle_memo_version_distinguishes_builtin_and_game_decoders() {
        struct GameOnly;
        impl OodleDecoder for GameOnly {
            fn decode(&self, _: &[u8], _: usize, _: bool) -> Result<Vec<u8>, String> {
                Err("stub".into())
            }
        }
        struct BuiltinPlusGame;
        impl OodleDecoder for BuiltinPlusGame {
            fn decode(&self, _: &[u8], _: usize, _: bool) -> Result<Vec<u8>, String> {
                Err("stub".into())
            }
            fn memo_tag(&self) -> &'static str {
                "builtin+game"
            }
        }

        let builtin = crate::BuiltinOodle::new();
        let game = GameOnly;
        let both = BuiltinPlusGame;

        let v_none = job_memo_version(None);
        let v_builtin = job_memo_version(Some(&builtin));
        let v_game = job_memo_version(Some(&game));
        let v_both = job_memo_version(Some(&both));

        assert_ne!(v_none, v_builtin);
        assert_ne!(v_builtin, v_game);
        assert_ne!(v_builtin, v_both);
        assert_ne!(v_game, v_both);
        assert_ne!(
            JobMemo::key(&["scan_batch", &v_builtin, "0:a.pak:100"]),
            JobMemo::key(&["scan_batch", &v_both, "0:a.pak:100"])
        );
    }
}

#[cfg(test)]
mod memo_and_cover_tests {
    use super::*;
    use crate::Ruzstd;

    fn temp_dir(name: &str) -> PathBuf {
        let d = ibuilder_testkit::temp_dir().join(format!(
            "ibuilder-shadersplit-c5-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn lcg(seed: u64, n: usize) -> Vec<u8> {
        let mut x = seed;
        (0..n)
            .map(|_| {
                x = x
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                (x >> 56) as u8
            })
            .collect()
    }

    fn mk_shader(seed: u64, st: St, ncode: usize, ps_mask: Option<u32>) -> (Vec<u8>, Vec<u8>) {
        let n = 0x850usize;
        let mut code = lcg(seed, ncode);
        let mut ctl = lcg(seed + 1, n);
        ctl[..4].copy_from_slice(&CTL_MAGIC);
        ctl[0x20..0x24].copy_from_slice(&(n as u32).to_le_bytes());
        ctl[0x704..0x708].copy_from_slice(&(ncode as u32).to_le_bytes());
        if st == St::Cs {
            code[..4].copy_from_slice(&CS_MAGIC);
            ctl[0x748..0x758].copy_from_slice(&[64, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0]);
        } else {
            code[..4].copy_from_slice(&GFX_MAGIC);
            let w: u32 = if st == St::Vs { 0x461 } else { 1 | (5 << 10) };
            code[0x30..0x34].copy_from_slice(&w.to_le_bytes());
            if let Some(mask) = ps_mask {
                for bit in 0..32usize {
                    if let Some(slot) = code.get_mut(0x48 + bit) {
                        *slot = u8::from((mask & (1u32 << bit)) != 0);
                    }
                }
            }
        }
        for buf in [&mut ctl[4..], &mut code[..]] {
            let mut i = 0;
            while let Some(p) = buf[i..].windows(4).position(|w| w == CTL_MAGIC) {
                buf[i + p] ^= 0x55;
                i += p + 1;
            }
        }
        (ctl, code)
    }

    fn mk_glslc(ctl: &[u8], code: &[u8]) -> Vec<u8> {
        let hdr = 0x90 + 0x90;
        let total = hdr + ctl.len() + code.len();
        let mut d = vec![0u8; total];
        d[..4].copy_from_slice(&GLSLC_MAGIC);
        d[0x44..0x48].copy_from_slice(&(total as u32).to_le_bytes());
        d[0x4c..0x50].copy_from_slice(&1u32.to_le_bytes());
        d[0x90..0x94].copy_from_slice(&((ctl.len() + code.len()) as u32).to_le_bytes());
        d[0x94..0x98].copy_from_slice(&(hdr as u32).to_le_bytes());
        d[0x90 + 0x34..0x90 + 0x38].copy_from_slice(&(ctl.len() as u32).to_le_bytes());
        d[0x90 + 0x38..0x90 + 0x3c].copy_from_slice(&(code.len() as u32).to_le_bytes());
        d[0x90 + 0x3c..0x90 + 0x40].copy_from_slice(&(ctl.len() as u32).to_le_bytes());
        d[hdr..hdr + ctl.len()].copy_from_slice(ctl);
        d[hdr + ctl.len()..].copy_from_slice(code);
        d
    }

    fn mk_bnsh(vs: (&[u8], &[u8]), ps: (&[u8], &[u8])) -> Vec<u8> {
        let mut d = vec![0u8; 0x100];
        d[..8].copy_from_slice(b"BNSH\0\0\0\0");
        d[0x60..0x64].copy_from_slice(b"grsc");
        d[0x7c..0x80].copy_from_slice(&1u32.to_le_bytes());
        d[0x80..0x88].copy_from_slice(&0x100u64.to_le_bytes());
        d.extend_from_slice(&[0u8; 0x40]);
        let prog = d.len();
        d.extend_from_slice(&[0u8; 0x50]);
        d[0x110..0x118].copy_from_slice(&(prog as u64).to_le_bytes());
        for (si, (ctl, code)) in [(0usize, vs), (4, ps)] {
            let sc = d.len();
            d.extend_from_slice(&[0u8; 0x20]);
            let pctl = d.len();
            d.extend_from_slice(ctl);
            let pcode = d.len();
            d.extend_from_slice(code);
            d[sc + 8..sc + 16].copy_from_slice(&(pctl as u64).to_le_bytes());
            d[sc + 16..sc + 24].copy_from_slice(&(pcode as u64).to_le_bytes());
            d[sc + 24..sc + 28].copy_from_slice(&(code.len() as u32).to_le_bytes());
            d[sc + 28..sc + 32].copy_from_slice(&(ctl.len() as u32).to_le_bytes());
            d[prog + 8 + 8 * si..prog + 16 + 8 * si].copy_from_slice(&(sc as u64).to_le_bytes());
        }
        let n = d.len() as u32;
        d[0x1c..0x20].copy_from_slice(&n.to_le_bytes());
        d
    }

    fn empty_nso() -> Vec<u8> {
        let mut nso = b"NSO0".to_vec();
        nso.resize(0x100, 0);
        nso
    }

    fn dir_snapshot(d: &Path) -> Vec<(String, Vec<u8>)> {
        let mut out: Vec<_> = fs::read_dir(d)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.is_file())
            .map(|p| {
                (
                    p.file_name().unwrap().to_string_lossy().into_owned(),
                    fs::read(&p).unwrap(),
                )
            })
            .collect();
        out.sort();
        out
    }

    #[test]
    fn short_ps_inputs_error_is_lazy_until_cover_is_consulted() {
        let d = temp_dir("lazy-ps-err");
        let (romfs, main, prof) = (d.join("RomFS"), d.join("main"), d.join("profile"));
        fs::create_dir_all(romfs.join("Data")).unwrap();
        fs::create_dir_all(prof.join("0100TESTTEST0000")).unwrap();
        fs::write(&main, empty_nso()).unwrap();
        fs::write(
            prof.join("0100TESTTEST0000/game.tsv"),
            "title_id\t0100TESTTEST0000\nshader_groups\t/Data/=data\nshader_note\tlazy ps\n",
        )
        .unwrap();

        // A valid NVN1 pixel shader whose code area is 0x40 bytes: valid for sph_stage/check,
        // but shorter than 0x48 + 32 (= 0x68), so `ps_inputs` returns IndexError if consulted.
        let (ps_ctl, ps_code) = mk_shader(10, St::Ps, 0x40, None);
        let (vs_ctl, vs_code) = mk_shader(20, St::Vs, 0x100, None);
        fs::write(
            romfs.join("Data/paired.bnsh"),
            mk_bnsh((&vs_ctl, &vs_code), (&ps_ctl, &ps_code)),
        )
        .unwrap();

        // No single-stage VS and no unpaired BNSH VS: cover is NOT computed -> split succeeds!
        let (pkg1, tab1) = (d.join("o1/pkg"), d.join("o1/tables"));
        let mut opts1 =
            SplitOptions::single(&romfs, &main, &pkg1, &tab1, &prof, "0100TESTTEST0000");
        opts1.jobs = 2;
        opts1.carve = Carve::Off;
        let (stats, _) = split_inner(&opts1, &Ruzstd, &NoGate, &|_| {}).unwrap();
        assert_eq!(stats.shaders, 2);

        // Now add a single-stage `#GLSLC@` VS so pixel cover IS consulted -> must return the
        // exact lazy `IndexError: index out of range` error.
        let (svs_ctl, svs_code) = mk_shader(30, St::Vs, 0x100, None);
        fs::write(
            romfs.join("Data/single.glslc"),
            mk_glslc(&svs_ctl, &svs_code),
        )
        .unwrap();
        let (pkg2, tab2) = (d.join("o2/pkg"), d.join("o2/tables"));
        let mut opts2 =
            SplitOptions::single(&romfs, &main, &pkg2, &tab2, &prof, "0100TESTTEST0000");
        opts2.jobs = 2;
        opts2.carve = Carve::Off;
        let err = split_inner(&opts2, &Ruzstd, &NoGate, &|_| {}).unwrap_err();
        assert!(
            matches!(&err, SplitError::Red(m) if m == "IndexError: index out of range"),
            "expected lazy IndexError, got {err:?}"
        );

        let _ = fs::remove_dir_all(&d);
    }

    /// ELDEN RING's bundles, a vertex and a pixel shader in a file each: the pair is only made at draw time, so the vertex shader must be padded for the pixel shader's inputs
    #[test]
    fn fromsoft_vertex_shaders_get_the_pixel_cover() {
        use crate::bethesda::testkit::nvn2;
        use crate::jobs::tests::{make_bnd4, make_cgsb, make_dcx_dflt};
        let d = temp_dir("fromsoft-cover");
        let (romfs, main, prof) = (d.join("RomFS"), d.join("main"), d.join("profile"));
        fs::create_dir_all(romfs.join("shader")).unwrap();
        fs::create_dir_all(prof.join("0100TESTTEST0000")).unwrap();
        fs::write(&main, empty_nso()).unwrap();
        fs::write(
            prof.join("0100TESTTEST0000/game.tsv"),
            "title_id\t0100TESTTEST0000\nshader_groups\t/shader/=data\nshader_note\tfromsoft\n",
        )
        .unwrap();
        let cgsb = |seed, st| {
            let (ctl, code) = nvn2(seed, st, 0x100, 0x80);
            make_cgsb(&ctl, &code)
        };
        let (vs, ps) = (cgsb(501, St::Vs), cgsb(601, St::Ps));
        let bundle = make_bnd4(&[("gx_vs.vpo", &vs), ("gx_ps.fpo", &ps)], false);
        for (name, raw) in [
            ("one.shaderbnd.dcx", bundle.clone()),
            (
                "all.shaderbdlebnd.dcx",
                make_bnd4(&[("gx.shaderbdle", &bundle)], true),
            ),
        ] {
            let _ = fs::remove_dir_all(romfs.join("shader"));
            fs::create_dir_all(romfs.join("shader")).unwrap();
            fs::write(romfs.join("shader").join(name), make_dcx_dflt(&raw)).unwrap();
            let (pkg, tab) = (d.join(name).join("pkg"), d.join(name).join("tables"));
            let mut opts =
                SplitOptions::single(&romfs, &main, &pkg, &tab, &prof, "0100TESTTEST0000");
            opts.jobs = 1;
            opts.carve = Carve::Off;
            let (stats, _) = split_inner(&opts, &Ruzstd, &NoGate, &|_| {}).unwrap();
            assert_eq!(stats.shaders, 2, "{name}");
            let pairs = fs::read_to_string(tab.join("shader_pairs.tsv")).unwrap();
            let rows = pairs.lines().filter(|l| !l.starts_with('#')).count();
            assert_eq!(rows, 1, "{name}: {pairs}");
        }
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn memo_backed_split_skips_spill_and_matches_no_memo_byte_for_byte() {
        let d = temp_dir("memo-zero-spill");
        let (romfs, main, prof) = (d.join("RomFS"), d.join("main"), d.join("profile"));
        fs::create_dir_all(romfs.join("Data")).unwrap();
        fs::create_dir_all(prof.join("0100TESTTEST0000")).unwrap();
        fs::write(&main, empty_nso()).unwrap();
        // Enable shader_key_skip so we also exercise hash-mismatch duplicate verification via ShaderLoc::Memo.
        fs::write(
            prof.join("0100TESTTEST0000/game.tsv"),
            "title_id\t0100TESTTEST0000\nshader_groups\t/Data/=data\nshader_key_skip\t0x770+0x10\nshader_note\tmemo zero spill\n",
        )
        .unwrap();

        // 18 files => 2 scan_batch jobs (16 + 2), with BNSH pairs, single-stage GLSLC shaders
        // (exercising cached `ps_inputs` cover), and a masked-bytes duplicate across batches.
        let (dup_vs_ctl, dup_vs_code) = mk_shader(1000, St::Vs, 0x100, None);
        let (dup_ps_ctl, dup_ps_code) = mk_shader(1001, St::Ps, 0x100, Some(0b0011_0101));
        for i in 0..16u64 {
            let (vctl, vcode) = mk_shader(100 + i * 2, St::Vs, 0x100, None);
            let (pctl, pcode) = mk_shader(101 + i * 2, St::Ps, 0x100, Some(1u32 << (i % 8)));
            fs::write(
                romfs.join(format!("Data/f_{i:02}.bnsh")),
                mk_bnsh((&vctl, &vcode), (&pctl, &pcode)),
            )
            .unwrap();
        }
        // Put the original in batch 0 and a copy with modified skipped bytes (0x770..0x780) in batch 1.
        fs::write(
            romfs.join("Data/a_dup_orig.bnsh"),
            mk_bnsh((&dup_vs_ctl, &dup_vs_code), (&dup_ps_ctl, &dup_ps_code)),
        )
        .unwrap();
        let mut alt_ps_ctl = dup_ps_ctl.clone();
        alt_ps_ctl[0x770] ^= 0xff;
        fs::write(
            romfs.join("Data/z_dup_masked.bnsh"),
            mk_bnsh((&dup_vs_ctl, &dup_vs_code), (&alt_ps_ctl, &dup_ps_code)),
        )
        .unwrap();
        // Single-stage VS + CS GLSLC files in batch 1 to test cover + compute facts via ShaderLoc::Memo.
        let (svs_ctl, svs_code) = mk_shader(2000, St::Vs, 0x100, None);
        let (cs_ctl, cs_code) = mk_shader(2001, St::Cs, 0x100, None);
        fs::write(
            romfs.join("Data/z_single_vs.glslc"),
            mk_glslc(&svs_ctl, &svs_code),
        )
        .unwrap();
        fs::write(romfs.join("Data/z_cs.glslc"), mk_glslc(&cs_ctl, &cs_code)).unwrap();

        let run_case = |out_name: &str, jobs: usize, memo_dir: Option<&Path>| {
            let out = d.join(out_name);
            let (pkg, tables) = (out.join("pkg"), out.join("tables"));
            let mut opts =
                SplitOptions::single(&romfs, &main, &pkg, &tables, &prof, "0100TESTTEST0000");
            opts.jobs = jobs;
            opts.memo_dir = memo_dir;
            opts.carve = Carve::Off;
            let (stats, spill_bytes) = split_inner(&opts, &Ruzstd, &NoGate, &|_| {}).unwrap();
            (
                stats,
                spill_bytes,
                dir_snapshot(&pkg),
                dir_snapshot(&tables),
            )
        };

        // 1. Baseline without memo: uses Spill.
        let (base_stats, base_spill, want_pkg, want_tables) = run_case("no_memo", 2, None);
        assert!(base_spill > 0, "expected Spill usage when memo_dir is None");
        assert_eq!(base_stats.shaders, 16 * 2 + 2 + 2);

        // 2. Cold run with memo_dir: writes `.job` files and keeps Spill at 0 bytes!
        let memo = d.join("memo");
        let (cold_stats, cold_spill, cold_pkg, cold_tables) = run_case("cold", 4, Some(&memo));
        assert_eq!(
            cold_spill, 0,
            "cold memo-only split must write 0 bytes to Spill"
        );
        assert_eq!((cold_stats.jobs_reused, cold_stats.jobs_ran), (0, 2));
        assert_eq!(cold_pkg, want_pkg);
        assert_eq!(cold_tables, want_tables);

        // 3. Warm resume run with memo_dir: reuses `.job` files and keeps Spill at 0 bytes!
        let (warm_stats, warm_spill, warm_pkg, warm_tables) = run_case("warm", 4, Some(&memo));
        assert_eq!(
            warm_spill, 0,
            "warm memo-only split must write 0 bytes to Spill"
        );
        assert_eq!((warm_stats.jobs_reused, warm_stats.jobs_ran), (2, 0));
        assert_eq!(warm_pkg, want_pkg);
        assert_eq!(warm_tables, want_tables);

        // 4. Fallback to Spill when `JobMemo::put_with_spans` fails (target `.job` paths blocked by dirs).
        let blocked_memo = d.join("blocked_memo");
        fs::create_dir_all(&blocked_memo).unwrap();
        fs::copy(
            memo.join("scan-fingerprint.txt"),
            blocked_memo.join("scan-fingerprint.txt"),
        )
        .unwrap();
        for e in fs::read_dir(&memo).unwrap() {
            let name = e.unwrap().file_name();
            if name.to_string_lossy().ends_with(".job") {
                fs::create_dir(blocked_memo.join(name)).unwrap();
            }
        }
        let (fb_stats, fb_spill, fb_pkg, fb_tables) =
            run_case("put_failed", 2, Some(&blocked_memo));
        assert!(
            fb_spill > 0,
            "failed JobMemo::put must transparently fall back to Spill"
        );
        assert_eq!((fb_stats.jobs_reused, fb_stats.jobs_ran), (0, 2));
        assert_eq!(fb_pkg, want_pkg);
        assert_eq!(fb_tables, want_tables);

        // 5. Fallback to Spill when `memo_dir` is read-only before validate_or_invalidate.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let ro_memo = d.join("ro_memo");
            fs::create_dir_all(&ro_memo).unwrap();
            fs::set_permissions(&ro_memo, fs::Permissions::from_mode(0o555)).unwrap();
            let (_, ro_spill, ro_pkg, ro_tables) = run_case("ro_memo_out", 2, Some(&ro_memo));
            fs::set_permissions(&ro_memo, fs::Permissions::from_mode(0o755)).unwrap();
            assert_eq!(ro_pkg, want_pkg);
            assert_eq!(ro_tables, want_tables);
            // Non-root cannot write into 0o555, so memo is set aside and Spill is used.
            if !ro_memo.join("scan-fingerprint.txt").exists() {
                assert!(ro_spill > 0);
            }
        }

        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn filter_with_spans_keeps_memo_spans_aligned_across_nvn2_filtering() {
        let (c1, k1) = crate::bethesda::testkit::shader(1, St::Vs, 0x100);
        let (c2, k2) = crate::bethesda::testkit::nvn2(2, St::Vs, 0xd8, 0x100);
        let (c3, k3) = crate::bethesda::testkit::nvn2(3, St::Ps, 0xd8, 0x100);
        let fr = FileResult {
            rel: "Data/mixed.bin".into(),
            uniq: vec![
                ("k1".into(), Shader::new("/a#1", St::Vs, &c1, &k1)),
                ("k2".into(), Shader::new("/a#2", St::Vs, &c2, &k2)),
                ("k3".into(), Shader::new("/a#3", St::Ps, &c3, &k3)),
            ],
            pairs: vec![Pair::new("k2", "k3", PairKind::Var)],
            extra: Extra::Trees(Trees::new()),
        };
        let sp = vec![
            MemoSpan {
                ctl_off: 100,
                nctl: c1.len() as u32,
                code_off: 100 + c1.len() as u64 + 4,
                ncode: k1.len() as u32,
            },
            MemoSpan {
                ctl_off: 2000,
                nctl: c2.len() as u32,
                code_off: 2000 + c2.len() as u64 + 4,
                ncode: k2.len() as u32,
            },
            MemoSpan {
                ctl_off: 4000,
                nctl: c3.len() as u32,
                code_off: 4000 + c3.len() as u64 + 4,
                ncode: k3.len() as u32,
            },
        ];

        let (r_nvn2, sp_nvn2) = filter_with_spans(fr.clone(), Some(sp.clone()), Some(true));
        assert_eq!(r_nvn2.uniq.len(), 2);
        assert_eq!(sp_nvn2.unwrap(), vec![sp[1], sp[2]]);

        let (r_nvn1, sp_nvn1) = filter_with_spans(fr, Some(sp.clone()), Some(false));
        assert_eq!(r_nvn1.uniq.len(), 1);
        assert_eq!(sp_nvn1.unwrap(), vec![sp[0]]);
    }
}
