//! The seams where the stage workers plug in: each trait is one thing the Python chain called out to. `ibuilder-cli`'s adapters
//! wire the stage crates in (the FFI crate for the app); this crate depends on none of them, so it builds and tests alone.
//! `Unwired` adapters fail with a message that names the missing crate.

use crate::config::Config;
use crate::ctx::View;
use crate::error::{PipelineError, Result};
use crate::gate::ShaderMemoryGate;
use crate::log::Log;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

// ---- stage 1: the Switch 2 container ---------------------------------------------------------------------------------

/// `extract_nup`: a `.nup` (cfg `nup`) into the layout an NSP extraction leaves (`extract/ExeFS`, `extract/RomFS.img`, `control.nacp`,
/// `icon.jpg`; DLC into `Documents/games/<id>/aoc`). Returns the title id. The adapter reads `v.cfg`, `v.docs` and logs through `v.log`.
pub trait NupReader: Send + Sync {
    fn extract_nup(&self, v: &View<'_>) -> Result<String>;
}

/// The game's own container (a `.nsp` or a `.xci`, detected from its content) into the same layout a `.nup` read leaves (`extract/ExeFS`, `extract/RomFS.img`,
/// `control.nacp`, `icon.jpg`): the seam `hc-vfs` plugs into. The adapter reads `v.cfg`'s `nsp` and `keys` (a `prod.keys`), and `v.docs` for the fallback
/// extraction folder. Returns the title id as 16 upper-case hex digits.
pub trait NspReader: Send + Sync {
    fn extract_nsp(&self, v: &View<'_>) -> Result<String>;
}

/// `extract_dump`: an unpacked console dump or Switch 2 KaiDump folder (`base/`, `updates/<ver>/`,
/// `dlc/`, flat `exefs/`+`romfs/`, or `game_switch1/`+`game_switch2/`) into the same `extract/`
/// layout as `extract_nsp` (`extract/ExeFS`, `extract/RomFS.img`, `control.nacp`, `icon.jpg`,
/// optional `aoc/<index>.img` and `romfs_programs/<index>.img`). Returns the 16-hex-digit title id.
pub trait DumpReader: Send + Sync {
    fn extract_dump(&self, v: &View<'_>) -> Result<String>;
}

// ---- stage 0/1: the profile ----------------------------------------------------------------------------------------------

pub trait ProfileDeriver: Send + Sync {
    /// `do_profile`: derive the runtime profile from the game in Documents; returns the path of the profile.tsv it wrote.
    fn derive(&self, v: &View<'_>) -> Result<PathBuf>;
    /// `pd.render(tid, profile)`: render `profile.tsv` again from the (corrected) game table in `Documents/profile-derived/<tid>`.
    fn render(&self, v: &View<'_>, tid: &str, profile: &Path) -> Result<()>;
}

// ---- stage 2: the rewrite ----------------------------------------------------------------------------------------------------

pub struct RewriteRequest<'a> {
    /// the NSO (`ExeFS/<module>`)
    pub src: &'a Path,
    /// where the rewrite writes `<module>.patched.bin` (AArch64) or `<module>.{bin,tr.bin,tr.idx,fixups.tsv}` (ARM32) (`rewrite/<module>`)
    pub out_dir: &'a Path,
    pub module: &'a str,
    /// DM_REWRITE_JOBS: threads for the big module's scans; the output is identical for any count
    pub jobs: usize,
    /// Optional widescreen aspect ratio target (e.g. `"16:10"`, `"19.5:9"`, `"21:9"`).
    pub target_aspect: Option<&'a str>,
    /// True when `main.npdm` has `Is64BitInstruction == 0` (32-bit ARM module translated via `arm32_xlate`).
    pub arm32: bool,
    /// Original unpatched NSO when an ExeFS mod (IPS / `.pchtxt`) produced `src`: used to keep inline mod data in `.text` intact.
    pub exefs_orig: Option<&'a Path>,
    /// Optional directory holding Atmosphère cheat files (`<build_id_16>.txt`) to bake into `main` as trampolines.
    pub cheat_dir: Option<&'a Path>,
    /// The title whose rules and tables apply, for another program of a collection; `None`: the config's profile.
    pub title_id: Option<&'a str>,
}

pub trait Rewriter: Send + Sync {
    fn rewrite(&self, req: &RewriteRequest<'_>, v: &View<'_>) -> Result<()>;

