//! The chain driver: stage 0/1 derive the profile, stage 2 rewrite, stage 3 shaders, stage 4 assemble and sign, stage 5 boot, with the settings, the memory
//! lines, the interrupted-run markers, the resume, the timings row and the logs around them. Workers are `adapters`; each step here is a `Stage`.
//!
//! Result codes: 0 every stage that ran succeeded (or had nothing to build: `shaders=none (...)`); 1 a stage that must succeed failed (NUP read, profile,
//! rewrite) or a boot-only launch whose boot did not run; 2 no `extract_out` in the config; 3 boot-only had nothing to boot; 4 no shader library
//! ([`RC_NO_SHADER_LIBRARY`]); 5 no framework: the assembly or the signature failed (wins over 4); 75 the chain ended on purpose to be restarted (memory
//! between the rewrite and the shaders); 130 cancelled, 131 paused by the user. `ChainReport::status` says which stage failed.

use crate::boot::{boot_after_build, boot_only};
use crate::config::Config;
use crate::ctx::Ctx;
use crate::error::{PipelineError, Result};
use crate::markers::{
    RESTART_WHY, container_unchanged, drop_container_stamp, note_container, note_killed_run,
    restart_for_shaders, take_continue, write_pipeline_boot,
};
use crate::memory::mem_line;
use crate::profile::{
    drop_exefs, invalidate_previous_build, invalidate_previous_build_keeping_stage1,
    profile_modules_in, save_game_icon, save_game_identity,
};
use crate::rewrite::{do_rewrite, patched_dir};
use crate::settings::write_launcher_settings;
use crate::shaderpack::use_config_paths;
use crate::shaders::stage_shaders;
use crate::stage::{Stage, StageId, StageOutcome, write_stage};
use crate::stop;
use crate::util::{is_file, utc_now_iso};
use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Instant;

pub const RC_OK: i32 = 0;
pub const RC_FAILED: i32 = 1;
pub const RC_NO_EXTRACT_OUT: i32 = 2;
pub const RC_NOTHING_TO_BOOT: i32 = 3;
/// Stage 3 had to build the game's shader library and could not (`shaders=failed (no library: ...)`). The chain still goes on to the assembly, but boots
/// nothing and writes no framework stamp; a boot-only launch refuses the boot. A game with no library draws nothing.
pub const RC_NO_SHADER_LIBRARY: i32 = 4;
/// No framework: the assembly or the signature failed (`assemble=failed`). Nothing was stamped or booted. When stage 3 failed too, this is the code (the game
/// has neither), and the status names both.
pub const RC_NO_FRAMEWORK: i32 = 5;
pub const RC_RESTART: i32 = crate::state::RESTART_RC;
pub const RC_CANCELLED: i32 = 130;
/// The run was paused by the user (`stop::request(stop::PAUSE)`, the app's Pause): it stopped at the next safe point and kept everything (the shader cache, the rewrite cache, the split's jobs), so a
/// later run continues from there. 131 is next to 130 (cancelled) and unused by anything else the chain returns (0, 1, 2, 3, 4, 5, 75, 130).
pub const RC_PAUSED: i32 = 131;

/// What a chain run produced.
#[derive(Debug, Clone)]
pub struct ChainReport {
    pub rc: i32,
    /// per stage: `ok`, `none (...)` (stage 3 with nothing to build: no chain in the config, `shader_build=0`, a game whose split finds no shader), `failed`, `failed (no library: ...)`
    /// (stage 3 that was to build a library and could not: it does not stop the chain, but it is a failure)
    pub status: BTreeMap<String, String>,
    /// the row's result: `ok`, `failed (stage, ...)`, `paused: ...`, `failed`
    pub result: String,
    pub framework: Option<PathBuf>,
    pub flat: Option<PathBuf>,
}

/// The status of a stage 3 that had to build the game's shader library and could not (`failed (no library: ...)`), or `None`. `none (...)` (nothing to build) is not a failure.
pub fn shader_library_failure(status: &BTreeMap<String, String>) -> Option<&str> {
    status
        .get("shaders")
        .map(String::as_str)
        .filter(|v| v.starts_with("failed"))
}

impl ChainReport {
    /// True when every stage that ran succeeded (or reports "none": nothing to build). A `failed (...)` stage 3 is not ok.
    pub fn all_ok(&self) -> bool {
        self.rc == 0
            && self
                .status
                .values()
                .all(|v| v == "ok" || v.starts_with("none"))
    }
}

// ---- the stages ----------------------------------------------------------------------------------------------------------------------------------

/// Stage 1 for a Switch 2 game: its `.nup` container read in this process (`extract_nup`).
pub struct NupStage;
impl Stage for NupStage {
    fn id(&self) -> StageId {
        StageId::Nup
    }
    fn run(&self, ctx: &mut Ctx) -> Result<StageOutcome> {
        let nup = ctx.adapters.nup.clone().ok_or_else(|| {
            PipelineError::failed("reading a Switch 2 package: no NUP reader in this build")
        })?;
        let extract = ctx
            .cfg
            .get("extract_out")
            .map(PathBuf::from)
            .unwrap_or_else(|| ctx.docs.extract());
        write_stage(
            &ctx.docs,
            1,
            5,
            &format!(
                "reading the Switch 2 package ({})",
                Path::new(ctx.cfg.get_or("nup", ""))
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default()
            ),
            Some(&*ctx.log),
        );
        let t0 = Instant::now();
        nup.extract_nup(&ctx.view())?;
        ctx.log(&format!(
            "nup: read in {:.1}s -> {}",
            t0.elapsed().as_secs_f64(),
            extract.display()
        ));
        ctx.cfg.set(
            "exe_dir",
            extract.join("ExeFS").to_string_lossy().into_owned(),
        );
        Ok(StageOutcome::Done)
    }
}

/// Stage 1 for a `.nsp` / `.xci` game: the container read in this process (`extract_nsp`: `hc-vfs`), into the same `extract/` layout the `.nup` path writes. The
/// stage is the `nup` row of the status map and of the timings: both are stage 1, whichever container it read.
pub struct NspStage;
impl Stage for NspStage {
    fn id(&self) -> StageId {
        StageId::Nup
    }
    fn run(&self, ctx: &mut Ctx) -> Result<StageOutcome> {
        let reader = ctx.adapters.nsp.clone().ok_or_else(|| {
            PipelineError::failed(
                "reading a .nsp/.xci package: no container reader in this build (hc-vfs)",
            )
        })?;
        let extract = ctx
            .cfg
            .get("extract_out")
            .map(PathBuf::from)
            .unwrap_or_else(|| ctx.docs.extract());
        let name = Path::new(ctx.cfg.get_or("nsp", ""))
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        write_stage(
            &ctx.docs,
            1,
            5,
            &format!("reading the game package ({name})"),
            Some(&*ctx.log),
        );
        let t0 = Instant::now();
        let tid = reader.extract_nsp(&ctx.view())?;
        let f = apply_extract_fields(ctx, &extract);
        // apparent size, and what the file really occupies: a DirectArchive descriptor is a hole of the RomFS's size holding only its header and index
        let (romfs, allocated) = f
            .romfs
            .as_ref()
            .and_then(|p| fs::metadata(p).ok())
            .map(|m| {
                use std::os::unix::fs::MetadataExt;
                (m.len(), m.blocks() * 512)
            })
            .unwrap_or((0, 0));
        let held = if allocated < romfs / 2 {
            format!(
                " apparent, {allocated} on disk: a DirectArchive descriptor, the data stays in the container"
            )
        } else {
            String::new()
        };
        ctx.log(&format!(
            "stage 1/5 nsp: {name} read in {:.1}s -> {} (title {tid}, {} modules, RomFS.img {romfs} bytes{held})",
            t0.elapsed().as_secs_f64(),
            extract.display(),
            f.modules.len()
        ));
        Ok(StageOutcome::Done)
    }
}

