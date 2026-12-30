//! Upstream game profiles: the profile of a game this app does not bundle, asked of the engine's own repository
//! (`seedds/nxnative`, MIT, `dm/games/<title ID>/`), cached in `Documents/profiles-cache/<title ID>/` and then rendered
//! exactly like a registered game (docs/UPSTREAM-PROFILES.md).
//!
//! No network code lives here: every request goes through a [`Fetcher`] the caller supplies (on iOS `URLSession`
//! through the FFI's `fetch` callback, on the Mac `curl` in the `ibuilder` binary, in tests a folder or a closure).
//! This crate supplies the repository URL and `Accept` only. Optional iOS GitHub authentication stays in the fetcher.
//!
//! What is taken from a folder is what the app bundles for a registered game (`scripts/bundle-data.sh`): `game.tsv`
//! and the small input tables stage 3 and the host read beside it ([`CONSUMED`]). The shader split's
//! evidence (`shader_map.tsv`, `shader_facts.tsv`, `shader_pairs.tsv`, ...), the code patches (`patches.py`, compiled
//! into the rewriter at build time) and the Mac's test records are not taken.
//!
//! A fetch is all or nothing: the files are written into a temporary folder beside the cache, each one checked
//! against the size and git blob SHA-1 of the listing, the table parsed and rendered with the same code as a
//! registered one and its keys checked against the schema this app's host reads; only then is the folder renamed
//! into place with a `provenance.txt` naming the commit. Anything else leaves no trace but a log line, and the
//! caller derives the provisional profile as before.
//!
//! A folder with no `game.tsv` but a pipeline list (`pso_manifest.tsv[.gz]`: about half of upstream's folders, a game recorded on
//! upstream's Mac and never profiled) is not a profile: the caller still derives the provisional one ([`Miss::PipelinesOnly`]). Its
//! list is cached all the same (the same checks: sizes, blob SHA-1, the rows' key layouts counted), and the shader pack's top-up
//! (`ibuilder_pipeline::shaderpack::top_up_pack`, which looks in `Documents/profiles-cache/<id>/` after the derived and the bundled
//! folders) puts it beside the provisional game's shader map, so the first Play prewarms what upstream recorded. Such a cached folder
//! is asked again after [`UNKNOWN_TTL_SECS`], in case upstream has written the game's profile since; it is used meanwhile.
use crate::game::{Game, render_profile};
use crate::pyutil::{py_lstrip, py_splitlines, py_strip};
use std::collections::BTreeSet;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

/// The engine's repository on GitHub.
pub const REPO: &str = "seedds/nxnative";
pub const API_BASE: &str = "https://api.github.com";
pub const RAW_BASE: &str = "https://raw.githubusercontent.com";
/// The ref a fetch starts from; it is resolved to a commit first, and every file comes from that one commit.
pub const DEFAULT_REF: &str = "main";
/// `Documents/profiles-cache`
pub const CACHE_DIR: &str = "profiles-cache";
/// The record of where a cached folder came from (not a `.tsv`: it never enters the rewrite or shader signatures).
pub const PROVENANCE: &str = "provenance.txt";
/// The files of a game folder this app consumes: the ones `scripts/bundle-data.sh` bundles for a registered game.
pub const CONSUMED: [&str; 18] = [
    "game.tsv",
    "bf_want.tsv",
    "dual_want.tsv",
    "geo_mesh.tsv",
    "shader_facts_manual.tsv",
    "pso_manifest.tsv.gz",
    "pso_manifest.tsv",
    "bench.tsv",
    "shader_seen.tsv",
    // an NVN game that also draws through OpenGL (`ibuilder_pipeline::glcapture`: the table's presence turns the capture on); bundle-data.sh bundles it too
    "gl_capture.tsv",
    // pre-captured Vulkan SPIR-V shaders (upstream `vk_capture`); bundle-data.sh bundles it too
    "vk_capture.tsv",
    // BC3 textures kept as RGBA8 on a GPU without BC (`nvn_mtl.m keep_load`, beside the shader map: `ibuilder_pipeline::shaderpack::PACK_INPUT_TABLES`); bundle-data.sh bundles it too
    "bc3_keep_rgba8.tsv",
    // RomFS native defaults (`ibuilder_pipeline::romfs_defaults`, upstream `packed_romfs`); bundle-data.sh bundles them for every folder that has one.
    // The static `romfs_defaults/` tree is a folder, not taken here (the one upstream has, Persona 5 Royal's, is bundled).
    "feral_defaults.tsv",
    "kt_defaults.tsv",
    "ini_defaults.tsv",
    "basil_defaults.tsv",
    "ue3_defaults.tsv",
    "gro_defaults.tsv",
];
/// The pipeline prewarm lists of a folder (`ibuilder_pipeline::seedlist`): what a folder without `game.tsv` is still taken for.
pub const SEED_LISTS: [&str; 2] = ["pso_manifest.tsv.gz", "pso_manifest.tsv"];
/// One file at most. The largest upstream `pso_manifest.tsv` was 12 MiB on 2026-11-28 and Ocarina of Time's seed list (25,163 lines) is
/// the biggest the app has seen at about 25 MB of text with its pipeline rows; upstream only adds rows, so the cap is 64 MiB (2.5x that), the
/// same as the shader pack top-up's (`ibuilder_pipeline::shaderpack::TOP_UP_MAX_BYTES`): a table the refresh takes is a table the pack can take.
pub const MAX_FILE_BYTES: u64 = 64 << 20;
/// One folder at most.
pub const MAX_TOTAL_BYTES: u64 = 96 << 20;
const MAX_LISTING_BYTES: u64 = 1 << 20;
const MAX_SHA_BYTES: u64 = 4096;
/// A title ID upstream did not know is asked again after this long (a day: a new profile lands upstream every few hours).
pub const UNKNOWN_TTL_SECS: u64 = 24 * 3600;