    /// The version of the rewriter's code, in the key of a cached rewrite (`crate::rewrite::rewrite_key`): the framework id does not change with it.
    /// Empty: not known, the key does not name it.
    fn code_version(&self) -> &str {
        ""
    }

    /// The files of the game's RomFS (`romfs`: a `DMROMFS1` image, a registered `DMROMFS2` descriptor or a folder), for the NRO modules its NRR files register
    /// (`crate::nro`). `Ok(None)`: this rewriter cannot read a RomFS (the games that load NROs then fail at `nn::ro::LoadModule`, as before).
    fn romfs_files(&self, romfs: &Path, v: &View<'_>) -> Result<Option<Vec<RomfsFile>>> {
        let _ = (romfs, v);
        Ok(None)
    }

    /// Decompress a Zstandard frame (optionally with a raw zstd dictionary), for `.nro.zs`/`.nro.zst` and `Pack/ZsDic.pack.zs` (`crate::nro`).
    /// `Ok(None)`: this rewriter has no zstd decoder (compressed zstd NROs are skipped).
    fn zstd_decompress(&self, data: &[u8], dict: Option<&[u8]>) -> Result<Option<Vec<u8>>> {
        let _ = (data, dict);
        Ok(None)
    }
}

/// Positional reads of one RomFS file.
pub trait RomfsRead: Send + Sync {
    /// Read up to `buf.len()` bytes at `off`; fewer only at the end of the file.
    fn read_at(&self, off: u64, buf: &mut [u8]) -> std::io::Result<usize>;
}

/// One file of a RomFS ([`Rewriter::romfs_files`]).
#[derive(Clone)]
pub struct RomfsFile {
    /// The path in the RomFS, `/`-separated, no leading `/`.
    pub path: String,
    pub len: u64,
    pub data: Arc<dyn RomfsRead>,
}

impl RomfsFile {
    /// `n` bytes at `off`, fewer at the end of the file.
    pub fn read(&self, off: u64, n: usize) -> std::io::Result<Vec<u8>> {
        let mut buf = vec![0u8; n];
        let mut got = 0;
        while got < n {
            let k = self.data.read_at(off + got as u64, &mut buf[got..])?;
            if k == 0 {
                break;
            }
            got += k;
        }
        buf.truncate(got);
        Ok(buf)
    }
}

impl std::fmt::Debug for RomfsFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "RomfsFile({}, {} bytes)", self.path, self.len)
    }
}

// ---- stage 2 and the boot: mods ------------------------------------------------------------------------------------------------------------

/// What `gameapp/mods.py` raised (the Python lets some exceptions through that its own handlers do not catch: see `ibuilder-mods`'s `ModsError`): `exc` is
/// `type(error).__name__`, `msg` is `str(error)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModsFailure {
    pub exc: String,
    pub msg: String,
}

impl std::fmt::Display for ModsFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.exc, self.msg)
    }
}

/// What `mods.plan` found for one module: the digest of the exefs patches of the enabled mods that name it (an input of the rewrite cache key) and the
/// patches themselves, which only the host understands (`token`: handed back to [`ModsHost::apply_module`]).
#[derive(Clone)]
pub struct ModPlanEntry {
    pub digest: String,
    /// `<mod>/<file> [<block>]` of each patch (logs and tests)
    pub labels: Vec<String>,
    pub token: Arc<dyn std::any::Any + Send + Sync>,
}