/// Stage 1 for an unpacked dump folder (`base/`/`updates/`/`dlc/` or KaiDump): reads the folder
/// through `extract_dump` (`hc_vfs::dump`) into the same `extract/` layout as `NspStage` / `NupStage`.
pub struct DumpStage;
impl Stage for DumpStage {
    fn id(&self) -> StageId {
        StageId::Nup
    }
    fn run(&self, ctx: &mut Ctx) -> Result<StageOutcome> {
        let reader = ctx.adapters.dump.clone().ok_or_else(|| {
            PipelineError::failed(
                "reading an unpacked dump folder: no dump reader in this build (hc-vfs)",
            )
        })?;
        let extract = ctx
            .cfg
            .get("extract_out")
            .map(PathBuf::from)
            .unwrap_or_else(|| ctx.docs.extract());
        let name = Path::new(ctx.cfg.get_or("dump", ""))
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        write_stage(
            &ctx.docs,
            1,
            5,
            &format!("reading the dump folder ({name})"),
            Some(&*ctx.log),
        );
        let t0 = Instant::now();
        let tid = reader.extract_dump(&ctx.view())?;
        let f = apply_extract_fields(ctx, &extract);
        let romfs = f
            .romfs
            .as_ref()
            .and_then(|p| fs::metadata(p).ok())
            .map(|m| m.len())
            .unwrap_or(0);
        ctx.log(&format!(
            "stage 1/5 dump: {name} packed in {:.1}s -> {} (title {tid}, {} modules, RomFS.img {romfs} bytes)",
            t0.elapsed().as_secs_f64(),
            extract.display(),
            f.modules.len()
        ));
        Ok(StageOutcome::Done)
    }
}

/// What an extraction left in `extract/`, as the config rows the rest of the chain reads.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExtractFields {
    pub exe_dir: PathBuf,
    pub romfs: Option<PathBuf>,
    pub modules: Vec<String>,
    pub icon: Option<PathBuf>,
}

/// The modules of an ExeFS: the files that are NSOs, `main` first, then the rest in name order. `rtld` is left out (the loader is not one of the profile's modules,
/// and the `.nup` path never lists it either); `main.npdm` is not an NSO and is not a module.
pub fn modules_of(exe_dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let Ok(rd) = fs::read_dir(exe_dir) else {
        return out;
    };
    for e in rd.flatten() {
        if !e.file_type().map(|t| t.is_file()).unwrap_or(false) {
            continue;
        }
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || name == "rtld" {
            continue;
        }
        let mut magic = [0u8; 4];
        let nso = fs::File::open(e.path())
            .and_then(|mut f| f.read_exact(&mut magic))
            .is_ok()
            && &magic == b"NSO0";
        if nso {
            out.push(name);
        }
    }
    out.sort();
    if let Some(i) = out.iter().position(|m| m == "main") {
        let main = out.remove(i);
        out.insert(0, main);
    }
    out
}

/// The fields an extraction holds, read back from it: `extract/ExeFS`, `extract/RomFS.img`, `extract/icon.jpg` (the last two `None` when the extraction wrote none).
pub fn extract_fields(extract: &Path) -> ExtractFields {
    let exe_dir = extract.join("ExeFS");
    ExtractFields {
        modules: modules_of(&exe_dir),
        romfs: Some(extract.join("RomFS.img")).filter(|p| is_file(p)),
        icon: Some(extract.join("icon.jpg")).filter(|p| is_file(p)),
        exe_dir,
    }
}

/// Put what an extraction holds into the config rows the rest of the chain reads (`exe_dir`, `romfs`, `modules`, `icon`): the same fields the `.nup` path leaves
/// behind, so a `.nsp` / `.xci` build starts from the same config. `modules` replaces the config's own list only when the extraction lists some, and the change is
/// logged like the profile's list is.
pub fn apply_extract_fields(ctx: &mut Ctx, extract: &Path) -> ExtractFields {
    let f = extract_fields(extract);
    ctx.cfg
        .set("exe_dir", f.exe_dir.to_string_lossy().into_owned());
    if let Some(r) = &f.romfs {
        ctx.cfg.set("romfs", r.to_string_lossy().into_owned());
    }
    if let Some(i) = &f.icon {
        ctx.cfg.set("icon", i.to_string_lossy().into_owned());
    }
    if !f.modules.is_empty() {
        let list = f.modules.join(" ");
        if ctx.cfg.get("modules") != Some(list.as_str()) {
            ctx.log(&format!(
                "modules: {list} (listed in the extraction; the config said '{}')",
                ctx.cfg.get_or("modules", "")
            ));
            ctx.cfg.set("modules", list);
        }
    }
    f
}

/// Stage 0/1: the runtime profile is DERIVED here, from the game in Documents -- not supplied (docs/PROFILE-DERIVED.md). The config's `profile` path (`Documents/profile.tsv`) is overwritten
/// with what this process derives, so the boot reads the profile the app produced.
pub struct ProfileStage;
impl Stage for ProfileStage {
    fn id(&self) -> StageId {
        StageId::Profile
    }
    fn run(&self, ctx: &mut Ctx) -> Result<StageOutcome> {
        ctx.env.set("GAMEAPP_BUNDLE", &ctx.bundle.to_string_lossy());
        write_stage(
            &ctx.docs,
            1,
            5,
            "deriving the profile from the game in Documents",
            Some(&*ctx.log),
        );
        let t0 = Instant::now();
        let extract = ctx
            .cfg
            .get("extract_out")
            .map(PathBuf::from)
            .unwrap_or_else(|| ctx.docs.extract());
        crate::profilepack::forget(ctx, &extract);
        let p = ctx.adapters.profile.clone();
        let out = match p.derive(&ctx.view()) {
            Ok(out) => out,
            // a game this app cannot derive a table for may still have one in an installed pack
            Err(e) if ctx.cfg.contains("profile") && crate::profilepack::apply(ctx, &extract) => {
                ctx.log(&format!(
                    "stage 1/5 profile: could not be derived ({e}): the installed pack's is used"
                ));
                return Ok(StageOutcome::Done);
            }
            Err(e) => return Err(e),
        };
        ctx.log(&format!(
            "stage 1/5 profile: derived in {:.1}s -> {}",
            t0.elapsed().as_secs_f64(),
            out.display()
        ));
        ctx.cfg.set("profile", out.to_string_lossy().into_owned());
        let _ = crate::profilepack::apply(ctx, &extract); // a profile pack the player installed: its table in place of the app's
        Ok(StageOutcome::Done)
    }
}

pub struct RewriteStage;
impl Stage for RewriteStage {
    fn id(&self) -> StageId {
        StageId::Rewrite
    }
    fn run(&self, ctx: &mut Ctx) -> Result<StageOutcome> {
        let patched = do_rewrite(ctx)?;
        write_launcher_settings(ctx, &patched.join("main"));
        Ok(StageOutcome::Done)
    }
}

pub struct ShadersStage;
impl Stage for ShadersStage {
    fn id(&self) -> StageId {
        StageId::Shaders
    }
    fn run(&self, ctx: &mut Ctx) -> Result<StageOutcome> {
        let built = stage_shaders(ctx)?;
        // the settings sheet was written after stage 2, before this pack existed: its draw-wait default is made what the boot will choose with it (`commit_library` does it for a new
        // library that waits for stage 4)
        if built.is_some()
            && !ctx.staged_library
            && let Some(tid) = ctx.title_id()
        {
            crate::settings::sync_launcher_pso_nowait(ctx, &tid);
        }
        Ok(match built {
            Some(_) => StageOutcome::Done,
            // a stop that ended the stage early is not "no library": the run ends paused or cancelled
            None if ctx.cancelled() => return Err(PipelineError::Cancelled),
            // nothing to build (a failure to build is an `Err` of `stage_shaders`: `failed (no library: ...)`)
            None => StageOutcome::Status(
                "none (the game will draw nothing until it has a library)".into(),
            ),
        })
    }
}

/// `nup_extracted`: extract/ExeFS/main and extract/RomFS.img are there: an earlier run of this build already read the game's container (a `.nup`, a `.nsp` or a `.xci`).
pub fn nup_extracted(ctx: &Ctx) -> bool {
    let extract = ctx
        .cfg
        .get("extract_out")
        .map(PathBuf::from)
        .unwrap_or_else(|| ctx.docs.extract());
    is_file(&extract.join("ExeFS").join("main")) && is_file(&extract.join("RomFS.img"))
}

/// A game file that holds nothing: zero bytes (the app's placeholder for a file it removed after the extraction, patches 0068 / 0071 / 0073). A missing file is not one: it is
/// an error stage 1 reports (it read as a placeholder, and the build went on with whatever `extract/` held, another game's included).
pub fn nup_is_placeholder(path: &Path) -> bool {
    std::fs::metadata(path)
        .map(|m| m.is_file() && m.len() == 0)
        .unwrap_or(false)
}