/// The keys a `game.tsv` may hold for this app's host: what `game.py header_one` (the port in [`crate::game`]) and
/// the chain's other readers (rewrite, shader split and build, settings) know. The keys of every profile the app
/// bundles are added at run time ([`known_keys`]), so an app built from a newer engine knows its own keys.
pub const SCHEMA_KEYS: [&str; 79] = [
    "alloc_big_align",
    "app_category",
    "app_pool",
    "arch",
    "build",
    "core_preempt",
    "depth_mode",
    "device_api",
    "draw_barriers",
    "enc_thread",
    "feedback_snap",
    "fps_hold",
    "fps_max",
    "fps_target",
    "game_args",
    "game_env",
    "gpu_timestamps",
    "graphics",
    "invalidate_wait",
    "ios_seen_shaders",
    "ipa",
    "jit_key_data",
    "jit_out_code",
    "jit_route",
    "launch_param",
    "mem_39bit",
    "mem_alias",
    "mem_alias_align",
    "mem_alias_holes",
    "mem_map_limit",
    "mem_reserve",
    "mem_stack",
    "mem_used",
    "modules",
    "name",
    "nro_optional",
    "nvn_img_base",
    "nvn_img_slots",
    "nvn_prefetch",
    "nvn_samp_base",
    "nvn_ssbo_bases",
    "nvn_tex_base",
    "nvn_tex_slots",
    "op_mode",
    "package",
    "pad_layout",
    "perf_mode",
    "present_interval",
    "present_snap",
    "program_id",
    "program_of",
    "programs",
    "pso_gpu",
    "pso_mtl4",
    "render_base",
    "render_cap",
    "render_cond",
    "romfs_marker",
    "screen_aspect",
    "shader_covers",
    "shader_groups",
    "shader_key_skip",
    "shader_note",
    "shader_versions",
    "shaderless",
    "shared_font",
    "snowdrop_pools",
    "stdalloc_cap",
    "sys_resource",
    "tex_bc_cpu",
    "tex_copy_staging",
    "tex_dirty_upload",
    "tex_dyn_slots",
    "tex_flush_upload",
    "title_id",
    "ue_fps_cvar",
    "ue_texture_pool",
    "vconv_range",
    "zip_store",
];

/// Keys newer than this app's engine that change nothing for its host: taken, and named in the log.
/// `jit_boot_route`, `gl_capture_route`, `glslc_capture_route`, `vk_capture_route`:
/// read only by upstream's own NSP packer (`scripts/build_ipa_from_nsp.py`), which this app does not run.
/// (`ios_seen_shaders` and `nro_optional` are read by the pipeline now, so they are [`SCHEMA_KEYS`] entries, alongside `shader_covers`, `mem_alias_align`, `tex_copy_staging`.)
pub const INERT_KEYS: [&str; 4] = [
    "gl_capture_route",
    "glslc_capture_route",
    "jit_boot_route",
    "vk_capture_route",
];

/// The `pso_skey` hex lengths the shipped host reads in an `R` / `M` row of `pso_manifest.tsv` (`nvn_pso_skey.h pso_skey_parse`:
/// the key and its three older layouts). Upstream main kept the 1024 one (its new fields went into former padding).
pub const PSO_KEY_HEX_LENGTHS: [usize; 4] = [864, 880, 1008, 1024];

/// One HTTPS GET. The body goes to `out` (created or truncated) whatever the status; the result is the HTTP status, or
/// `Err` when there was no answer (offline, timeout, TLS, a body larger than `max_bytes`).
pub trait Fetcher: Send + Sync {
    fn get(
        &self,
        url: &str,
        accept: &str,
        max_bytes: u64,
        out: &Path,
    ) -> std::result::Result<u16, String>;
}

/// Where a lookup looks, and whether it may ask GitHub.
#[derive(Clone)]
pub struct Upstream {
    /// `Documents/profiles-cache`
    pub cache_root: PathBuf,
    /// `main` by default; a branch, a tag or a commit
    pub git_ref: String,
    /// `None`: the cache only (upstream profiles are off, or this build has no way to fetch)
    pub fetcher: Option<Arc<dyn Fetcher>>,
    pub api_base: String,
    pub raw_base: String,
}

impl fmt::Debug for Upstream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Upstream")
            .field("cache_root", &self.cache_root)
            .field("git_ref", &self.git_ref)
            .field("fetcher", &self.fetcher.is_some())
            .field("api_base", &self.api_base)
            .field("raw_base", &self.raw_base)
            .finish()
    }
}

impl Upstream {
    pub fn new(cache_root: impl Into<PathBuf>, fetcher: Option<Arc<dyn Fetcher>>) -> Upstream {
        Upstream {
            cache_root: cache_root.into(),
            git_ref: DEFAULT_REF.into(),
            fetcher,
            api_base: API_BASE.into(),
            raw_base: RAW_BASE.into(),
        }
    }
}

/// One file of a cached folder: its name, size and git blob SHA-1 (what the GitHub listing says, checked on arrival).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileRec {
    pub name: String,
    pub size: u64,
    pub blob: String,
}

/// `provenance.txt`
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Provenance {
    pub repo: String,
    /// the ref asked (`main`)
    pub git_ref: String,
    /// the commit it resolved to: every file is from this commit
    pub commit: String,
    pub id: String,
    pub fetched_unix: u64,
    pub files: Vec<FileRec>,
    /// names in the folder that were not taken (README.md, patches.py, ...)
    pub skipped: Vec<String>,
}

impl Provenance {
    /// The folder holds the game's profile (`game.tsv`); without it, only tables (a pipeline list) for the provisional profile.
    pub fn has_profile(&self) -> bool {
        self.files.iter().any(|f| f.name == "game.tsv")
    }