/// `gameapp/mods.py`: Atmosphere-style mods (IPS / IPS32 / pchtxt exefs patches applied to the NSO before stage 2, RomFS overlay, cheats). `ibuilder-cli`
/// implements it with `ibuilder-mods`; without one the chain builds and boots as it did before mods existed, and says so when a game has mods.
pub trait ModsHost: Send + Sync {
    /// `plan(docs, tid, exe_dir, modules, log, quiet)`: `[(module, entry)]` for the modules some patch names by build id, in the order of `modules`. `quiet`: no log
    /// lines and no `build_ids.txt` (the cache key's own question).
    fn plan(
        &self,
        docs: &Path,
        tid: &str,
        exe_dir: &Path,
        modules: &[String],
        log: &dyn Log,
        quiet: bool,
    ) -> std::result::Result<Vec<(String, ModPlanEntry)>, ModsFailure>;
    /// `apply_module`: the patched copy of the module (`Documents/games/<id>/mods-exefs/<m>`), or `None` when it cannot be made (said in the log).
    fn apply_module(
        &self,
        docs: &Path,
        tid: &str,
        exe_dir: &Path,
        module: &str,
        entry: &ModPlanEntry,
        log: &dyn Log,
    ) -> std::result::Result<Option<PathBuf>, ModsFailure>;
    /// `remove_patched`: the copies go.
    fn remove_patched(&self, docs: &Path, tid: &str);
    /// `exefs_signature`: the enabled mods as they are now. Stage 2 takes it before it plans, so a mod changed while the build runs still asks for a rebuild.
    fn signature(&self, docs: &Path, tid: &str) -> std::result::Result<String, ModsFailure>;
    /// `mark_applied`: what this rewrite saw, for the sheet's "Rebuild to apply". `seen`: the [`ModsHost::signature`] taken before the plan; `None`: it could not be
    /// computed then, the files are read now.
    fn mark_applied(
        &self,
        docs: &Path,
        tid: &str,
        seen: Option<&str>,
        log: &dyn Log,
    ) -> std::result::Result<(), ModsFailure>;
    /// `apply_boot`: `DM_ROMFS_OVERLAY` and `DM_CHEATS` into `env` (a switch the environment already names wins). Returns what it set.
    fn apply_boot(
        &self,
        docs: &Path,
        tid: &str,
        log: &dyn Log,
        env: &dyn crate::env::Env,
    ) -> std::result::Result<BTreeMap<String, String>, ModsFailure>;
}

// ---- stage 3: the shaders ---------------------------------------------------------------------------------------------------------

/// A native tool run in process: `argv` as `subprocess` would get it, program name first; the result is `(returncode, stdout, stderr)`.
#[derive(Clone, Debug, Default)]
pub struct ToolOutput {
    pub rc: i32,
    pub stdout: String,
    pub stderr: String,
}
pub type ToolFn = Arc<dyn Fn(&[String]) -> ToolOutput + Send + Sync>;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MemXlateItem {
    pub spv: Vec<u8>,
    pub reader_spv: Option<Vec<u8>>,
    pub res_json: Vec<u8>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MemXlateOutput {
    pub items: BTreeMap<String, MemXlateItem>,
    pub stderr: String,
    pub rc: i32,
}

pub type XlateMemFn = Arc<dyn Fn(&str, &[(&str, &[u8])]) -> Option<MemXlateOutput> + Send + Sync>;
pub type SpvcMemFn = Arc<dyn Fn(&[u8], &[String]) -> Option<ToolOutput> + Send + Sync>;

/// The tools the shader chain calls (all third-party and staying so: the engine's `dmsh_xlate` over Ryujinx.Graphics.Shader, C#, SPIRV-Cross, C, and for OpenGL games
/// glslang, C++: `glslangValidator`'s command line, in the app `gameapp_glslang` of `app/c/glslang_cli.cpp`). `glslang: None`: an OpenGL game's GLSL cannot be compiled
/// (`ibuilder_glvk::tools::NO_GLSLANG` per shader), every other game is unaffected.
#[derive(Clone)]
pub struct ShaderTools {
    pub xlate: ToolFn,
    pub spirv_cross: ToolFn,
    pub glslang: Option<ToolFn>,
    pub xlate_mem: Option<XlateMemFn>,
    pub spirv_cross_mem: Option<SpvcMemFn>,
}

impl ShaderTools {
    /// Every call goes through the memory/thermal gate (`gate.wrap` in Python).
    pub fn gated(&self, gate: &Arc<ShaderMemoryGate>) -> ShaderTools {
        let wrap = |f: &ToolFn| -> ToolFn {
            let f = f.clone();
            let gate = gate.clone();
            Arc::new(move |argv: &[String]| gate.run(|| f(argv)))
        };
        let xlate_mem = self.xlate_mem.as_ref().map(|f| {
            let f = f.clone();
            let gate = gate.clone();
            Arc::new(move |jobs: &str, codes: &[(&str, &[u8])]| gate.run(|| f(jobs, codes)))
                as XlateMemFn
        });
        let spirv_cross_mem = self.spirv_cross_mem.as_ref().map(|f| {
            let f = f.clone();
            let gate = gate.clone();
            Arc::new(move |spv: &[u8], argv: &[String]| gate.run(|| f(spv, argv))) as SpvcMemFn
        });
        ShaderTools {
            xlate: wrap(&self.xlate),
            spirv_cross: wrap(&self.spirv_cross),
            glslang: self.glslang.as_ref().map(wrap),
            xlate_mem,
            spirv_cross_mem,
        }
    }
}

/// Where a backend that knows which readers its split used leaves that record (`ibuilder_shadersplit::record`: `revs`, `uses` and `unknown` rows, tab-separated): beside the split's
/// `tables/` folder, `<work>/split.record`. Stage 3 copies its rows into the library's `pack.txt` (`split-revs`, `split-uses`, `split-unknown`) for a targeted re-split.
pub fn split_record_path(tables_dir: &Path) -> PathBuf {
    tables_dir.with_file_name("split.record")
}

/// One reader family of the split and its revision now (`ibuilder_shadersplit::record::READERS`): a library whose record names another revision of a reader it used is split again
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SplitReader {
    pub name: String,
    pub rev: u32,
    /// the unknown kinds the reader would read: `.ext`, or `#<hex prefix of the first bytes>`
    pub claims: Vec<String>,
}

/// What `stale` compares a library's record with: this build's reader revisions, and the revisions a library without a record is taken to have
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SplitRevisions {
    pub readers: Vec<SplitReader>,
    pub legacy: BTreeMap<String, u32>,
}

/// Callback decoding one Oodle / LZ5 compressed block into `raw_len` bytes.
pub type OodleDecodeFn =
    Arc<dyn Fn(&[u8], usize, bool) -> std::result::Result<Vec<u8>, String> + Send + Sync>;

/// An active Oodle decoder session (closed on drop).
pub trait OodleSession: Send + Sync {
    fn decode_fn(&self) -> OodleDecodeFn;
}

/// Provides an Oodle decoder session during stage 3 (in-process on iOS, `dmhost` pool on macOS).
pub trait OodleProvider: Send + Sync {
    fn needs_framework(&self) -> bool;
    fn open(
        &self,
        framework_or_flat: &Path,
        flat_dir: &Path,
        modules: &str,
        log: &dyn Log,
    ) -> Result<Box<dyn OodleSession>>;
}

/// The format readers installed over the air (docs/OTA-READERS.md) a run may use: `Documents`, where their signed packs are, and the publishers the player trusts (config `format_readers`: full
/// fingerprints). The backend checks every pack again, at every use.
#[derive(Clone, Copy, Debug)]
pub struct FormatReaders<'a> {
    pub docs: &'a Path,
    pub trusted: &'a str,
}