/// The title id of the game `extract/` holds: nx_extract's `RomFS.img.id` (its `title`), else `ExeFS/main.npdm`'s program id -- what the profile stage identifies the game by
/// (`ibuilder_profile::derive::title_id`). `None` when neither says.
pub fn extract_title(extract: &Path) -> Option<u64> {
    let from_id = fs::read_to_string(extract.join("RomFS.img.id"))
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|v| v.get("title").and_then(|t| t.as_str()).map(str::to_string))
        .and_then(|t| {
            let t = t.trim();
            let t = t
                .strip_prefix("0x")
                .or_else(|| t.strip_prefix("0X"))
                .unwrap_or(t);
            u64::from_str_radix(&t.replace('_', ""), 16).ok()
        });
    from_id.or_else(|| {
        let d = fs::read(extract.join("ExeFS").join("main.npdm")).ok()?;
        let a = d.windows(4).position(|w| w == b"ACI0")?;
        Some(u64::from_le_bytes(
            d.get(a + 0x10..a + 0x18)?.try_into().ok()?,
        ))
    })
}

/// A Switch / Switch 2 title id in a file name (`Ocarina [0400486024DEC000][v131072].nup`): 16 hex digits starting `0100` or `0400`, not inside a longer word -- the
/// app's `GameTitleFormatter.titleId(in:)`.
fn title_in_name(name: &str) -> Option<u64> {
    let b = name.as_bytes();
    (0..b.len().saturating_sub(15)).find_map(|i| {
        let w = &b[i..i + 16];
        let bounded = (i == 0 || !b[i - 1].is_ascii_alphanumeric())
            && b.get(i + 16).is_none_or(|c| !c.is_ascii_alphanumeric());
        (bounded
            && (w.starts_with(b"0100") || w.starts_with(b"0400"))
            && w.iter().all(u8::is_ascii_hexdigit))
        .then(|| u64::from_str_radix(std::str::from_utf8(w).ok()?, 16).ok())
        .flatten()
    })
}

/// `extract/` holds the game of the placeholder `nup`, so a build may start from it: the title `extract/` holds is the one in the file's name (its update's counts: the low 12
/// bits are the content), or the one whose `games/<title>/source.txt` names this file (written by the build that read it). `Err` says why not: another game's extraction
/// (a build of B stopped before it dropped ExeFS) must not be built under A's file.
fn placeholder_extract_owner(
    ctx: &Ctx,
    extract: &Path,
    nup: &Path,
) -> std::result::Result<String, String> {
    let Some(tid) = extract_title(extract) else {
        return Err(
            "extract/ does not say which game it holds (no RomFS.img.id, no main.npdm)".into(),
        );
    };
    let tid_hex = format!("{tid:016X}");
    let base = nup
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    if title_in_name(&base).is_some_and(|t| t & !0xFFF == tid & !0xFFF) {
        return Ok(tid_hex);
    }
    let source =
        fs::read_to_string(ctx.docs.game_dir(&tid_hex).join("source.txt")).unwrap_or_default();
    if !base.is_empty() && source.trim() == base {
        return Ok(tid_hex);
    }
    Err(format!(
        "extract/ holds the game {tid_hex}, not the one of {base}"
    ))
}

/// Checks that `extract/` belongs to the game this continued run is building.
/// Refuses continuation when `extract/` identifies a different title id than `ctx` expects (e.g. another game B was
/// built while A's resume waited on the heat gate).
pub fn continue_matches_extract(ctx: &Ctx, extract: &Path) -> bool {
    let Some(ext_tid) = extract_title(extract) else {
        return true;
    };
    let expected_tid = ctx
        .cfg
        .get_nonempty("title_id")
        .and_then(|s| {
            u64::from_str_radix(
                s.trim().trim_start_matches("0x").trim_start_matches("0X"),
                16,
            )
            .ok()
        })
        .or_else(|| title_in_name(ctx.cfg.get_or("game", "")))
        .or_else(|| {
            ctx.cfg
                .get_nonempty("nsp")
                .or_else(|| ctx.cfg.get_nonempty("nup"))
                .and_then(|p| Path::new(p).file_name())
                .and_then(|n| title_in_name(&n.to_string_lossy()))
        });
    if let Some(exp) = expected_tid
        && (exp & !0xFFF) != (ext_tid & !0xFFF)
    {
        ctx.log(&format!(
            "stage 1: continuation ignored (extract/ holds {ext_tid:016X}, expected {exp:016X})"
        ));
        return false;
    }
    if expected_tid.is_none() {
        let game = ctx.cfg.get_or("game", "").trim();
        let tid_hex = format!("{ext_tid:016X}");
        let src =
            fs::read_to_string(ctx.docs.game_dir(&tid_hex).join("source.txt")).unwrap_or_default();
        if !game.is_empty() && !src.trim().is_empty() && !src.trim().eq_ignore_ascii_case(game) {
            ctx.log(&format!(
                "stage 1: continuation ignored (extract/ belongs to {}, not {game})",
                src.trim()
            ));
            return false;
        }
    }
    true
}

// ---- the driver ------------------------------------------------------------------------------------------------------------------------------------

fn timed_stage(ctx: &mut Ctx, stage: &dyn Stage) -> Result<StageOutcome> {
    let t = Instant::now();
    let key = stage.id().key();
    crate::diag::event(
        "stage_begin",
        serde_json::json!({"stage": key, "mem": crate::diag::mem_value(&ctx.mem.mem())}),
    );
    let mut r = stage.run(ctx);
    // A stage that ends in an error while a stop is asked for (the Switch 2 reader's "cancelled", a rewrite cut short) ends because of the stop: the run is paused or cancelled, not failed.
    if let Err(e) = &r
        && !matches!(e, PipelineError::Cancelled)
        && ctx.cancelled()
    {
        ctx.log(&format!("[stop] stage {key} ended with an error while {} was asked for ({e}): counted as the stop", stop::name(ctx.stop_kind())));
        r = Err(PipelineError::Cancelled);
    }
    let secs = t.elapsed().as_secs_f64();
    ctx.timing.add(key, secs);
    let outcome = match &r {
        Ok(StageOutcome::Done) => "done".to_string(),
        Ok(StageOutcome::Status(s)) => format!("status: {s}"),
        Ok(StageOutcome::Restart) => "restart".to_string(),
        Err(e) => format!("failed: {e}"),
    };
    crate::diag::event(
        if r.is_err() { "fail" } else { "stage_end" },
        serde_json::json!({"stage": key, "seconds": (secs * 1000.0).round() / 1000.0, "outcome": outcome, "mem": crate::diag::mem_value(&ctx.mem.mem())}),
    );
    r
}

/// Run the chain on `ctx.cfg` (read the config first: `Chain::load_config`). The Python `main()` + `_chain()`.
pub fn run_chain(ctx: &mut Ctx) -> ChainReport {
    // A pause or cancel is asked of the run that is going. One that came before this run started, or after the last one ended, is not for this one (and the app's own token,
    // `ctx.cancel`, is the caller's to set and clear).
    stop::clear();
    let report = chain_inner(ctx);
    if ctx.timing.cfg.is_some() && ctx.timing.record {
        let cfg = ctx.timing.cfg.clone().unwrap();
        let result = ctx.timing.result.clone();
        let stats = ctx.stats.clone();
        let mem = ctx.mem.clone();
        let log = ctx.log.clone();
        ctx.timing.finish(&cfg, &result, &stats, &*mem, &*log);
    }
    report
}

/// Read `gameapp.config` (or `path`) into the context; the chain log line the Python wrote.
pub fn load_config(ctx: &mut Ctx, path: Option<&Path>) {
    let p = path.map(PathBuf::from).unwrap_or_else(|| ctx.docs.config());
    ctx.cfg = Config::read(&p);
    // The app's containers change when it is reinstalled or updated and the config names the old ones: every path in the data container follows the current one, every path in the
    // bundle is the current bundle's (`rebase`). Done here, where every reader (the chain, a boot-only launch, a hot re-assembly) gets its config.
    let bundle = (ctx.bundle != ctx.docs.root()).then(|| ctx.bundle.clone());
    let moved = crate::rebase::rebase_config(&mut ctx.cfg, ctx.docs.root(), bundle.as_deref());
    if !moved.is_empty() {
        ctx.log(&moved.line());
    }
    ctx.log(&format!("config {}: {}", p.display(), ctx.cfg));
}