    /// The folder holds a pipeline prewarm list.
    pub fn has_seed(&self) -> bool {
        self.files
            .iter()
            .any(|f| SEED_LISTS.contains(&f.name.as_str()))
    }

    pub fn bytes(&self) -> u64 {
        self.files.iter().map(|f| f.size).sum()
    }

    /// `seedds/nxnative@<commit> dm/games/<id> (n files, bytes)`
    pub fn summary(&self) -> String {
        format!(
            "{}@{} dm/games/{} ({} files, {} bytes)",
            self.repo,
            self.commit,
            self.id,
            self.files.len(),
            self.bytes()
        )
    }

    pub fn to_text(&self) -> String {
        let mut s = String::from(
            "# Upstream game profile (docs/UPSTREAM-PROFILES.md): fetched by the app, checked, not edited by hand\n",
        );
        s.push_str(&format!("repo\t{}\n", self.repo));
        s.push_str(&format!("ref\t{}\n", self.git_ref));
        s.push_str(&format!("commit\t{}\n", self.commit));
        s.push_str(&format!("id\t{}\n", self.id));
        s.push_str(&format!("fetched_unix\t{}\n", self.fetched_unix));
        for f in &self.files {
            s.push_str(&format!("file\t{}\t{}\t{}\n", f.name, f.size, f.blob));
        }
        for n in &self.skipped {
            s.push_str(&format!("skipped\t{n}\n"));
        }
        s
    }

    pub fn parse(text: &str) -> Option<Provenance> {
        let mut p = Provenance {
            repo: String::new(),
            git_ref: String::new(),
            commit: String::new(),
            id: String::new(),
            fetched_unix: 0,
            files: vec![],
            skipped: vec![],
        };
        for line in text.lines() {
            if line.starts_with('#') || line.trim().is_empty() {
                continue;
            }
            let c: Vec<&str> = line.split('\t').collect();
            match (c[0], c.len()) {
                ("repo", 2) => p.repo = c[1].into(),
                ("ref", 2) => p.git_ref = c[1].into(),
                ("commit", 2) => p.commit = c[1].into(),
                ("id", 2) => p.id = c[1].into(),
                ("fetched_unix", 2) => p.fetched_unix = c[1].parse().ok()?,
                ("file", 4) => p.files.push(FileRec {
                    name: c[1].into(),
                    size: c[2].parse().ok()?,
                    blob: c[3].into(),
                }),
                ("skipped", 2) => p.skipped.push(c[1].into()),
                _ => return None,
            }
        }
        let ok = !p.repo.is_empty()
            && is_commit(&p.commit)
            && is_title_id(&p.id)
            && (p.has_profile() || p.has_seed())
            && p.files.iter().all(|f| CONSUMED.contains(&f.name.as_str()));
        ok.then_some(p)
    }
}

/// A profile found for the title ID.
#[derive(Debug)]
pub enum Found {
    /// served from `Documents/profiles-cache/<id>` with no request
    Cache(PathBuf, Provenance),
    /// fetched now, checked, and installed in the cache
    Fetched(PathBuf, Provenance),
}

impl Found {
    pub fn dir(&self) -> &Path {
        match self {
            Found::Cache(d, _) | Found::Fetched(d, _) => d,
        }
    }
    pub fn provenance(&self) -> &Provenance {
        match self {
            Found::Cache(_, p) | Found::Fetched(_, p) => p,
        }
    }
    /// `upstream cache` / `upstream fetched`
    pub fn how(&self) -> &'static str {
        match self {
            Found::Cache(..) => "upstream cache",
            Found::Fetched(..) => "upstream fetched",
        }
    }
}

/// No upstream profile: the caller derives the provisional one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Miss {
    /// nothing cached, and no fetch allowed
    Off,
    /// upstream has no folder (or no `game.tsv`) for this title ID
    NotUpstream(String),
    /// a folder was found but this app will not use it (schema, render)
    Refused(String),
    /// upstream has no `game.tsv` for this title ID, only a pipeline list: the provisional profile is derived, and the list,
    /// checked and cached in `profiles-cache/<id>/`, goes to the prewarm through the shader pack's top-up
    PipelinesOnly(String),
    /// the request did not complete (offline, rate limit, timeout, damaged answer)
    Failed(String),
}

impl fmt::Display for Miss {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Miss::Off => f.write_str("off"),
            Miss::NotUpstream(m) => write!(f, "not upstream: {m}"),
            Miss::Refused(m) => write!(f, "refused: {m}"),
            Miss::PipelinesOnly(m) => write!(f, "pipeline list only: {m}"),
            Miss::Failed(m) => write!(f, "failed: {m}"),
        }
    }
}

pub fn is_title_id(s: &str) -> bool {
    s.len() == 16
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'A'..=b'F').contains(&b))
}

pub fn is_commit(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// A ref that can go into a URL path as it is: a branch, a tag or a commit.
pub fn is_safe_ref(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 100
        && !s.contains("..")
        && !s.starts_with('/')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'/'))
}

/// [`SCHEMA_KEYS`] plus the keys of every `game.tsv` under `bundle_games` (`<bundle>/dm/games`).
pub fn known_keys(bundle_games: &Path) -> BTreeSet<String> {
    let mut k: BTreeSet<String> = SCHEMA_KEYS.iter().map(|s| s.to_string()).collect();
    if let Ok(rd) = fs::read_dir(bundle_games) {
        for e in rd.flatten() {
            if let Ok(t) = fs::read_to_string(e.path().join("game.tsv")) {
                k.extend(table_keys(&t));
            }
        }
    }
    k
}

/// The keys of a `game.tsv`'s rows (as `Game::from_text` reads them), in order of first use.
pub(crate) fn table_keys(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in py_splitlines(text) {
        if py_strip(line).is_empty() || py_lstrip(line).starts_with('#') {
            continue;
        }
        let k = py_strip(line.split('\t').next().unwrap_or("")).to_string();
        if !out.contains(&k) {
            out.push(k);
        }
    }
    out
}