pub struct SplitRequest<'a> {
    pub romfs: &'a Path,
    pub main_nso: &'a Path,
    pub pkg_dir: &'a Path,
    pub tables_dir: &'a Path,
    /// the folder holding the game's table folder (`dirname(derived)`)
    pub profile_dir: &'a Path,
    pub game_id: &'a str,
    pub dlc: &'a [PathBuf],
    /// sibling program RomFS roots/images for Switch 2 Editions (`--sibling-roms` in `shader_split.py`)
    pub sibling_roms: &'a [PathBuf],
    /// reading threads
    pub jobs: usize,
    /// where finished jobs are kept (`<work>/splitjobs`): an interrupted split resumed gives the same bytes as one that was not
    pub memo_dir: &'a Path,
    /// every job the split submits goes through the gate
    pub gate: &'a Arc<ShaderMemoryGate>,
    /// optional Oodle / LZ5 decoder callback when the game's containers use Oodle
    pub oodle: Option<OodleDecodeFn>,
    /// without `oodle`: blocks that only DLC shader archives hold and the built-in decoder cannot read leave those shaders out instead of failing with
    /// [`DLC_MISSES_ONLY`] (the game's decoder was tried, or cannot be had). A collection's other programs that only that decoder reads are then left out too
    pub dlc_shaders_optional: bool,
    /// optional runtime GLSLC capture directory (`DM_GLSLC_CAPTURE` / `<game_dir>/glslc_capture`)
    pub glslc_capture: Option<&'a Path>,
    /// optional `glslc_play.json` list of runtime-captured GLSLC outputs
    pub glslc_play: Option<&'a Path>,
    /// the files no reader opens are searched byte by byte whatever the game's format (`shaderpack::shader_carve_wanted`, recorded in `pack.txt` from the same value)
    pub carve: bool,
    /// None: no format reader but the app's own
    pub format_readers: Option<FormatReaders<'a>>,
}