fn report(ctx: &Ctx, rc: i32) -> ChainReport {
    ChainReport {
        rc,
        status: ctx.status.clone(),
        result: ctx.timing.result.clone(),
        framework: None,
        flat: None,
    }
}

fn chain_inner(ctx: &mut Ctx) -> ChainReport {
    use_config_paths(ctx);
    crate::diag::start(ctx);
    if !ctx.cfg.contains("extract_out") {
        ctx.log("no extract_out in the config: nothing to do");
        return report(ctx, RC_NO_EXTRACT_OUT);
    }
    let extract_out = ctx.cfg.get_or("extract_out", "").to_string();
    ctx.cfg.set_default(
        "exe_dir",
        Path::new(&extract_out)
            .join("ExeFS")
            .to_string_lossy()
            .into_owned(),
    );
    ctx.log(&format!(
        "pid {}, platform {}-{}",
        std::process::id(),
        std::env::consts::OS,
        std::env::consts::ARCH
    ));
    ctx.log(&format!(
        "this app signs as its own identifier: {}",
        ctx.adapters.signer.identifier()
    ));
    mem_line("chain-start", &*ctx.log, &*ctx.mem);
    ctx.timing.cfg = Some(ctx.cfg.clone());
    ctx.timing.launch_available = ctx.mem.mem().available;
    note_killed_run(ctx);
    crate::shaders::recover_interrupted_installs(ctx); // a shader pack install a kill cut short (review r4 §4.1): before a boot reads a pack or stage 3 looks for one

    // A boot-only launch: an earlier launch built and signed the framework and left this request, so nothing here runs a stage -- this process exists to hand the guest a machine that has not
    // rewritten anything. The request is NOT removed here: boot_only() marks it attempted before the boot and consumes it once the boot has come back, so a boot that dies leaves it for the next
    // tap (docs/DECISIONS.md trap 28).
    if ctx.docs.boot_only().exists() {
        ctx.log("Documents/gameapp.boot-only found: stage 5 only, no stage of the chain is re-run");
        ctx.timing.record = false; // no stage of the chain ran: no row
        let rc = boot_only(ctx);
        return report(ctx, rc);
    }

    // taken (and so deleted) only by a launch that builds: a boot-only one, of another game, leaves a paused build the note it is continued with
    let continued = take_continue(ctx);
    crate::sys::boot::note_build_in_process();
    ctx.status.clear();
    let cont_stage: i64 = continued
        .get("stage")
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let cont_ok = !continued.is_empty()
        && cont_stage >= 2
        && nup_extracted(ctx)
        && continue_matches_extract(ctx, Path::new(&extract_out))
        && container_unchanged(ctx, Path::new(&extract_out));
    if cont_ok {
        invalidate_previous_build_keeping_stage1(ctx);
    } else {
        invalidate_previous_build(ctx);
        drop_container_stamp(Path::new(&extract_out));
    }
    ctx.timing.result = "failed".into();
    if ctx.cancelled() {
        return stopped(ctx, "the start");
    }
    let game = ctx.cfg.get_nonempty("game").unwrap_or("-").to_string();
    ctx.timing.dump = ctx.cfg.get_or("game", "").to_string();
    ctx.timing.merge_partial(&game, !continued.is_empty());
    if ctx.cfg.get_nonempty("dump").is_some() && cont_ok {
        ctx.log("stage 1 dump: the dump folder was packed by the build this one continues (extract/ExeFS and RomFS.img are there): not packed again");
        apply_extract_fields(ctx, Path::new(&extract_out));
    } else if ctx.cfg.get_nonempty("dump").is_some() {
        match timed_stage(ctx, &DumpStage) {
            Ok(_) => {
                note_container(ctx, Path::new(&extract_out));
                ctx.status.insert("nup".into(), "ok".into());
            }
            Err(PipelineError::Cancelled) => {
                return stopped(ctx, "stage 1 (the unpacked dump folder)");
            }
            Err(e) => {
                ctx.log(&format!("stage 1 dump FAILED: {e}"));
                ctx.log("the chain stops: the unpacked dump folder could not be read");
                return report(ctx, RC_FAILED);
            }
        }
    } else if ctx.cfg.get_nonempty("nsp").is_some() && cont_ok {
        // a continued build: the previous run read the container into extract/, nothing to read again
        ctx.log("stage 1 nsp: the container was read by the build this one continues (extract/ExeFS and RomFS.img are there): not read again");
        apply_extract_fields(ctx, Path::new(&extract_out));
    } else if ctx.cfg.get_nonempty("nsp").is_some() {
        match timed_stage(ctx, &NspStage) {
            Ok(_) => {
                note_container(ctx, Path::new(&extract_out));
                ctx.status.insert("nup".into(), "ok".into());
            }
            Err(PipelineError::Cancelled) => {
                return stopped(ctx, "stage 1 (the .nsp/.xci package)");
            }
            Err(e) => {
                ctx.log(&format!("stage 1 nsp FAILED: {e}"));
                ctx.log("the chain stops: the .nsp/.xci package could not be read");
                return report(ctx, RC_FAILED);
            }
        }
    } else if ctx.cfg.get_nonempty("nup").is_some() && cont_ok {
        ctx.log("stage 1 nup: the package was read by the build this one continues (extract/ExeFS and RomFS.img are there): not read again");
    } else if let Some(nup) = ctx.cfg.get_nonempty("nup").map(String::from)
        && nup_is_placeholder(Path::new(&nup))
        && nup_extracted(ctx)
    {
        // "Optimize storage" (app patch 0073) replaces a game's file by an empty one once it is extracted: a rebuild (after an app update) works from the extraction kept on disk,
        // when that extraction is this game's
        match placeholder_extract_owner(ctx, Path::new(&extract_out), Path::new(&nup)) {
            Ok(tid) => ctx.log(&format!("stage 1 nup: {nup} is an empty placeholder (the game's file was removed after its extraction) and extract/ExeFS and RomFS.img of {tid} are there: built from them, not read")),
            Err(why) => {
                ctx.log(&format!("stage 1 nup FAILED: {nup} is an empty placeholder and {why}"));
                ctx.log("the chain stops: the game's file was emptied and the extraction on disk is not this game's -- import the game's file again");
                return report(ctx, RC_FAILED);
            }
        }
    } else if let Some(nup) = ctx.cfg.get_nonempty("nup").map(String::from)
        && !Path::new(&nup).exists()
    {
        ctx.log(&format!("stage 1 nup FAILED: {nup} is not there"));
        ctx.log("the chain stops: the Switch 2 package is missing (a missing file is not an emptied one: nothing on disk says which game it was) -- import it again");
        return report(ctx, RC_FAILED);
    } else if ctx.cfg.get_nonempty("nup").is_some() {
        match timed_stage(ctx, &NupStage) {
            Ok(_) => {
                note_container(ctx, Path::new(&extract_out));
                ctx.status.insert("nup".into(), "ok".into());
            }
            Err(PipelineError::Cancelled) => return stopped(ctx, "stage 1 (the Switch 2 package)"),
            Err(e) => {
                ctx.log(&format!("stage 1 nup FAILED: {e}"));
                ctx.log("the chain stops: the Switch 2 package could not be read");
                return report(ctx, RC_FAILED);
            }
        }
    }
    if ctx.cancelled() {
        return stopped(ctx, "the end of stage 1");
    }
    // Stage 0: the runtime profile is DERIVED here
    match timed_stage(ctx, &ProfileStage) {
        Ok(_) => {
            ctx.status.insert("profile".into(), "ok".into());
            if let Some(tid) = ctx.title_id() {
                ctx.timing.game = tid;
            }
            save_game_icon(ctx);
        }
        Err(PipelineError::Cancelled) => return stopped(ctx, "stage 0 (the profile)"),
        Err(e) => {
            ctx.log(&format!("stage 0 profile FAILED: {e}"));
            ctx.log("the chain stops: without this game's profile every later stage would work on the previous game's");
            return report(ctx, RC_FAILED);
        }
    }
    if ctx.cancelled() {
        return stopped(ctx, "the end of stage 0 (the profile)");
    }
    let exe_dir = PathBuf::from(ctx.cfg.get_or("exe_dir", ""));
    if let Some(mods) = profile_modules_in(ctx, &exe_dir)
        && Some(mods.as_str()) != ctx.cfg.get("modules")
    {
        ctx.log(&format!(
            "modules: {mods} (the profile's; the config said '{}')",
            ctx.cfg.get_or("modules", "")
        ));
        ctx.cfg.set("modules", mods);
    }
    match timed_stage(ctx, &RewriteStage) {
        Ok(_) => {
            ctx.status.insert("rewrite".into(), "ok".into());
        }
        Err(PipelineError::Cancelled) => return stopped(ctx, "stage 2 (the rewrite)"),
        Err(e) => {
            ctx.log(&format!("stage 2 FAILED: {e}"));
            ctx.log("the chain stops: a framework assembled from a failed rewrite would not run");
            return report(ctx, RC_FAILED);
        }
    }
    if ctx.cancelled() {
        return stopped(ctx, "the end of stage 2 (the rewrite)"); // before the restart decision: a stop is not a reason to write gameapp.continue
    }
    // one restart for the memory, never two in a row: a run that continues such a stop goes on, whatever it had to rewrite again
    let restarted = continued.get("why").is_some_and(|w| w == RESTART_WHY);
    let rewrote_here = !ctx.rewrite_ran.is_empty() && !restarted;
    let launch_available = ctx.timing.launch_available;
    if restart_for_shaders(ctx, rewrote_here, launch_available) {
        ctx.timing.result =
            "paused: the app restarts to give the rewrite's memory back, stage 3 continues".into();
        return report(ctx, RC_RESTART);
    }
    match timed_stage(ctx, &ShadersStage) {
        Ok(StageOutcome::Status(s)) => {
            ctx.status.insert("shaders".into(), s);
        }
        Ok(_) => {
            ctx.status.insert("shaders".into(), "ok".into());
        }
        Err(PipelineError::Cancelled) => return stopped(ctx, "stage 3 (the shaders)"),
        Err(e) => {
            // the chain goes on (the contract above), but a game that was to get a library and has none is a failed run, not "none" (review r3 §3.1)
            ctx.log(&format!("stage 3 FAILED: {e}"));
            ctx.status
                .insert("shaders".into(), format!("failed (no library: {e})"));
        }
    }
    if ctx.cancelled() {
        return stopped(ctx, "the end of stage 3 (the shaders)");
    }
    let (mut framework, mut flat): (Option<PathBuf>, Option<PathBuf>) = (None, None);
    let mut assemble_error: Option<String> = None;
    let skip_assemble = ctx.preassembled.is_none() && shader_library_failure(&ctx.status).is_some();
    if skip_assemble {
        ctx.log("stage 4 skipped: stage 3 did not produce a shader library");
        ctx.status
            .insert("assemble".into(), "none (no shader library)".into());
    } else {
        let t = Instant::now();
        let r = if let Some((fw, fl)) = ctx.preassembled.take() {
            ctx.log(
                "stage 4: framework already assembled and signed for Oodle shader extraction — reusing",
            );
            Ok((fw, fl))
        } else {
            crate::assemble::do_assemble_unstamped(ctx)
        };
        ctx.timing.add("assemble", t.elapsed().as_secs_f64());
        match r {
            Ok((f, fl)) => {
                framework = Some(f);
                flat = Some(fl);
                ctx.status.insert("assemble".into(), "ok".into());
            }
            Err(PipelineError::Cancelled) => return stopped(ctx, "stage 4 (assembly)"),
            Err(e) => {
                ctx.log(&format!("stage 4 FAILED: {e}"));
                ctx.status.insert("assemble".into(), "failed".into());
                assemble_error = Some(e.to_string());
            }
        }
    }
    // A stop asked for during the build is not followed by the boot. A pause that came while a build that worked was being signed finds nothing left to stop:
    // the run ends as the finished build it is. A cancel is still one and leaves no stamp, or the app would keep the cancelled build as a game to play.
    let stop_asked = ctx.stop_kind(); // read once: a stop that comes after the stamp finds a finished build
    let paused_when_done = stop_asked == stop::PAUSE
        && assemble_error.is_none()
        && shader_library_failure(&ctx.status).is_none();
    if stop_asked != stop::NONE && !paused_when_done {
        return stopped(ctx, "the end of stage 4 (assembly)");
    }
    if !skip_assemble && assemble_error.is_none() {
        // the framework is there: the library made for it takes the old one's place now, not before (a build that ends above leaves the kept game what it is played with)
        if let Err(e) = crate::shaders::commit_library(ctx) {
            ctx.log(&format!("stage 3 shaders: [RED] {e}"));
            ctx.status
                .insert("shaders".into(), format!("failed (no library: {e})"));
        }
        crate::assemble::stamp_framework(ctx);
    }
    ctx.log(&format!("stage status: {:?}", ctx.status));
    let all_ok = ctx
        .status
        .values()
        .all(|v| v == "ok" || v.starts_with("none"));
    ctx.timing.result = if all_ok {
        "ok".into()
    } else {
        format!(
            "failed ({})",
            ctx.status
                .iter()
                .filter(|(_, v)| *v != "ok" && !v.starts_with("none"))
                .map(|(k, _)| k.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    if ctx.status.get("assemble").map(String::as_str) == Some("ok")
        && ctx.status.get("shaders").map(String::as_str) == Some("ok")
    {
        drop_exefs(ctx);
    }
    if assemble_error.is_none() && shader_library_failure(&ctx.status).is_none() {
        // a successful build (the boot below may never return: the guest runs inside this process): the library shows the game by its name and finds its container
        save_game_identity(ctx);
    }
    ctx.log("process spawns: none (ibuilder-pipeline has no process API: no fork, exec, posix_spawn or system anywhere in the chain)");
    let no_library = shader_library_failure(&ctx.status).map(String::from);

    if let Some(fw) = framework.clone().filter(|f| is_file(f)) {
        let flat_p = flat.clone().unwrap_or_else(|| patched_dir(ctx));
        write_pipeline_boot(
            ctx,
            &fw.to_string_lossy(),
            &flat_p.to_string_lossy(),
            ctx.cfg.get_or("modules", "main subsdk0 sdk"),
            ctx.cfg.get_or("profile", ""),
            ctx.cfg.get_or("romfs", ""),
        );
        ctx.log("wrote Documents/pipeline.boot for stage 5");
        if let Some(why) = &no_library {
            // review r4 §4.1: the guest would start with no shader library and draw nothing while the app read "Ready": it is not booted, here or by a later launch (no gameapp.boot-only)
            ctx.log(&format!("stage 5 NOT STARTED: [RED] the game has no shader library (stage 3: {why}): it would draw nothing, so it is not booted -- rebuild it, or send the log"));
            if ctx.boot_enabled && fs::remove_file(ctx.docs.running()).is_ok() {
                ctx.log("the chain finished (marker cleared): the run ends here, with no boot");
            }
        } else if ctx.export_only {
            // signed ad hoc (no identity on this install): iOS would refuse the dlopen from Documents; the build is for Export as its own app (the installer re-signs it)
            ctx.log("stage 5 NOT STARTED: the framework is signed ad hoc for export only (no .p12 here): Export it as its own app, or import your .p12 and sign it again to play inside iBuilder");
            if ctx.boot_enabled && fs::remove_file(ctx.docs.running()).is_ok() {
                ctx.log("the chain finished (marker cleared): the run ends here, with no boot");
            }
        } else if paused_when_done {
            ctx.log("[stop] a pause was asked for while the framework was being signed: the build is finished, there is nothing to continue; stage 5 is not started");
            if ctx.boot_enabled && fs::remove_file(ctx.docs.running()).is_ok() {
                ctx.log("the chain finished (marker cleared): the run ends here, with no boot");
            }
        } else if ctx.boot_enabled {
            boot_after_build(ctx);
        }
    }
    if let Some(e) = &assemble_error {
        // review r4 follow-up: nothing to boot or to stamp; it returned 0 and the app said "Built: ready to play."
        ctx.log(&format!("stage 5 NOT STARTED: [RED] the game could not be assembled or signed (stage 4: {e}): there is no framework to play -- see the lines above, rebuild it, or send the log"));
        if ctx.boot_enabled && fs::remove_file(ctx.docs.running()).is_ok() {
            ctx.log("the chain finished (marker cleared): the run ends here, with no boot");
        }
    } else if skip_assemble && let Some(why) = &no_library {
        ctx.log(&format!("stage 5 NOT STARTED: [RED] the game has no shader library (stage 3: {why}): stage 4 was skipped and it is not booted -- rebuild it, or send the log"));
        if ctx.boot_enabled && fs::remove_file(ctx.docs.running()).is_ok() {
            ctx.log("the chain finished (marker cleared): the run ends here, with no boot");
        }
    }
    mem_line("chain-end", &*ctx.log, &*ctx.mem);
    let rc = if assemble_error.is_some() {
        RC_NO_FRAMEWORK
    } else if no_library.is_some() {
        RC_NO_SHADER_LIBRARY
    } else {
        RC_OK
    };
    let mut rep = report(ctx, rc);
    rep.framework = framework;
    rep.flat = flat;
    rep
}

/// The run ends because a stop was asked of it, at `at`: a cancel (`RC_CANCELLED`), or a pause (`RC_PAUSED`, including when a pause request was withdrawn while workers were already stopping so partial work is never discarded).
fn stopped(ctx: &mut Ctx, at: &str) -> ChainReport {
    if ctx.stop_kind() == stop::CANCEL {
        cancelled(ctx, at)
    } else {
        paused(ctx, at)
    }
}

fn cancelled(ctx: &mut Ctx, at: &str) -> ChainReport {
    ctx.log("the chain was cancelled by the caller");
    ctx.log(&format!("[stop] the chain was cancelled at {at}: what the stages finished is kept in their caches (the shader cache, the rewrite cache); the caller removes the partial build"));
    ctx.timing.result = "cancelled".into();
    report(ctx, RC_CANCELLED)
}

/// Paused: everything stays where it is (the work folder of stage 3, the caches); `paused:` is how the timings code tells a build that goes on from a finished one (no row, the partial is kept).
fn paused(ctx: &mut Ctx, at: &str) -> ChainReport {
    ctx.log(&format!("[stop] the chain was paused by the user at {at}: nothing is thrown away (the extraction, the rewrite cache, the shaders translated so far); a later run continues from it"));
    ctx.timing.result = format!("paused: by the user at {at}");
    report(ctx, RC_PAUSED)
}

/// Hot-reassembles `DmGameProbe.framework` from the active game's `extract/flat/` (e.g. after switching OTA engine host), without re-extracting, re-profiling,
/// rewriting or translating (`assemble::reassemble_from_flat`). The modules are the profile's, as `boot_only` reads them, else those `flat/` holds.
pub fn reassemble_only(ctx: &mut Ctx) -> Result<ChainReport> {
    use_config_paths(ctx);
    let flat = ctx
        .cfg
        .get_nonempty("extract_out")
        .map(PathBuf::from)
        .unwrap_or_else(|| ctx.docs.extract())
        .join("flat");
    if !flat.is_dir() {
        return Err(PipelineError::failed(
            "ré-assemblage rapide impossible : extract/flat est absent (construis le jeu d'abord)",
        ));
    }
    if let Some(other) = ctx
        .title_id()
        .and_then(|tid| crate::shaderpack::library_of_another_chain(ctx, &tid))
    {
        return Err(PipelineError::failed(format!(
            "réassemblage impossible : les shaders de ce jeu viennent d'une autre version de l'app ({other}), que ce moteur refuse -- reconstruis le jeu"
        )));
    }
    let _ = crate::settings::apply_game_settings(ctx);
    let _ = crate::settings::apply_env_files(ctx);
    // the other direction of a changed engine: one from before the compressed libraries reads nothing of one. Re-assembled, the game would be stamped up to date and refused at
    // its next launch; a build writes the library plain again.
    if crate::shaderpack::lib_pack_asked(ctx) == Some(false)
        && ctx.title_id().is_some_and(|tid| {
            crate::shaderpack::library_is_packed(&ctx.shader_packs.join(tid.to_uppercase()))
        })
    {
        return Err(PipelineError::failed(
            "réassemblage impossible : les shaders de ce jeu sont compressés et le moteur choisi, plus ancien, ne sait pas les lire : reconstruis le jeu (rien n'est retraduit), ou reviens au moteur intégré (Réglages)",
        ));
    }
    let modules: Vec<String> = match profile_modules_in(ctx, &flat) {
        Some(m) => m.split_whitespace().map(String::from).collect(),
        None => crate::assemble::flat_modules(&flat, &ctx.cfg.modules()),
    };
    let list = modules.join(" ");
    if ctx.cfg.get("modules") != Some(list.as_str()) {
        ctx.log(&format!(
            "modules: {list} (the game's, for the re-assembly; the config said '{}')",
            ctx.cfg.get_or("modules", "")
        ));
        ctx.cfg.set("modules", list);
    }
    let (framework, flat_out) = crate::assemble::reassemble_from_flat(ctx, &flat, &modules)?;
    let mut rep = report(ctx, RC_OK);
    rep.framework = Some(framework);
    rep.flat = Some(flat_out);
    Ok(rep)
}

/// A one-line description of the run for logs.
pub fn banner() -> String {
    format!(
        "chain run, pid {}, ibuilder-pipeline {}, platform {}-{} ({})",
        std::process::id(),
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        utc_now_iso()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A temp dir under the system's temp folder, removed with the test process (a few bytes: no fixture).
    struct T(PathBuf);
    impl T {
        fn new(tag: &str) -> T {
            static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let p = ibuilder_testkit::temp_dir().join(format!(
                "ibuilder-chain-{tag}-{}-{}",
                std::process::id(),
                N.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            ));
            let _ = fs::remove_dir_all(&p);
            fs::create_dir_all(&p).unwrap();
            T(p)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }

    fn exefs(dir: &Path, files: &[(&str, &[u8])]) {
        let d = dir.join("ExeFS");
        fs::create_dir_all(&d).unwrap();
        for (n, b) in files {
            fs::write(d.join(n), b).unwrap();
        }
    }

    /// `modules_of`: the NSOs only, `main` first, `rtld`, `main.npdm` and dot files left out.
    #[test]
    fn the_modules_of_an_exefs_are_its_nsos_main_first() {
        let t = T::new("modules");
        exefs(
            t.path(),
            &[
                ("main", b"NSO0...."),
                ("main.npdm", b"META...."),
                ("rtld", b"NSO0...."),
                ("sdk", b"NSO0...."),
                ("subsdk0", b"NSO0...."),
                (".pack", b"NSO0...."),
            ],
        );
        assert_eq!(
            modules_of(&t.path().join("ExeFS")),
            ["main", "sdk", "subsdk0"]
        );
        // no ExeFS at all: no modules, no panic
        assert!(modules_of(&t.path().join("nothing")).is_empty());
    }

    /// `apply_extract_fields`: the four rows a `.nsp`/`.xci` read fills, with the module list replacing a config's own and the change logged.
    #[test]
    fn an_extraction_fills_the_rows_the_rest_of_the_chain_reads() {
        let t = T::new("fields");
        exefs(t.path(), &[("main", b"NSO0...."), ("sdk", b"NSO0....")]);
        fs::write(t.path().join("RomFS.img"), vec![0u8; 32]).unwrap();
        fs::write(t.path().join("icon.jpg"), vec![0u8; 8]).unwrap();

        let log = crate::log::MemLog::new();
        let mut ctx = Ctx::builder(t.path()).log(log.clone()).build();
        ctx.cfg.set("modules", "main subsdk0 sdk");
        let f = apply_extract_fields(&mut ctx, t.path());
        assert_eq!(f.modules, ["main", "sdk"]);
        assert_eq!(
            ctx.cfg.get("exe_dir"),
            Some(t.path().join("ExeFS").to_string_lossy().as_ref())
        );
        assert_eq!(
            ctx.cfg.get("romfs"),
            Some(t.path().join("RomFS.img").to_string_lossy().as_ref())
        );
        assert_eq!(
            ctx.cfg.get("icon"),
            Some(t.path().join("icon.jpg").to_string_lossy().as_ref())
        );
        assert_eq!(ctx.cfg.get("modules"), Some("main sdk"));
        assert!(
            log.contains(
                "modules: main sdk (listed in the extraction; the config said 'main subsdk0 sdk')"
            ),
            "{}",
            log.text()
        );

        // an extraction with no RomFS.img / icon.jpg sets neither (the rows keep what they had)
        let bare = T::new("bare");
        exefs(bare.path(), &[("main", b"NSO0....")]);
        apply_extract_fields(&mut ctx, bare.path());
        assert_eq!(
            ctx.cfg.get("romfs"),
            Some(t.path().join("RomFS.img").to_string_lossy().as_ref())
        );
        assert!(bare.path().join("ExeFS").is_dir());
    }

    /// C-1.4: the title an extraction holds (RomFS.img.id first, then main.npdm's ACI0 program id) and the one a file name carries.
    #[test]
    fn the_title_of_an_extraction_and_of_a_file_name() {
        let t = T::new("extract-title");
        assert_eq!(extract_title(t.path()), None);
        let mut npdm = b"META".to_vec();
        npdm.resize(0x40, 0);
        npdm.extend_from_slice(b"ACI0");
        npdm.resize(0x40 + 0x10, 0);
        npdm.extend_from_slice(&0x0100_DFA0_2750_4000u64.to_le_bytes());
        exefs(t.path(), &[("main.npdm", &npdm)]);
        assert_eq!(extract_title(t.path()), Some(0x0100_DFA0_2750_4000));
        fs::write(
            t.path().join("RomFS.img.id"),
            r#"{"title": "0400486024dec000", "version": 0}"#,
        )
        .unwrap();
        assert_eq!(extract_title(t.path()), Some(0x0400_4860_24DE_C000));
        assert_eq!(
            title_in_name("Ocarina [0400486024DEC000][v131072].nup"),
            Some(0x0400_4860_24DE_C000)
        );
        assert_eq!(
            title_in_name("game_0100DFA027504800.nup"),
            Some(0x0100_DFA0_2750_4800)
        );
        assert_eq!(title_in_name("x0100DFA027504000.nup"), None);
        assert_eq!(title_in_name("My Game.nup"), None);
    }

    /// G-1.10: the active game A's `flat/` (restored by its build slot) is re-assembled as it is, with A's profile modules; `extract/rewrite/` holds the last game BUILT (B, with
    /// a module A lacks) and is never used. A re-assembly that fails leaves A's framework and `flat/` as they were.
    #[test]
    fn a_reassembly_uses_the_active_games_flat_never_the_last_builds_rewrite() {
        use crate::mock::{MockAssembler, MockSigner};
        use sha2::{Digest, Sha256};
        use std::sync::Arc;
        let t = T::new("reassemble-flat");
        let d = t.path();
        let a = "0100AAAA00000000";
        let mut ctx = Ctx::builder(d).build();
        ctx.cfg = Config::parse(&format!(
            "extract_out={0}/extract\nframework_out={0}/DmGameProbe.framework/DmGameProbe\nhost_dylib={0}/host.dylib\nmodules=main subsdk0 sdk\nprofile={0}/profile.tsv\napp_build=B1\n",
            d.display()
        ));
        ctx.adapters.assembler = Arc::new(MockAssembler);
        ctx.adapters.signer = Arc::new(MockSigner { rc: 0 });
        fs::write(d.join("host.dylib"), "HOST").unwrap();
        fs::write(d.join("profile.tsv"), format!("title_id\t{a}\n")).unwrap();
        let table = ctx.docs.derived_dir(a);
        fs::create_dir_all(&table).unwrap();
        fs::write(
            table.join("game.tsv"),
            format!("title_id\t{a}\nmodules\tmain sdk\n"),
        )
        .unwrap();
        let flat = d.join("extract/flat");
        fs::create_dir_all(&flat).unwrap();
        for m in ["main", "sdk"] {
            fs::write(flat.join(format!("{m}.patched.bin")), format!("A-{m}")).unwrap();
            fs::write(flat.join(format!("{m}.fixups.tsv")), "").unwrap();
            fs::write(flat.join(format!("{m}.gates.tsv")), "").unwrap();
        }
        for m in ["main", "subsdk0", "sdk"] {
            let r = d.join("extract/rewrite").join(m);
            fs::create_dir_all(&r).unwrap();
            fs::write(r.join(format!("{m}.patched.bin")), format!("B-{m}")).unwrap();
            fs::write(r.join(format!("{m}.fixups.tsv")), "").unwrap();
            fs::write(r.join(format!("{m}.gates.tsv")), "").unwrap();
        }
        let fw = d.join("DmGameProbe.framework/DmGameProbe");
        fs::create_dir_all(fw.parent().unwrap()).unwrap();
        fs::write(&fw, "A's framework, old host").unwrap();

        // a signature that fails: nothing in place changes
        ctx.adapters.signer = Arc::new(MockSigner { rc: 20 });
        assert!(reassemble_only(&mut ctx).is_err());
        assert_eq!(fs::read_to_string(&fw).unwrap(), "A's framework, old host");
        assert!(!d.join(".reassembly").exists());

        ctx.adapters.signer = Arc::new(MockSigner { rc: 0 });
        let rep = reassemble_only(&mut ctx).unwrap();
        assert_eq!(rep.framework.as_deref(), Some(fw.as_path()));
        assert_eq!(ctx.cfg.get("modules"), Some("main sdk"));
        // flat/ is A's, untouched
        assert_eq!(
            fs::read_to_string(flat.join("main.patched.bin")).unwrap(),
            "A-main"
        );
        assert!(!flat.join("subsdk0.patched.bin").exists());
        // the framework was assembled from A's modules
        let mut h = Sha256::new();
        h.update(b"A-main");
        h.update(b"A-sdk");
        let want: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
        let got = fs::read_to_string(&fw).unwrap();
        assert!(
            got.contains(&format!("modules-sha256 {want}")) && got.ends_with("MOCK-SIGNATURE\n"),
            "{got}"
        );
        assert!(d.join("DmGameProbe.framework/Info.plist").is_file());
        assert!(!d.join(".reassembly").exists());
        // no profile row: the modules flat/ holds
        fs::write(table.join("game.tsv"), format!("title_id\t{a}\n")).unwrap();
        reassemble_only(&mut ctx).unwrap();
        assert_eq!(ctx.cfg.get("modules"), Some("main sdk"));

        // a library of another chain only (a game of an older app): with this engine the game would have no shaders and could not make them, so it stays as it is, playable with its own
        ctx.cfg.set("shader_chain", "e2490ba328fe");
        let pack = ctx.shader_packs.join(a);
        fs::create_dir_all(&pack).unwrap();
        fs::write(pack.join("b-bfe61e92d46e.img"), "OLD").unwrap();
        fs::write(&fw, "A's framework, old host").unwrap();
        let e = reassemble_only(&mut ctx).unwrap_err().to_string();
        assert!(e.contains("b-bfe61e92d46e.img"), "{e}");
        assert_eq!(fs::read_to_string(&fw).unwrap(), "A's framework, old host");
        // this app's is there too, or the game has none at all: as before
        fs::write(pack.join("b-e2490ba328fe.img"), "NEW").unwrap();
        reassemble_only(&mut ctx).unwrap();
        fs::remove_dir_all(&pack).unwrap();
        reassemble_only(&mut ctx).unwrap();

        // a library whose text is compressed, and an engine that does not read it (`shader_lib_pack=0`): re-assembled, the game would be stamped up to date and refused at its
        // next launch, so it stays as it is, playable with its own
        fs::create_dir_all(&pack).unwrap();
        // the image's header and its index of one entry, stored compressed (its flag)
        let mut library = b"DMROMFS1".to_vec();
        for v in [32u64, 24, 1] {
            library.extend_from_slice(&v.to_le_bytes());
        }
        library.extend_from_slice(&[0; 23]);
        library.push(ibuilder_libpack::ENTRY_FLAG);
        fs::write(pack.join("b-e2490ba328fe.img"), &library).unwrap();
        ctx.cfg.set("shader_lib_pack", "0");
        fs::write(&fw, "A's framework, its engine").unwrap();
        let e = reassemble_only(&mut ctx).unwrap_err().to_string();
        assert!(e.contains("compressés"), "{e}");
        assert_eq!(
            fs::read_to_string(&fw).unwrap(),
            "A's framework, its engine"
        );
        assert!(!d.join(".reassembly").exists());
        // an engine that reads it, or a library stored plain: as before
        ctx.cfg.set("shader_lib_pack", "1");
        reassemble_only(&mut ctx).unwrap();
        ctx.cfg.set("shader_lib_pack", "0");
        fs::write(pack.join("b-e2490ba328fe.img"), "PLAIN").unwrap();
        reassemble_only(&mut ctx).unwrap();
    }

    #[test]
    fn the_modules_a_flat_holds_follow_the_listed_order_then_main_and_names() {
        let t = T::new("flat-modules");
        for m in ["sdk", "subsdk1", "main", "subsdk0"] {
            fs::write(t.path().join(format!("{m}.patched.bin")), "").unwrap();
        }
        fs::write(t.path().join("main.gates.tsv"), "").unwrap();
        let listed: Vec<String> = ["main", "subsdk0", "sdk", "subsdk9"]
            .map(String::from)
            .to_vec();
        assert_eq!(
            crate::assemble::flat_modules(t.path(), &listed),
            ["main", "subsdk0", "sdk", "subsdk1"]
        );
        assert_eq!(
            crate::assemble::flat_modules(t.path(), &[]),
            ["main", "sdk", "subsdk0", "subsdk1"]
        );
    }

    #[test]
    fn reassemble_only_refuses_missing_flat_dir() {
        let t = T::new("reassemble-missing");
        let mut ctx = Ctx::builder(t.path()).build();
        assert!(reassemble_only(&mut ctx).is_err());
    }

    #[test]
    fn oodle_preassembly_stamps_framework_only_after_stage_3_succeeds() {
        // G-5.1: when stage 3 pre-assembles the framework for an Oodle decoder (needs_framework() == true),
        // gameapp.framework must NOT be written until stage 3 finishes without failure.
        use crate::adapters::{
            BuildRequest, LiveRequest, LiveResult, OodleDecodeFn, OodleProvider, OodleSession,
            ShaderBackend, ShaderTools, SplitRequest, SplitResult, ToolOutput,
        };
        use crate::mock::{MockAssembler, MockProfile, MockRewriter, MockSigner};
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::{Arc, Mutex};

        struct StubOodle {
            fail_open: bool,
            opens: Arc<AtomicUsize>,
            stage_at_open: Arc<Mutex<String>>,
        }
        struct StubSession;
        impl OodleSession for StubSession {
            fn decode_fn(&self) -> OodleDecodeFn {
                Arc::new(|b, _, _| Ok(b.to_vec()))
            }
        }
        impl OodleProvider for StubOodle {
            fn needs_framework(&self) -> bool {
                true
            }
            fn open(
                &self,
                framework: &Path,
                _flat: &Path,
                _modules_csv: &str,
                _log: &dyn crate::log::Log,
            ) -> Result<Box<dyn OodleSession>> {
                self.opens.fetch_add(1, Ordering::SeqCst);
                assert!(
                    framework.is_file(),
                    "pre-assembly must write framework before Oodle open"
                );
                // the screen's line while the game's decoder reads the shaders: stage 3, not the pre-assembly's stage 4
                let docs = framework.parent().and_then(Path::parent).unwrap();
                *self.stage_at_open.lock().unwrap() =
                    fs::read_to_string(docs.join(crate::layout::STAGE_FILE)).unwrap_or_default();
                if self.fail_open {
                    Err(PipelineError::failed("mock oodle open failure"))
                } else {
                    Ok(Box::new(StubSession))
                }
            }
        }
        struct OodleBackend;
        impl ShaderBackend for OodleBackend {
            fn split_version(&self) -> String {
                "1".into()
            }
            fn split(
                &self,
                req: &SplitRequest<'_>,
                _log: &dyn crate::log::Log,
            ) -> Result<SplitResult> {
                if req.oodle.is_none() {
                    return Err(PipelineError::failed("Oodle-compressed shader payload"));
                }
                fs::create_dir_all(req.pkg_dir).unwrap();
                fs::write(req.pkg_dir.join("0000000000000001.bin"), b"SHAD").unwrap();
                Ok(SplitResult {
                    shaders: 1,
                    jobs_reused: 0,
                    jobs_ran: 1,
                })
            }
            fn build(
                &self,
                req: &BuildRequest<'_>,
                _progress: &mut dyn FnMut(&str),
            ) -> Result<PathBuf> {
                fs::create_dir_all(req.out_dir).unwrap();
                let lib = req.out_dir.join(format!("b-{}.img", req.chain));
                fs::write(&lib, b"DMROMFS1").unwrap();
                Ok(lib)
            }
            fn live_translate(
                &self,
                _req: &LiveRequest<'_>,
                _log: &dyn crate::log::Log,
            ) -> Result<LiveResult> {
                Ok(LiveResult::default())
            }
        }

        let run_case = |tag: &str, fail_open: bool| -> (ChainReport, bool, usize) {
            let t = T::new(tag);
            let d = t.path();
            let exefs = d.join("extract/ExeFS");
            fs::create_dir_all(&exefs).unwrap();
            fs::write(exefs.join("main"), b"NSO0").unwrap();
            fs::write(d.join("extract/RomFS.img"), b"DMROMFS1").unwrap();
            let host = d.join("host-prebuilt.dylib");
            fs::write(&host, b"HOST").unwrap();
            let bundle = d.join("bundle");
            let gtab = bundle.join("dm/games/0100ABCD12340000");
            fs::create_dir_all(&gtab).unwrap();
            fs::write(
                gtab.join("game.tsv"),
                "title_id\t0100ABCD12340000\nname\tOodleGame\nmodules\tmain\n",
            )
            .unwrap();
            let opens = Arc::new(AtomicUsize::new(0));
            let stage_at_open = Arc::new(Mutex::new(String::new()));
            let mut adapters = crate::adapters::Adapters::unwired();
            adapters.profile = Arc::new(MockProfile::new("0100ABCD12340000", "main"));
            adapters.rewriter = Arc::new(MockRewriter {
                calls: Mutex::new(Vec::new()),
            });
            adapters.assembler = Arc::new(MockAssembler);
            adapters.signer = Arc::new(MockSigner { rc: 0 });
            adapters.shaders = Some(Arc::new(OodleBackend));
            adapters.tools = Some(ShaderTools {
                xlate: Arc::new(|_| ToolOutput {
                    rc: 0,
                    stdout: String::new(),
                    stderr: String::new(),
                }),
                spirv_cross: Arc::new(|_| ToolOutput {
                    rc: 0,
                    stdout: String::new(),
                    stderr: String::new(),
                }),
                glslang: None,
                xlate_mem: None,
                spirv_cross_mem: None,
            });
            adapters.oodle = Some(Arc::new(StubOodle {
                fail_open,
                opens: opens.clone(),
                stage_at_open: stage_at_open.clone(),
            }));
            let mut ctx = Ctx::builder(d).bundle(&bundle).adapters(adapters).build();
            ctx.cfg.set("exe_dir", exefs.to_string_lossy());
            ctx.cfg
                .set("extract_out", d.join("extract").to_string_lossy());
            ctx.cfg
                .set("patched_dir", d.join("extract/rewrite").to_string_lossy());
            ctx.cfg
                .set("romfs", d.join("extract/RomFS.img").to_string_lossy());
            ctx.cfg
                .set("profile", d.join("profile.tsv").to_string_lossy());
            ctx.cfg.set("host_dylib", host.to_string_lossy());
            ctx.cfg.set(
                "framework_out",
                d.join("DmGameProbe.framework/DmGameProbe")
                    .to_string_lossy(),
            );
            ctx.cfg.set("modules", "main");
            ctx.cfg.set("app_build", "test-build");
            ctx.cfg.set("shader_chain", "abcdef123456");
            ctx.cfg.set("game", "OodleGame [0100ABCD12340000].nsp");
            let rep = run_chain(&mut ctx);
            let stage = stage_at_open.lock().unwrap().clone();
            assert!(
                stage.starts_with(
                    "stage 3/5: shaders: reading the game's shaders through its Oodle decoder"
                ),
                "the screen must be back on stage 3 once the pre-assembly is signed: {stage:?}"
            );
            (
                rep,
                d.join("gameapp.framework").exists(),
                opens.load(Ordering::SeqCst),
            )
        };

        let (rep_fail, stamped_fail, opens_fail) = run_case("oodle-stamp-fail", true);
        assert_eq!(opens_fail, 1, "Oodle pre-assembly + open must have run");
        assert_ne!(rep_fail.rc, 0, "stage 3 failed: chain must fail");
        assert!(
            !stamped_fail,
            "Oodle pre-assembly must NOT leave gameapp.framework when stage 3 fails"
        );

        let (rep_ok, stamped_ok, opens_ok) = run_case("oodle-stamp-ok", false);
        assert_eq!(opens_ok, 1, "Oodle pre-assembly + open must have run");
        assert_eq!(rep_ok.rc, 0, "stage 3 succeeded: {rep_ok:?}");
        assert!(
            stamped_ok,
            "gameapp.framework must be written once stage 3 succeeds and stage 4 reuses preassembled"
        );
    }
}