/// The check a folder passes before it is used (fetched now or cached before): `game.tsv` read and rendered by the
/// same code as a registered table, its keys within `known` (plus [`INERT_KEYS`]), its title ID the one asked.
/// `Ok(notes)`: things to say in the log; `Err`: the reason it is refused.
pub fn validate_dir(
    dir: &Path,
    id: &str,
    known: &BTreeSet<String>,
) -> std::result::Result<Vec<String>, String> {
    let mut notes = Vec::new();
    let bytes = fs::read(dir.join("game.tsv")).map_err(|e| format!("game.tsv: {e}"))?;
    let text = String::from_utf8(bytes).map_err(|_| "game.tsv is not UTF-8 text".to_string())?;
    // the game's own id names the table (header_one's DM_GAME_ID), whatever folder it sits in now
    let g = Game::from_text(PathBuf::from("/upstream").join(id), &text);
    let t = g.get_or("title_id", "").trim().to_ascii_uppercase();
    if !t.is_empty() {
        let t = t.strip_prefix("0X").unwrap_or(&t);
        if t != id {
            return Err(format!("game.tsv says title_id {t}, not {id}"));
        }
    }
    let keys = table_keys(&text);
    let unknown: Vec<&String> = keys
        .iter()
        .filter(|k| !known.contains(*k) && !INERT_KEYS.contains(&k.as_str()))
        .collect();
    if !unknown.is_empty() {
        return Err(format!(
            "game.tsv uses keys this app's engine does not know: {} (a profile written for a newer host; an app built from a newer engine takes it)",
            unknown
                .iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    let inert: Vec<&str> = keys
        .iter()
        .map(|k| k.as_str())
        .filter(|k| INERT_KEYS.contains(k))
        .collect();
    if !inert.is_empty() {
        notes.push(format!(
            "game.tsv key(s) newer than this app's engine, which its host does not read: {}",
            inert.join(", ")
        ));
    }
    let r = render_profile(&g).map_err(|e| format!("game.tsv does not render: {e}"))?;
    notes.extend(r.warnings);
    notes.extend(seed_notes(dir)?);
    Ok(notes)
}

/// The pipeline list the host would read in `dir` (`seedlist::seed_in`), when there is one: read whole (inflated when `.gz`; a damaged
/// stream is an `Err`), its rows counted as `refresh::table_stats` counts them. A row whose key layout this host does not read, or of
/// an unknown kind, is not a refusal: the host skips it (prewarm only), and the note says how many.
fn seed_notes(dir: &Path) -> std::result::Result<Vec<String>, String> {
    let pso = ibuilder_pipeline::seedlist::seed_in(dir);
    if !pso.is_file() {
        return Ok(vec![]);
    }
    let pso_name = pso
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(ibuilder_pipeline::seedlist::SEED_TSV);
    let st = crate::refresh::table_stats(&pso, pso_name)?;
    let mut notes = Vec::new();
    if st.unread > 0 || st.other > 0 {
        notes.push(format!(
            "{pso_name}: {} of {} pipeline rows have a key layout this host does not read, {} rows of an unknown kind: the host skips them (prewarm only)",
            st.unread, st.keyed, st.other
        ));
    }
    Ok(notes)
}

/// The check a folder WITHOUT `game.tsv` passes before its pipeline list is kept for the provisional profile's prewarm: a list is there
/// and reads ([`seed_notes`]: the same row census as a profile folder's). No `game.tsv` may be there: a folder with one is a profile,
/// checked by [`validate_dir`].
pub fn validate_pipelines_only(dir: &Path) -> std::result::Result<Vec<String>, String> {
    if dir.join("game.tsv").exists() {
        return Err("the folder has a game.tsv: it is a profile, checked as one".into());
    }
    if !ibuilder_pipeline::seedlist::has_seed(dir) {
        return Err("no game.tsv and no pipeline list (pso_manifest.tsv[.gz])".into());
    }
    seed_notes(dir)
}

pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// The SHA-1 GitHub names a file by: `sha1("blob <len>\0" + data)`.
pub fn git_blob_sha1(data: &[u8]) -> String {
    let mut h = Sha1::new();
    h.update(format!("blob {}\0", data.len()).as_bytes());
    h.update(data);
    hex20(&h.finish())
}

/// [`git_blob_sha1`] of a file, streamed through a 64 KiB buffer: a 64 MiB seed list costs no more memory than a small one.
/// `(size, blob SHA-1)`.
pub fn git_blob_sha1_file(path: &Path) -> std::io::Result<(u64, String)> {
    use std::io::Read;
    let mut f = fs::File::open(path)?;
    let len = f.metadata()?.len();
    let mut h = Sha1::new();
    h.update(format!("blob {len}\0").as_bytes());
    let mut buf = vec![0u8; 64 << 10];
    let mut seen = 0u64;
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        seen += n as u64;
        h.update(&buf[..n]);
    }
    if seen != len {
        return Err(std::io::Error::other("the file changed while it was read"));
    }
    Ok((len, hex20(&h.finish())))
}

fn hex20(d: &[u8; 20]) -> String {
    d.iter().map(|b| format!("{b:02x}")).collect()
}

/// SHA-1 (FIPS 180-4), for the git blob names only (an integrity check of what arrived over HTTPS, not a security boundary).
struct Sha1 {
    h: [u32; 5],
    buf: [u8; 64],
    blen: usize,
    total: u64,
}

impl Sha1 {
    fn new() -> Sha1 {
        Sha1 {
            h: [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0],
            buf: [0; 64],
            blen: 0,
            total: 0,
        }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total = self.total.wrapping_add(data.len() as u64);
        if self.blen > 0 {
            let take = (64 - self.blen).min(data.len());
            self.buf[self.blen..self.blen + take].copy_from_slice(&data[..take]);
            self.blen += take;
            data = &data[take..];
            if self.blen == 64 {
                let b = self.buf;
                Sha1::block(&mut self.h, &b);
                self.blen = 0;
            }
        }
        while data.len() >= 64 {
            Sha1::block(&mut self.h, &data[..64]);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.blen = data.len();
        }
    }

    fn finish(mut self) -> [u8; 20] {
        let bits = self.total.wrapping_mul(8);
        let mut pad = vec![0x80u8];
        while (self.blen + pad.len()) % 64 != 56 {
            pad.push(0);
        }
        pad.extend_from_slice(&bits.to_be_bytes());
        // `update` would count the padding in `total`: it is already taken
        let total = self.total;
        self.update(&pad);
        self.total = total;
        let mut out = [0u8; 20];
        for (i, v) in self.h.iter().enumerate() {
            out[4 * i..4 * i + 4].copy_from_slice(&v.to_be_bytes());
        }
        out
    }

    fn block(h: &mut [u32; 5], chunk: &[u8]) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes(chunk[4 * i..4 * i + 4].try_into().unwrap());
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
        for (i, wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5A827999),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let t = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(*wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = t;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
}

#[cfg(test)]
fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h = Sha1::new();
    h.update(data);
    h.finish()
}

/// Every file a provenance lists is there, with its size and blob SHA-1.
fn cache_intact(dir: &Path, p: &Provenance) -> std::result::Result<(), String> {
    for f in &p.files {
        let (sz, blob) =
            git_blob_sha1_file(&dir.join(&f.name)).map_err(|e| format!("{}: {e}", f.name))?;
        if sz != f.size || blob != f.blob {
            return Err(format!("{} does not match its record", f.name));
        }
    }
    Ok(())
}

/// A temporary folder that is removed unless it was installed.
pub(crate) struct Part(pub(crate) PathBuf, pub(crate) bool);
impl Drop for Part {
    fn drop(&mut self) {
        if !self.1 {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

fn unknown_marker(up: &Upstream, id: &str) -> PathBuf {
    up.cache_root.join(".unknown").join(id)
}

/// What a `.unknown` marker says, when it still says it: the marker is a file of `Documents`, so a
/// `commit` that is not a commit (a truncated write, a hand-edited file, a byte that is not ASCII)
/// is not evidence of anything — it is ignored and the lookup goes on, instead of answering for a
/// commit nobody asked about (and instead of slicing through a character, as it used to).
fn unknown_marker_note(text: &str, id: &str, now: u64) -> Option<String> {
    let mut c = text.split('\t');
    let (commit, when) = (
        c.next().unwrap_or("").to_string(),
        c.next()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(0),
    );
    let age = now.saturating_sub(when);
    if !is_commit(&commit) || age >= UNKNOWN_TTL_SECS {
        return None;
    }
    Some(format!(
        "{REPO}@{} has no dm/games/{id} (asked {} h ago; asked again after {} h)",
        ibuilder_pipeline::util::head(&commit, 12),
        age / 3600,
        UNKNOWN_TTL_SECS / 3600
    ))
}

/// Remove temporary folders an interrupted fetch left (a kill between the writes and the rename).
pub(crate) fn sweep_parts(root: &Path) {
    if let Ok(rd) = fs::read_dir(root) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if n.starts_with('.') && (n.contains(".part-") || n.contains(".old-")) {
                let _ = fs::remove_dir_all(e.path());
            }
        }
    }
}

/// The answer to a GET that is not 200, as a [`Miss`].
pub(crate) fn http_miss(what: &str, status: u16, body: &Path) -> Miss {
    let text = fs::read_to_string(body).unwrap_or_default().to_lowercase();
    match status {
        403 | 429 if text.contains("rate limit") || status == 429 => Miss::Failed(format!(
            "{what}: GitHub answered {status}: the rate limit of its unauthenticated API (60 requests an hour from this address) is reached; the next build asks again"
        )),
        _ => Miss::Failed(format!("{what}: GitHub answered HTTP {status}")),
    }
}

/// Rename the finished temporary folder `part` into `root/<id>`, the folder it replaces moved aside first and put back if the rename
/// fails: the cache holds the old folder or the new one, never half of either.
pub(crate) fn install_whole(
    root: &Path,
    id: &str,
    part: &mut Part,
    tag: &str,
) -> std::result::Result<(), String> {
    let dir = root.join(id);
    let old = root.join(format!(".{id}.old-{tag}"));
    if dir.exists() {
        fs::rename(&dir, &old).map_err(|e| e.to_string())?;
    }
    if let Err(e) = fs::rename(&part.0, &dir) {
        if old.exists() {
            let _ = fs::rename(&old, &dir);
        }
        return Err(e.to_string());
    }
    part.1 = true;
    let _ = fs::remove_dir_all(&old);
    Ok(())
}

/// A tag for temporary names: the process and the clock.
pub(crate) fn temp_tag() -> String {
    format!(
        "{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    )
}

/// Look up the profile of `id`: the cache first (no request), then, when a fetcher is given, the upstream folder.
/// `known` is the schema the table must stay within ([`known_keys`]). Every step is logged.
///
/// A folder with only a pipeline list ends in [`Miss::PipelinesOnly`] (the caller derives the provisional profile; the list stays in the
/// cache for the prewarm). Cached, it is served with no request for [`UNKNOWN_TTL_SECS`]; after that a fetcher asks again whether
/// upstream has the game's profile now, and a failed request leaves the cached list in use.
pub fn lookup(
    up: &Upstream,
    id: &str,
    known: &BTreeSet<String>,
    log: &mut dyn FnMut(&str),
) -> std::result::Result<Found, Miss> {
    if !is_title_id(id) {
        return Err(Miss::Failed(format!("{id} is not a title ID")));
    }
    let dir = up.cache_root.join(id);
    // ---- the cache
    if dir.join(PROVENANCE).is_file() {
        let rec = fs::read_to_string(dir.join(PROVENANCE))
            .ok()
            .and_then(|t| Provenance::parse(&t))
            .filter(|p| p.id == id);
        match rec.map(|p| cache_intact(&dir, &p).map(|_| p)) {
            Some(Ok(p)) if !p.has_profile() => match validate_pipelines_only(&dir) {
                Ok(notes) => {
                    for n in notes {
                        log(&format!("  upstream note: {n}"));
                    }
                    let cached = format!(
                        "the cached {} has no game.tsv: its pipeline list is kept for the provisional profile's prewarm",
                        p.summary()
                    );
                    let age = now_unix().saturating_sub(p.fetched_unix);
                    let Some(fetcher) = up.fetcher.clone().filter(|_| age >= UNKNOWN_TTL_SECS)
                    else {
                        return Err(Miss::PipelinesOnly(cached));
                    };
                    log(&format!(
                        "profile: upstream cache {} holds only a pipeline list, fetched {} h ago: asking again whether upstream has the game's profile now",
                        dir.display(),
                        age / 3600
                    ));
                    // the cached folder stays until a checked one replaces it whole (install_whole)
                    return match fetch(up, id, known, fetcher, log) {
                        Ok(found) => Ok(found),
                        Err(m @ (Miss::PipelinesOnly(_) | Miss::Refused(_))) => Err(m),
                        Err(m) => Err(Miss::PipelinesOnly(format!("{cached} (asking again: {m})"))),
                    };
                }
                Err(why) => log(&format!(
                    "profile: upstream cache {} is damaged ({why}): removed",
                    dir.display()
                )),
            },
            Some(Ok(p)) => {
                return match validate_dir(&dir, id, known) {
                    Ok(notes) => {
                        for n in notes {
                            log(&format!("  upstream note: {n}"));
                        }
                        Ok(Found::Cache(dir, p))
                    }
                    Err(why) => Err(Miss::Refused(format!("the cached {} : {why}", p.summary()))),
                };
            }
            Some(Err(why)) => log(&format!(
                "profile: upstream cache {} is damaged ({why}): removed",
                dir.display()
            )),
            None => log(&format!(
                "profile: upstream cache {} has no valid {PROVENANCE}: removed",
                dir.display()
            )),
        }
        let _ = fs::remove_dir_all(&dir);
    }
    let Some(fetcher) = up.fetcher.clone() else {
        return Err(Miss::Off);
    };
    fetch(up, id, known, fetcher, log)
}

/// The network half of [`lookup`]: the folder of `id` at the commit `up.git_ref` names, checked, and installed whole in the cache.
fn fetch(
    up: &Upstream,
    id: &str,
    known: &BTreeSet<String>,
    fetcher: Arc<dyn Fetcher>,
    log: &mut dyn FnMut(&str),
) -> std::result::Result<Found, Miss> {
    let dir = up.cache_root.join(id);
    if !is_safe_ref(&up.git_ref) {
        return Err(Miss::Failed(format!(
            "the ref {:?} cannot be asked for",
            up.git_ref
        )));
    }
    // ---- a title ID upstream did not know, asked less than a day ago
    if let Ok(t) = fs::read_to_string(unknown_marker(up, id))
        && let Some(note) = unknown_marker_note(&t, id, now_unix())
    {
        return Err(Miss::NotUpstream(note));
    }
    fs::create_dir_all(&up.cache_root)
        .map_err(|e| Miss::Failed(format!("{}: {e}", up.cache_root.display())))?;
    sweep_parts(&up.cache_root);
    let tag = temp_tag();
    let part = Part(up.cache_root.join(format!(".{id}.part-{tag}")), false);
    fs::create_dir_all(&part.0).map_err(|e| Miss::Failed(format!("{}: {e}", part.0.display())))?;
    let scratch = part.0.join(".response");
    let get = |url: &str, accept: &str, max: u64| -> std::result::Result<u16, Miss> {
        fetcher
            .get(url, accept, max, &scratch)
            .map_err(|e| Miss::Failed(format!("{url}: {e}")))
    };
    log(&format!(
        "profile: upstream: asking {REPO}@{} for dm/games/{id} (only this path is sent)",
        up.git_ref
    ));

    // ---- the ref, resolved to one commit
    let commit = if is_commit(&up.git_ref) {
        up.git_ref.to_ascii_lowercase()
    } else {
        let url = format!("{}/repos/{REPO}/commits/{}", up.api_base, up.git_ref);
        match get(&url, "application/vnd.github.sha", MAX_SHA_BYTES)? {
            200 => {
                let s = fs::read_to_string(&scratch).unwrap_or_default();
                let s = s.trim();
                if !is_commit(s) {
                    return Err(Miss::Failed(format!("{url}: the answer is not a commit")));
                }
                s.to_ascii_lowercase()
            }
            404 | 422 => {
                return Err(Miss::Failed(format!("{REPO} has no ref {}", up.git_ref)));
            }
            s => return Err(http_miss(&url, s, &scratch)),
        }
    };

    // ---- the folder's listing at that commit
    let url = format!(
        "{}/repos/{REPO}/contents/dm/games/{id}?ref={commit}",
        up.api_base
    );
    let listing = match get(&url, "application/vnd.github+json", MAX_LISTING_BYTES)? {
        200 => fs::read(&scratch).unwrap_or_default(),
        404 => {
            let m = unknown_marker(up, id);
            let _ = fs::create_dir_all(m.parent().unwrap());
            let _ = fs::write(&m, format!("{commit}\t{}\n", now_unix()));
            return Err(Miss::NotUpstream(format!(
                "{REPO}@{} has no dm/games/{id}",
                &commit[..12]
            )));
        }
        s => return Err(http_miss(&url, s, &scratch)),
    };
    let entries: Vec<serde_json::Value> = match serde_json::from_slice(&listing) {
        Ok(serde_json::Value::Array(a)) => a,
        Ok(_) => {
            return Err(Miss::NotUpstream(format!(
                "dm/games/{id} at {REPO}@{} is not a folder",
                &commit[..12]
            )));
        }
        Err(e) => return Err(Miss::Failed(format!("{url}: the listing is not JSON: {e}"))),
    };
    let mut want: Vec<FileRec> = Vec::new();
    let mut skipped: Vec<String> = Vec::new();
    for e in &entries {
        let name = e["name"].as_str().unwrap_or("").to_string();
        let kind = e["type"].as_str().unwrap_or("");
        if kind == "file" && CONSUMED.contains(&name.as_str()) {
            let size = e["size"].as_u64().unwrap_or(u64::MAX);
            let blob = e["sha"].as_str().unwrap_or("").to_ascii_lowercase();
            if !is_commit(&blob) {
                return Err(Miss::Failed(format!("{url}: {name} has no blob SHA")));
            }
            if size > MAX_FILE_BYTES {
                return Err(Miss::Refused(format!(
                    "{name} is {size} bytes, more than a profile file may be ({MAX_FILE_BYTES})"
                )));
            }
            want.push(FileRec { name, size, blob });
        } else if !name.is_empty() {
            skipped.push(name);
        }
    }
    want.sort_by_key(|f| CONSUMED.iter().position(|c| *c == f.name));
    skipped.sort();
    let profile = want.iter().any(|f| f.name == "game.tsv");
    if !profile && !want.iter().any(|f| SEED_LISTS.contains(&f.name.as_str())) {
        return Err(Miss::NotUpstream(format!(
            "dm/games/{id} at {REPO}@{} has no game.tsv",
            &commit[..12]
        )));
    }
    let total: u64 = want.iter().map(|f| f.size).sum();
    if total > MAX_TOTAL_BYTES {
        return Err(Miss::Refused(format!(
            "the folder's files are {total} bytes, more than a profile may be ({MAX_TOTAL_BYTES})"
        )));
    }

    // ---- the files, from the same commit, each checked against the listing
    for f in &want {
        let url = format!("{}/{REPO}/{commit}/dm/games/{id}/{}", up.raw_base, f.name);
        match get(&url, "*/*", f.size)? {
            200 => {}
            s => return Err(http_miss(&url, s, &scratch)),
        }
        let (sz, blob) =
            git_blob_sha1_file(&scratch).map_err(|e| Miss::Failed(format!("{url}: {e}")))?;
        if sz != f.size || blob != f.blob {
            return Err(Miss::Failed(format!(
                "{url}: {sz} bytes arrived that are not the listed file ({} bytes, blob {})",
                f.size,
                &f.blob[..12]
            )));
        }
        fs::rename(&scratch, part.0.join(&f.name))
            .map_err(|e| Miss::Failed(format!("{}: {e}", f.name)))?;
    }
    let _ = fs::remove_file(&scratch);

    // ---- the check a registered table passes, and the schema of this app's host (a folder without game.tsv: its pipeline list's)
    let checked = if profile {
        validate_dir(&part.0, id, known)
    } else {
        validate_pipelines_only(&part.0)
    };
    let notes = checked
        .map_err(|why| Miss::Refused(format!("{REPO}@{} dm/games/{id}: {why}", &commit[..12])))?;
    for n in notes {
        log(&format!("  upstream note: {n}"));
    }
    if skipped.iter().any(|n| n == "patches.py") {
        log(&format!(
            "  upstream note: dm/games/{id} also has code patches (patches.py): this app's rewriter has only the patches compiled into it, so the game may need an app built from a newer engine"
        ));
    }
    let prov = Provenance {
        repo: REPO.into(),
        git_ref: up.git_ref.clone(),
        commit,
        id: id.into(),
        fetched_unix: now_unix(),
        files: want,
        skipped,
    };
    fs::write(part.0.join(PROVENANCE), prov.to_text())
        .map_err(|e| Miss::Failed(format!("{PROVENANCE}: {e}")))?;

    // ---- installed whole, or not at all
    let mut part = part;
    install_whole(&up.cache_root, id, &mut part, &tag)
        .map_err(|e| Miss::Failed(format!("{}: {e}", dir.display())))?;
    let _ = fs::remove_file(unknown_marker(up, id));
    if !profile {
        return Err(Miss::PipelinesOnly(format!(
            "{} has no game.tsv: the provisional profile is derived, and its pipeline list is cached in {} for the prewarm",
            prov.summary(),
            dir.display()
        )));
    }
    Ok(Found::Fetched(dir, prov))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The `.unknown` marker is a file of `Documents`: a commit that is not one must be ignored
    /// (the lookup goes on, for the ref actually asked) and must never be sliced through a
    /// character — it used to panic on `&commit[..12]`.
    #[test]
    fn an_unknown_marker_that_is_not_a_commit_is_ignored() {
        let id = "0100DFA027504000";
        let c40 = "a".repeat(40);
        let now = now_unix();
        assert!(unknown_marker_note(&format!("{c40}\t{now}"), id, now).is_some());
        assert!(unknown_marker_note(&format!("aaaaaaaé\t{now}"), id, now).is_none());
        assert!(unknown_marker_note(&format!("{c40}\t1"), id, now).is_none());
        assert!(unknown_marker_note(&c40, id, now).is_none());
    }

    #[test]
    fn sha1_vectors() {
        let hex = |d: [u8; 20]| d.iter().map(|b| format!("{b:02x}")).collect::<String>();
        assert_eq!(hex(sha1(b"")), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(
            hex(sha1(b"abc")),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
        assert_eq!(
            hex(sha1(
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
            )),
            "84983e441c3bd26ebaae4aa1f95129e5e54670f1"
        );
        // `git hash-object` of "hello\n"
        assert_eq!(
            git_blob_sha1(b"hello\n"),
            "ce013625030ba8dba906f756967f9e9ca394464a"
        );
    }

    #[test]
    fn refs_and_ids() {
        assert!(
            is_title_id("0100C07018CA6000")
                && !is_title_id("0100c07018ca6000")
                && !is_title_id("0100")
        );
        assert!(
            is_safe_ref("main")
                && is_safe_ref("v1.2/x")
                && is_safe_ref("2caac44f409feff3d70c1db50dec7bb6921a5903")
        );
        assert!(
            !is_safe_ref("")
                && !is_safe_ref("../x")
                && !is_safe_ref("a?b")
                && !is_safe_ref("a b")
                && !is_safe_ref("/x")
        );
    }

    #[test]
    fn provenance_round_trip() {
        let p = Provenance {
            repo: REPO.into(),
            git_ref: "main".into(),
            commit: "2caac44f409feff3d70c1db50dec7bb6921a5903".into(),
            id: "0100C07018CA6000".into(),
            fetched_unix: 5,
            files: vec![FileRec {
                name: "game.tsv".into(),
                size: 3,
                blob: "ce013625030ba8dba906f756967f9e9ca394464a".into(),
            }],
            skipped: vec!["README.md".into()],
        };
        assert_eq!(Provenance::parse(&p.to_text()), Some(p.clone()));
        assert_eq!(
            p.summary(),
            "seedds/nxnative@2caac44f409feff3d70c1db50dec7bb6921a5903 dm/games/0100C07018CA6000 (1 files, 3 bytes)"
        );
        // a record that names a file this app never takes is not a record of ours
        let bad = p.to_text().replace("file\tgame.tsv", "file\tpatches.py");
        assert_eq!(Provenance::parse(&bad), None);
    }

    #[test]
    fn validate_dir_reads_and_validates_gzipped_seed_list() {
        use std::io::Write;
        let dir = std::env::temp_dir().join(format!("ibp-up-gz-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("game.tsv"),
            "title_id\t0100C07018CA6000\nprogram_id\t0100C07018CA6000\nname\tTestGame\nromfs_marker\tData/x\nmodules\tmain\nmem_reserve\t0x40000000\nmem_alias\t0x10000000\nmem_stack\t0x10000000\napp_pool\t0xCD500000\nbuild\tv0\t1.0.0\tmain=abcd\n",
        )
        .unwrap();

        let key = "0".repeat(864);
        let content = format!("S\t1111111111111111_b\t0\nR\t{key}\n");
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(content.as_bytes()).unwrap();
        let gz_bytes = gz.finish().unwrap();
        fs::write(dir.join("pso_manifest.tsv.gz"), &gz_bytes).unwrap();

        let known: BTreeSet<String> = SCHEMA_KEYS.iter().map(|s| (*s).to_string()).collect();
        let notes = validate_dir(&dir, "0100C07018CA6000", &known).unwrap();
        assert!(notes.is_empty(), "unexpected notes: {notes:?}");

        // corrupt gzip is rejected cleanly instead of ignored
        fs::write(
            dir.join("pso_manifest.tsv.gz"),
            &gz_bytes[..gz_bytes.len().min(8)],
        )
        .unwrap();
        assert!(validate_dir(&dir, "0100C07018CA6000", &known).is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn bundled_game_table_overrides_validate_against_host_schema() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../app/game-tables");
        let known: BTreeSet<String> = SCHEMA_KEYS.iter().map(|s| (*s).to_string()).collect();
        let mut checked = 0usize;
        for entry in fs::read_dir(&root).expect("read app/game-tables") {
            let entry = entry.unwrap();
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let id = entry.file_name().to_string_lossy().into_owned();
            assert!(
                is_title_id(&id),
                "invalid title ID dir in app/game-tables: {id}"
            );
            if crate::bundled::is_imported(&path) {
                continue; // an upstream profile imported as it is: checked by bundled.rs's test
            }
            let notes = validate_dir(&path, &id, &known)
                .unwrap_or_else(|e| panic!("app/game-tables/{id} failed schema validation: {e}"));
            assert!(
                notes.is_empty(),
                "app/game-tables/{id} has unexpected notes: {notes:?}"
            );
            checked += 1;
        }
        assert!(
            checked >= 19,
            "expected at least 19 game-table override dirs, checked {checked}"
        );
    }

    #[test]
    fn upstream_schema_accepts_new_schema_and_inert_keys() {
        let dir = std::env::temp_dir().join(format!("ibp-up-parity-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("game.tsv"),
            "title_id\t0100C07018CA6000\n\
             program_id\t0100C07018CA6000\n\
             name\tParityTest\n\
             romfs_marker\tData/x\n\
             modules\tmain\n\
             mem_reserve\t0x40000000\n\
             mem_alias\t0x10000000\n\
             mem_stack\t0x10000000\n\
             app_pool\t0xCD500000\n\
             build\tv0\t1.0.0\tmain=abcd\n\
             arch\t64\n\
             graphics\tvulkan\n\
             invalidate_wait\ton\n\
             mem_39bit\ton\n\
             shaderless\ton\n\
             gl_capture_route\t30\t1:A\n\
             glslc_capture_route\t30\t1:A\n\
             vk_capture_route\t30\t1:A\n",
        )
        .unwrap();
        let known: BTreeSet<String> = SCHEMA_KEYS.iter().map(|s| (*s).to_string()).collect();
        let notes = validate_dir(&dir, "0100C07018CA6000", &known).unwrap();
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(notes[0].contains("gl_capture_route"));
        assert!(notes[0].contains("glslc_capture_route"));
        assert!(notes[0].contains("vk_capture_route"));
        let _ = fs::remove_dir_all(&dir);
    }
}