/// In a split's error: every block the built-in Oodle decoder could not read is in a DLC's shader archives, so the game can be built without them
/// ([`SplitRequest::dlc_shaders_optional`]).
pub const DLC_MISSES_ONLY: &str = "(all in DLC shader archives)";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SplitResult {
    pub shaders: usize,
    pub jobs_reused: usize,
    pub jobs_ran: usize,
}

pub struct BuildRequest<'a> {
    pub pkg_dir: &'a Path,
    pub profile_dir: &'a Path,
    pub game_id: &'a str,
    pub out_dir: &'a Path,
    pub chain: &'a str,
    pub jobs: usize,
    /// write the c1_full / cb_extent tables (cfg `shader_tables` != 0)
    pub tables: bool,
    /// build the "pulling" libraries (Metal 4 pipelines)
    pub pulling: bool,
    /// the translation cache folder (shared `Documents/shadercache`, or the work folder's `cas`)
    pub cas: &'a Path,
    pub tools: &'a ShaderTools,
    /// emit AIR (`.metallib`, `.metal` fallback) rather than `.metal` only: stage 3's `shaderpack::air_emit_wanted`, which pack.txt records as its `air_emit` row
    pub air_emit: bool,
    /// the shaders whose converted library Metal refused on this device (`shaders::air_refused`): kept as `.metal`
    pub air_refused: &'a std::collections::BTreeSet<String>,
}

pub struct LiveEntry {
    pub key: String,
    pub ctl: Vec<u8>,
    pub code: Vec<u8>,
}

pub struct LiveRequest<'a> {
    pub entries: &'a [LiveEntry],
    pub pack: &'a Path,
    pub derived: &'a Path,
    pub game_id: &'a str,
    pub work: &'a Path,
    pub chain: &'a str,
    pub tools: &'a ShaderTools,
    pub cas: Option<&'a Path>,
    /// emit AIR as the library this translation joins was built (its pack.txt `air_emit` row, `shaders::pack_air_emit`), whatever the settings say by now:
    /// the translation-cache key includes it, so a live translation made otherwise would neither match the pack nor share its cache entries
    pub air_emit: bool,
    /// None: shaders the library lacks. Some, with the folder of the learned shaders: shaders the game has as converted libraries that Metal refused, whose Metal text is asked for
    /// (`LiveResult::files` then holds `.metal` files only, and `air_emit` says nothing)
    pub refused: Option<&'a Path>,
}

#[derive(Default)]
pub struct LiveResult {
    /// key -> the stage it was translated for
    pub ok: BTreeMap<String, String>,
    /// key -> why it was refused
    pub bad: BTreeMap<String, String>,
    /// the files the host reads, by name
    pub files: BTreeMap<String, Vec<u8>>,
}

pub trait ShaderBackend: Send + Sync {
    /// The shader split this build runs, as a short digest ("-" when unknown): a split that finds more shaders is not a chain change, so the
    /// library's chain alone cannot say it is out of date (`split_version`).
    fn split_version(&self) -> String;
    /// The shader chain this backend builds libraries for (and stamps them with); None: it does not say. Stage 3 stops by name when it is not the host's (`shader_chain`).
    fn shader_chain(&self) -> Option<String> {
        None
    }
    /// The split's per-reader revisions (None: only `split_version` says whether a library is current). With them, a library is split again only when a reader its game needs changed.
    fn split_revisions(&self) -> Option<SplitRevisions> {
        None
    }
    /// For a library split before records existed: which readers its game's files need (the record's text: `uses` and `unknown` rows), from the RomFS, the DLC and the library's shader
    /// map; None when the backend cannot tell (the library is then split again when any reader changed)
    fn split_probe(
        &self,
        _romfs: &Path,
        _dlc: &[PathBuf],
        _shader_map: Option<&Path>,
    ) -> Option<String> {
        None
    }
    /// What the format readers installed over the air say of a library whose split is current for the app's own readers: `Stale` (why, after « was ... »), `Kept` with the `split-ota` row that
    /// replaces its own (they recognise none of its files: not looked at again), or None. `had`, `unknown`: the `ota` and `unknown` rows of its record.
    fn format_readers_verdict(
        &self,
        _readers: &FormatReaders<'_>,
        _had: &str,
        _unknown: Option<&str>,
        _romfs: &Path,
        _dlc: &[PathBuf],
    ) -> Option<crate::shaders::SplitVerdict> {
        None
    }
    /// The files of a game no reader recognises, one line a kind: what a missing format reader would be written from. For the log of a game without shaders.
    fn unknown_containers(&self, _romfs: &Path, _dlc: &[PathBuf]) -> Vec<String> {
        Vec::new()
    }
    /// Fingerprint of the on-device AIR compiler (`ibuilder_air::COMPILER_FP`), when present.
    fn air_compiler_fp(&self) -> Option<String> {
        None
    }
    /// Makes the game's RomFS readable by this backend's readers before stage 3: a DirectArchive image (`DMROMFS2`, its data in the game's container)
    /// gets its sidecar opened with the run's keys and registered, so nobody reads the image's hole. `Ok(Some(line))`: done now, `line` for the log;
    /// `Ok(None)`: nothing to do; `Err`: the image cannot be read, by name.
    fn prepare_romfs(&self, _romfs: &Path, _v: &View<'_>) -> Result<Option<String>> {
        Ok(None)
    }
    fn split(&self, req: &SplitRequest<'_>, log: &dyn Log) -> Result<SplitResult>;
    /// Translate and write the library image; returns its path (`b-<chain>.img`).
    fn build(&self, req: &BuildRequest<'_>, progress: &mut dyn FnMut(&str)) -> Result<PathBuf>;
    /// A finished build leaves its single-file cache whole when the cache is not kept, since stage 3 removes it right after; called when it stays on the drive after all
    /// (a pause or a failure after the translation, another paused build): it is cut back to its limit.
    fn compact_left_cache(&self, _cas: &Path, _chain: &str) {}
    /// Shaders the running game lacks, translated while it plays (paches/0008).
    fn live_translate(&self, req: &LiveRequest<'_>, log: &dyn Log) -> Result<LiveResult>;
    /// The engine's `finish()` rewrite sequence (`tools/shader_post.py`) over a captured manifest; returns its rc.
    fn post_rewrite(&self, _manifest: &Path, _out: &Path, _log: &dyn Log) -> Result<i32> {
        Err(PipelineError::failed(
            "shader post-rewrites are not available in this build",
        ))
    }
    // ---- games without NVN shaders: the host's GL / Vulkan layers (ibuilder-glvk; crate::layers) ----
    /// The version of the layer libraries this backend writes (`ibuilder_glvk::layer_version`); `-`: it writes none.
    fn layer_version(&self) -> String {
        "-".to_string()
    }
    /// A game whose NVN split found no shader: `Ok(None)` when it draws with NVN (or this backend has no layer support), `Ok(Some)` when its GL / Vulkan layer
    /// library was written into `req.out_dir` (`vk/` or `gl/`), `Err` when it is a GL / Vulkan game whose library could not be made.
    fn build_layer(&self, _req: &LayerRequest<'_>, _log: &dyn Log) -> Result<Option<LayerResult>> {
        Ok(None)
    }
    /// An NVN game's OpenGL shaders captured at run time (crate::glcapture): the GL layer library of the GLSL found in `roots` (folders of `<key>.vert` /
    /// `<key>.frag`), written into `req.out_dir` (`gl/`); `req.romfs`, `req.main_nso` and `req.dlc` are not read. `Ok(None)`: this backend has no layer support.
    fn build_gl(
        &self,
        _req: &LayerRequest<'_>,
        _roots: &[PathBuf],
        _log: &dyn Log,
    ) -> Result<Option<LayerResult>> {
        Ok(None)
    }
}

/// [`ShaderBackend::build_layer`]'s inputs: the roots the engine's NSP script gives `vk_shaders.py` / `gl_shaders.py`
pub struct LayerRequest<'a> {
    /// The layer the game's profile names (`vk`, `gl`: `layers::named_by_profile`); `None`: the backend decides from what `main` imports, which says nothing for a game that links
    /// several (Mewgenics: NVN and Vulkan)
    pub named: Option<&'static str>,
    pub romfs: &'a Path,
    pub main_nso: &'a Path,
    pub dlc: &'a [PathBuf],
    /// Optional runtime Vulkan SPIR-V capture folder (`Documents/games/<tid>/vk_capture`, `DM_VK_CAPTURE`).
    pub vk_capture: Option<&'a Path>,
    /// the pack folder being made: the library goes to `<out_dir>/vk/` or `<out_dir>/gl/`
    pub out_dir: &'a Path,
    /// scratch files of the tools
    pub work: &'a Path,
    pub jobs: usize,
    /// SPIRV-Cross (gated); the GL layer's glslang is the backend's own
    pub tools: &'a ShaderTools,
    /// `shader_air_emit` ([`crate::shaderpack::air_emit_wanted`]): the Vulkan functions whose MSL interface the AIR compiler provably matches also go to
    /// `<out_dir>/vk/air/<key>.metallib` (`ibuilder_glvk::air`); the host's loader prefers them and keeps the `.metal` source for the rest
    pub air: bool,
}

#[derive(Clone, Debug, Default)]
pub struct LayerResult {
    /// `vk` or `gl`
    pub api: String,
    pub shaders: usize,
    /// what the tools printed (failed shaders, skipped stages)
    pub lines: Vec<String>,
    /// AIR libraries written (`vk/air/`): 0 unless [`LayerRequest::air`]
    pub air: usize,
}

// ---- stage 4: assemble and sign ----------------------------------------------------------------------------------------------

/// One sibling program's flat directory and modules for multi-program Mach-O assembly (`p<N>`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssembleProgram {
    pub tag: String,
    pub flat: PathBuf,
    pub modules: Vec<String>,
}

pub struct AssembleRequest<'a> {
    /// the prebuilt host dylib the assembler grafts the game onto
    pub host: &'a Path,
    /// the framework executable to write (`DmGameProbe.framework/DmGameProbe`)
    pub out: &'a Path,
    /// `<name>.patched.bin` + `.fixups.tsv` (+ `.gates.tsv` ...) per module
    pub flat: &'a Path,
    pub modules: &'a [String],
    /// Section/segment tag for the primary program (`""` for single-program, `"p0"` for multi-program).
    pub tag: &'a str,
    /// Additional sibling programs (`p1`, `p2`, …) to embed into the same Mach-O dylib.
    pub extra_programs: &'a [AssembleProgram],
}

#[derive(Clone, Debug, Default)]
pub struct AssembleInfo {
    /// load commands written, when the assembler says
    pub ncmds: Option<u32>,
}

pub trait Assembler: Send + Sync {
    fn assemble(&self, req: &AssembleRequest<'_>, v: &View<'_>) -> Result<AssembleInfo>;
}

/// What `_dmgameapp.sign` returned: `(rc, mode, identifier, err)`. rc: 0 signed; 10 no embedded.mobileprovision, 11 unreadable, 12 no certificate
/// in this app's Keychain, 13 the item carries no .p12, 14 the .p12's passphrase does not fit the shim's 511-byte buffer, 20 the signer itself refused (`err` then holds its message).
#[derive(Clone, Debug, Default)]
pub struct SignOutcome {
    pub rc: i32,
    pub mode: String,
    pub identifier: String,
    pub err: String,
}

pub trait Signer: Send + Sync {
    /// Sign `<framework_dir>/<exe>` in process (adhoc, or with the device identity when the app carries a provisioning profile).
    fn sign(&self, framework_dir: &Path, exe: &str, v: &View<'_>) -> SignOutcome;
    /// Sign `<framework_dir>/<exe>` AD HOC, with no identity: what stage 4b falls back to when [`Signer::sign`] found no identity on this install (rc 10, 12, 13:
    /// `assemble::adhoc_fallback`). Such a framework cannot be played inside the app on a device, but an installer re-signs it in an exported IPA (`Export as its own app`).
    /// `None`: this signer has no ad hoc mode, and the build fails as it did before the fallback existed.
    fn sign_adhoc(&self, _framework_dir: &Path, _exe: &str, _v: &View<'_>) -> Option<SignOutcome> {
        None
    }
    /// This app's own CodeDirectory identifier (the framework is signed *as this app*, docs/SIGN-IN-APP.md)
    fn identifier(&self) -> String {
        "dev.ibuilder.app".to_string()
    }
}

// ---- stage 5: the boot -------------------------------------------------------------------------------------------------------------

pub struct BootRequest<'a> {
    pub framework: &'a Path,
    /// the folder of the rewritten modules (`flat/`)
    pub patched: &'a Path,
    /// `main subsdk0 sdk`
    pub modules: &'a str,
    pub profile: &'a Path,
    pub romfs: &'a str,
    /// time limit in seconds; 0 = none
    pub seconds: i64,
}

/// `(stage, guest)`: stage 0 = the guest was called and came back, 3 = dlopen failed, 4 = dm_host_probe_boot not found; guest = its own
/// return value, -1 while it was never called.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BootResult {
    pub stage: i32,
    pub guest: i32,
}

pub trait BootHost: Send + Sync {
    /// dlopen the framework and run the guest. The process environment has been committed already (`ProcessEnv::commit`).
    fn boot(&self, req: &BootRequest<'_>, v: &View<'_>) -> BootResult;
}

// ---- the game's settings screen ------------------------------------------------------------------------------------------------------

/// The engine's `dm/games/settings.py`: the rows of `settings.tsv` whose condition holds for THIS game (its profile's macros, its rewritten
/// modules' fixups, its languages from `control.nacp`, its graphics API) as the JSON document the app's settings sheet draws. The pipeline
/// post-processes it (`settings::write_launcher_settings`).
pub trait LauncherBase: Send + Sync {
    fn base_document(
        &self,
        v: &View<'_>,
        tid: &str,
        main_dir: &Path,
        control: &Path,
        gfxapi: &str,
    ) -> Result<serde_json::Value>;
}

// ---- the set ---------------------------------------------------------------------------------------------------------------------------

#[derive(Clone)]
pub struct Adapters {
    pub nup: Option<Arc<dyn NupReader>>,
    /// `.nsp` / `.xci` (cfg `nsp`); `None`: no container reader in this build
    pub nsp: Option<Arc<dyn NspReader>>,
    /// unpacked dump folder (`base/`/`updates/`/`dlc/` or KaiDump, cfg `dump`); `None`: no dump reader in this build
    pub dump: Option<Arc<dyn DumpReader>>,
    pub profile: Arc<dyn ProfileDeriver>,
    pub rewriter: Arc<dyn Rewriter>,
    pub shaders: Option<Arc<dyn ShaderBackend>>,
    pub tools: Option<ShaderTools>,
    pub assembler: Arc<dyn Assembler>,
    pub signer: Arc<dyn Signer>,
    pub boot: Option<Arc<dyn BootHost>>,
    pub launcher: Option<Arc<dyn LauncherBase>>,
    /// `gameapp/mods.py`; `None`: no mods support in this build
    pub mods: Option<Arc<dyn ModsHost>>,
    /// Oodle / LZ5 decoder provider for stage 3 (in-process on iOS, `dmhost` pool on macOS).
    pub oodle: Option<Arc<dyn OodleProvider>>,
}

impl Adapters {
    /// Every worker missing: each stage fails with a message that says which crate to wire.
    pub fn unwired() -> Adapters {
        Adapters {
            nup: None,
            nsp: None,
            dump: None,
            profile: Arc::new(Unwired("ibuilder-profile")),
            rewriter: Arc::new(Unwired("ibuilder-rewrite")),
            shaders: None,
            tools: None,
            assembler: Arc::new(Unwired("ibuilder-macho")),
            signer: Arc::new(Unwired("ibuilder-sign")),
            boot: None,
            launcher: None,
            mods: None,
            oodle: None,
        }
    }
}

/// A worker that is not wired in this build.
pub struct Unwired(pub &'static str);

impl Unwired {
    fn err<T>(&self, what: &str) -> Result<T> {
        Err(PipelineError::failed(format!(
            "{what}: the {} stage worker is not wired into this build (add the crate through the adapters)",
            self.0
        )))
    }
}

impl ProfileDeriver for Unwired {
    fn derive(&self, _v: &View<'_>) -> Result<PathBuf> {
        self.err("profile")
    }
    fn render(&self, _v: &View<'_>, _tid: &str, _profile: &Path) -> Result<()> {
        self.err("profile render")
    }
}
impl Rewriter for Unwired {
    fn rewrite(&self, _req: &RewriteRequest<'_>, _v: &View<'_>) -> Result<()> {
        self.err("rewrite")
    }
}
impl Assembler for Unwired {
    fn assemble(&self, _req: &AssembleRequest<'_>, _v: &View<'_>) -> Result<AssembleInfo> {
        self.err("assemble")
    }
}
impl Signer for Unwired {
    fn sign(&self, _d: &Path, _e: &str, _v: &View<'_>) -> SignOutcome {
        SignOutcome {
            rc: 20,
            mode: "unwired".into(),
            identifier: self.identifier(),
            err: format!("the {} stage worker is not wired into this build", self.0),
        }
    }
}

/// `cfg` helper shared by the adapters: the `host_dylib` row.
pub fn host_dylib(cfg: &Config) -> Result<PathBuf> {
    cfg.get("host_dylib")
        .map(PathBuf::from)
        .ok_or_else(|| PipelineError::missing("host_dylib is not in the config"))
}
