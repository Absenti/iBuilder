//! The real stage workers, behind the `ibuilder-pipeline` adapter traits. Each one is a thin mapping from the pipeline's request to the stage crate's public API
//! (nothing is re-implemented here); a stage whose cargo feature is off is `Unwired` and fails with a message naming it.
//!
//! | pipeline trait | crate | feature | what it calls |
//! |---|---|---|---|
//! | `ProfileDeriver` | `ibuilder-profile` | `profile` | `derive::derive` (stage 0/1), `game::write_profile` (render again) |
//! | `Rewriter` | `ibuilder-rewrite` | `rewrite` | `rewrite` on a rayon pool of `req.jobs` threads, the files `patch_nso.py` writes |
//! | `Assembler` | `ibuilder-macho` | `macho` | `assemble_files(host, out, Game::Dir{flat, modules})` |
//! | `Signer` | `ibuilder-sign` | `sign` | `sign_file` (ad hoc, in place) |
//! | `ModsHost` | `ibuilder-mods` | `mods` | `plan`, `apply_module`, `remove_patched`, `mark_applied` (stage 2), `apply_boot` (the boot) |
//! | `ShaderBackend` | `ibuilder-shaderbuild` (+ `ibuilder-shadersplit`) | `shaders` (`shader-finish`, `shadersplit`) | `build`, `live_translate`; `split` |
//! | `NupReader` | `ibuilder-nup` | `nup` | `extract_application` (a Switch 2 `.nup`) |
//! | `NspReader` | `hc-vfs` | `nsp` | `container::detect`, `extract::extract_to_with` (a `.nsp` / `.xci`) |
//! | `LauncherBase` | none yet | -- | no crate ports `settings.py` |

use ibuilder_pipeline::adapters::*;
use ibuilder_pipeline::ctx::View;
use ibuilder_pipeline::error::{PipelineError, Result};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The identifier the framework is signed with when no app identity applies (the CLI is not the app).
pub const DEFAULT_IDENTIFIER: &str = "dev.ibuilder.app";

/// Make rayon's global pool (what `par_iter` uses outside an `install`) one whose workers run at utility QoS on Apple targets, before a build stage uses it. Same thread count as the
/// default pool. Called only by the build stages' adapters (never by the boot or the live translation), so no game work ever runs on these workers; if some other code already
/// created the global pool the call changes nothing. The calling thread keeps its own priority.
pub fn build_pool() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let _ = rayon::ThreadPoolBuilder::new()
            .start_handler(|_| ibuilder_pipeline::sys::qos::lower_worker_qos())
            .build_global();
    });
}

/// Which stage workers this build of the CLI has.
pub fn wired() -> Vec<&'static str> {
    let mut v = Vec::new();
    if cfg!(feature = "profile") {
        v.push("profile (ibuilder-profile)");
    }
    if cfg!(feature = "rewrite") {
        v.push("rewrite (ibuilder-rewrite)");
    }
    if cfg!(feature = "macho") {
        v.push("assemble (ibuilder-macho)");
    }
    if cfg!(feature = "sign") {
        v.push("sign (ibuilder-sign)");
    }
    if cfg!(feature = "mods") {
        v.push("mods (ibuilder-mods)");
    }
    if cfg!(feature = "nup") {
        v.push("Switch 2 package reader (ibuilder-nup)");
    }
    if cfg!(feature = "nsp") {
        v.push(".nsp/.xci package reader + unpacked dump reader (hc-vfs)");
    }
    if cfg!(feature = "shaders") {
        v.push("shader build + live (ibuilder-shaderbuild)");
    }
    if cfg!(feature = "shadersplit") {
        v.push("shader split (ibuilder-shadersplit)");
    }
    if cfg!(feature = "shader-host-tools") {
        v.push("shader tools as child processes (--engine; Mac only)");
    }
    v
}

/// The adapter set for a CLI / FFI run: every worker whose feature is on; the rest `Unwired`.
pub fn real_adapters(identifier: &str) -> Adapters {
    let mut a = Adapters::unwired();
    #[cfg(feature = "profile")]
    {
        a.profile = Arc::new(RustProfile::default());
    }
    #[cfg(feature = "rewrite")]
    {
        a.rewriter = Arc::new(RustRewriter);
    }
    #[cfg(feature = "macho")]
    {
        a.assembler = Arc::new(RustAssembler);
    }
    #[cfg(feature = "sign")]
    {
        a.signer = Arc::new(RustSigner {
            identifier: identifier.to_string(),
        });
    }
    #[cfg(feature = "mods")]
    {
        a.mods = Some(Arc::new(RustMods));
    }
    #[cfg(feature = "nup")]
    {
        a.nup = Some(Arc::new(RustNup));
    }
    #[cfg(feature = "nsp")]
    {
        a.nsp = Some(Arc::new(RustNsp));
        a.dump = Some(Arc::new(RustDump));
    }
    #[cfg(feature = "shaders")]
    {
        a.shaders = Some(Arc::new(shaders::RustShaders));
    }
    #[cfg(not(target_os = "macos"))]
    {
        a.oodle = Some(Arc::new(
            ibuilder_pipeline::sys::oodle::InProcessOodleProvider,
        ));
    }
    #[cfg(target_os = "macos")]
    {
        a.oodle = Some(Arc::new(crate::oodle_mac::MacDmHostOodleProvider::new(
            None,
        )));
    }
    let _ = identifier;
    a
}

// ---- profile ----------------------------------------------------------------------------------------------------------------------------------------

/// The profile stage over `ibuilder-profile`. `fetcher`: how a game no table knows is asked of the engine's repository when the config says
/// `profile_upstream=1` (docs/UPSTREAM-PROFILES.md): the app's `URLSession` through the FFI's `fetch` callback, `curl` in the Mac binary; `None`
/// (this build cannot fetch): only the upstream cache already in Documents is used.
#[cfg(feature = "profile")]
#[derive(Default)]
pub struct RustProfile {
    pub fetcher: Option<Arc<dyn ibuilder_profile::upstream::Fetcher>>,
}

#[cfg(feature = "profile")]
impl RustProfile {
    pub fn with_fetcher(
        fetcher: Option<Arc<dyn ibuilder_profile::upstream::Fetcher>>,
    ) -> RustProfile {
        RustProfile { fetcher }
    }

    /// The upstream lookup of this run: the cache always (it costs no request), a fetch only with `profile_upstream=1` and a fetcher.
    fn upstream(&self, v: &View<'_>) -> ibuilder_profile::upstream::Upstream {
        use ibuilder_profile::upstream::Upstream;
        let on = v.cfg.get_or("profile_upstream", "0").trim() == "1";
        if on && self.fetcher.is_none() {
            v.log.line("profile: upstream profiles are on (profile_upstream=1) but this build has no way to fetch: only the cache is used");
        }
        let mut up = Upstream::new(
            v.docs.profiles_cache(),
            if on { self.fetcher.clone() } else { None },
        );
        if let Some(r) = v.cfg.get_nonempty("profile_upstream_ref") {
            up.git_ref = r.trim().to_string();
        }
        up
    }
}

#[cfg(feature = "profile")]
impl ProfileDeriver for RustProfile {
    fn derive(&self, v: &View<'_>) -> Result<std::path::PathBuf> {
        use ibuilder_profile::derive::{DeriveConfig, derive};
        build_pool();
        let extract = v
            .cfg
            .get("extract_out")
            .ok_or_else(|| PipelineError::missing("extract_out is not in the config"))?;
        let mut cfg = DeriveConfig::new(extract, v.bundle);
        cfg.exe_dir = v.cfg.get("exe_dir").map(Into::into);
        cfg.romfs = v.cfg.get_nonempty("romfs").map(Into::into);
        // a DirectArchive image (DMROMFS2) is listed through its sidecar, by the same reader stage 3 uses (the profile's default image is <extract>/RomFS.img)
        let image = cfg
            .romfs
            .clone()
            .unwrap_or_else(|| Path::new(extract).join("RomFS.img"));
        if image.is_file()
            && let Some(line) = prepare_romfs_main(&image, v)?
        {
            v.log.line(&format!("profile: {line}"));
        }
        cfg.profile = v.cfg.get_nonempty("profile").map(Into::into);
        cfg.profile_out = None; // <extract>/../profile-derived/<id>: Documents/profile-derived/<id>
        cfg.upstream = Some(self.upstream(v));
        let log = v.log;
        derive(&cfg, &mut |l| log.line(l)).map_err(|e| PipelineError::failed(e.to_string()))
    }

    fn render(&self, v: &View<'_>, tid: &str, profile: &Path) -> Result<()> {
        use ibuilder_profile::game::{Game, find_dir, write_profile};
        build_pool();
        let games = v.bundle.join("dm").join("games");
        // the derived table first (this device's corrections), then the bundle's, then the upstream cache: ibuilder_pipeline::tsv::game_table_dir's order
        let dir = ibuilder_pipeline::tsv::game_table_dir(&v.docs.profile_derived(), v.bundle, tid)
            .unwrap_or_else(|| find_dir(tid, &games, &[v.docs.profile_derived()], true));
        let g = Game::load_dir(&dir).map_err(|e| PipelineError::failed(e.to_string()))?;
        write_profile(&g, profile).map_err(|e| PipelineError::failed(e.to_string()))?;
        Ok(())
    }
}

// ---- rewrite ----------------------------------------------------------------------------------------------------------------------------------------

/// A module's bytes for the rewrite: a read-only file mapping when the file can be mapped, else the file read into memory. A mapping's pages are clean file-backed pages: they
/// count in the resident size but not in the footprint jetsam is expressed in (the 72 MB of `main` stood in the footprint for the whole rewrite when it was `fs::read`;
/// docs/chain/MEMORY-RUST.md section 5). Only this process reads the file while it is mapped (the rewrite writes to its own folder; a mods copy is a different file).
#[cfg(feature = "rewrite")]
enum ModuleBytes {
    Mapped(memmap2::Mmap),
    Read(Vec<u8>),
}

#[cfg(feature = "rewrite")]
impl ModuleBytes {
    fn open(path: &Path) -> std::io::Result<ModuleBytes> {
        if let Ok(f) = std::fs::File::open(path) {
            // SAFETY: a read-only private mapping of a file no one writes while the rewrite runs (see the type's documentation); the same as `ibuilder_nso::read`.
            #[allow(unsafe_code)]
            if let Ok(m) = unsafe { memmap2::Mmap::map(&f) } {
                return Ok(ModuleBytes::Mapped(m));
            }
        }
        std::fs::read(path).map(ModuleBytes::Read) // empty file, odd file system: the plain read, with its own error
    }
}

#[cfg(feature = "rewrite")]
impl std::ops::Deref for ModuleBytes {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match self {
            ModuleBytes::Mapped(m) => m,
            ModuleBytes::Read(v) => v,
        }
    }
}

#[cfg(feature = "rewrite")]
fn parse_widescreen_aspect(raw: &str) -> Option<f64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let val = if let Some((num, den)) = s.split_once(':') {
        let n: f64 = num.trim().parse().ok()?;
        let d: f64 = den.trim().parse().ok()?;
        if !(n.is_finite() && d.is_finite() && n > 0.0 && d > 0.0) {
            return None;
        }
        n / d
    } else {
        s.parse().ok()?
    };
    (val.is_finite() && val > 0.0).then_some(val)
}

/// `pyrewrite_driver.run_once(patch_nso.py, [script, src, sub, m], env)`: rewrite one module and write what `patch_nso.py` writes into `req.out_dir`.
#[cfg(feature = "rewrite")]
pub struct RustRewriter;

#[cfg(feature = "rewrite")]
impl Rewriter for RustRewriter {
    fn code_version(&self) -> &str {
        ibuilder_rewrite::code_version()
    }

    fn rewrite(&self, req: &RewriteRequest<'_>, v: &View<'_>) -> Result<()> {
        use std::io::Write;
        // paches/engine/0301: DM_REWRITE_JOBS below 1 is refused by `patch_nso.py` with `sys.exit`, which `pyrewrite_driver.run_once` turns into an ordinary error
        if req.jobs == 0 {
            return Err(PipelineError::failed(
                "patch_nso.py stopped: [RED] DM_REWRITE_JOBS must be a positive integer",
            ));
        }
        let data = ModuleBytes::open(req.src)
            .map_err(|e| PipelineError::io(format!("read {}", req.src.display()), e))?;
        if req.arm32 {
            let r = ibuilder_rewrite::arm32::translate_nso(&data, req.out_dir, req.module)
                .map_err(|e| PipelineError::failed(e.msg))?;
            v.log.line(&format!("  {}", r.log_line(req.module)));
            return Ok(());
        }
        let tid = v
            .cfg
            .get_nonempty("profile")
            .and_then(|p| ibuilder_pipeline::tsv::profile_title_id(Path::new(p)));
        let turbo = v
            .env
            .get("IBUILDER_APPLE_SILICON_TURBO")
            .or_else(|| ibuilder_pipeline::env::rust_option("IBUILDER_APPLE_SILICON_TURBO"))
            .map(|val| {
                matches!(
                    val.trim().to_ascii_lowercase().as_str(),
                    "1" | "on" | "yes" | "true"
                )
            })
            .unwrap_or(false);
        let target_aspect = req.target_aspect.and_then(parse_widescreen_aspect);
        let opts = ibuilder_rewrite::Options {
            workers: req.jobs.max(1),
            game: tid,
            games_dirs: vec![
                v.docs.profile_derived(),
                v.bundle.join("dm").join("games"),
                v.docs.profiles_cache(),
            ],
            apple_silicon_turbo: turbo,
            target_aspect,
            exefs_orig: req.exefs_orig.map(Path::to_path_buf),
            cheat_dir: req.cheat_dir.map(Path::to_path_buf),
            ..Default::default()
        };
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(req.jobs.max(1))
            .start_handler(|_| ibuilder_pipeline::sys::qos::lower_worker_qos())
            .build()
            .map_err(|e| PipelineError::failed(e.to_string()))?;
        let name = req.src.to_string_lossy().into_owned();
        let r = pool
            .install(|| ibuilder_rewrite::rewrite(&data, &name, req.module, &opts))
            .map_err(|e| PipelineError::failed(e.msg))?;
        drop(data); // the module is not needed once the rewrite holds its own image
        for l in &r.log {
            v.log.line(&format!("  {}: {l}", req.module));
        }
        let p = |ext: &str| req.out_dir.join(format!("{}.{ext}", req.module));
        let io = |what: &str, e: std::io::Error| PipelineError::io(what.to_string(), e);
        {
            let f =
                std::fs::File::create(p("patched.bin")).map_err(|e| io("create patched.bin", e))?;
            let mut bw = std::io::BufWriter::with_capacity(1 << 20, f);
            r.write_patched(&mut bw)
                .map_err(|e| io("write patched.bin", e))?;
            bw.flush().map_err(|e| io("flush patched.bin", e))?;
        }
        for (ext, text) in [
            ("fixups.tsv", &r.fixups),
            ("gates.tsv", &r.gates),
            ("sites.tsv", &r.sites),
            ("cuts.tsv", &r.cuts),
            ("changed.tsv", &r.changed),
            ("obs.tsv", &r.obs),
        ] {
            std::fs::write(p(ext), text).map_err(|e| io(ext, e))?;
        }
        if let Some(m) = &r.match_tsv {
            std::fs::write(p("match.tsv"), m).map_err(|e| io("match.tsv", e))?;
        }
        if let Some(t) = &r.cheat_trampolines {
            std::fs::write(req.out_dir.join("cheat_trampolines.tsv"), t)
                .map_err(|e| io("cheat_trampolines.tsv", e))?;
        }
        if let Some(b) = &r.build_src {
            std::fs::write(req.out_dir.join("build_src.sha256"), b)
                .map_err(|e| io("build_src.sha256", e))?;
        }
        Ok(())
    }

    fn romfs_files(&self, romfs: &Path, v: &View<'_>) -> Result<Option<Vec<RomfsFile>>> {
        #[cfg(feature = "shadersplit")]
        {
            use ibuilder_shadersplit::image::{ImageFile, Loc, is_image, walk_dir};
            use ibuilder_shadersplit::source::{FileSource, Source};

            struct LocRead(Loc);
            impl RomfsRead for LocRead {
                fn read_at(&self, off: u64, buf: &mut [u8]) -> std::io::Result<usize> {
                    match &self.0 {
                        Loc::Image {
                            file,
                            off: base,
                            len,
                        } => {
                            if off >= *len || buf.is_empty() {
                                return Ok(0);
                            }
                            let n = buf.len().min((*len - off) as usize);
                            file.read_at(base + off, &mut buf[..n])
                        }
                        Loc::Path(p, _) => FileSource::open(p)?.read_at(off, buf),
                    }
                }
            }

            let entries = if romfs.is_file() {
                prepare_romfs_main(romfs, v)?;
                if !is_image(romfs) {
                    return Ok(None);
                }
                let img = Arc::new(ImageFile::open(romfs).map_err(PipelineError::failed)?);
                img.files()
            } else if romfs.is_dir() {
                walk_dir(romfs)
                    .map_err(|e| PipelineError::io(format!("walk {}", romfs.display()), e))?
            } else {
                return Ok(None);
            };
            Ok(Some(
                entries
                    .into_iter()
                    .map(|e| RomfsFile {
                        path: e.rel,
                        len: e.loc.len(),
                        data: Arc::new(LocRead(e.loc)),
                    })
                    .collect(),
            ))
        }
        #[cfg(not(feature = "shadersplit"))]
        {
            let _ = (romfs, v);
            Ok(None)
        }
    }

    fn zstd_decompress(&self, data: &[u8], dict: Option<&[u8]>) -> Result<Option<Vec<u8>>> {
        #[cfg(feature = "shadersplit")]
        {
            use ibuilder_shadersplit::zstd::{Ruzstd, Zstd};
            Ruzstd
                .decompress(data, dict, None)
                .map(Some)
                .map_err(PipelineError::failed)
        }
        #[cfg(not(feature = "shadersplit"))]
        {
            let _ = (data, dict);
            Ok(None)
        }
    }
}

// ---- assemble ---------------------------------------------------------------------------------------------------------------------------------------

/// `assemble.build(host, out, flat, modules)`
#[cfg(feature = "macho")]
pub struct RustAssembler;

#[cfg(feature = "macho")]
impl Assembler for RustAssembler {
    fn assemble(&self, req: &AssembleRequest<'_>, _v: &View<'_>) -> Result<AssembleInfo> {
        use ibuilder_macho::assemble::{Game, assemble_files, assemble_multi_files};
        build_pool();
        let game = Game::Dir {
            dir: req.flat.to_path_buf(),
            modules: req.modules.to_vec(),
        };
        let r = if req.extra_programs.is_empty() {
            assemble_files(req.host, req.out, &game, req.tag)
        } else {
            let mut programs: Vec<(&str, Game)> = Vec::with_capacity(1 + req.extra_programs.len());
            programs.push((req.tag, game));
            for p in req.extra_programs {
                programs.push((
                    p.tag.as_str(),
                    Game::Dir {
                        dir: p.flat.clone(),
                        modules: p.modules.clone(),
                    },
                ));
            }
            assemble_multi_files(req.host, req.out, &programs)
        }
        .map_err(|e| PipelineError::failed(e.to_string()))?;
        Ok(AssembleInfo {
            ncmds: Some(r.info.n_load_commands as u32),
        })
    }
}

// ---- sign -------------------------------------------------------------------------------------------------------------------------------------------

/// `_dmgameapp.sign` for a Mac / CLI run: the in-process ad-hoc signature (no certificate, no provisioning profile).
#[cfg(feature = "sign")]
pub struct RustSigner {
    pub identifier: String,
}

#[cfg(feature = "sign")]
impl Signer for RustSigner {
    fn sign(&self, framework_dir: &Path, exe: &str, _v: &View<'_>) -> SignOutcome {
        build_pool();
        let path = framework_dir.join(exe);
        match ibuilder_sign::sign_file(&path, Some(&self.identifier)) {
            Ok(info) => SignOutcome {
                rc: 0,
                mode: "adhoc(ibuilder-sign, no certificate)".into(),
                identifier: info.identifier,
                err: String::new(),
            },
            Err(e) => SignOutcome {
                rc: 20,
                mode: "adhoc(ibuilder-sign, no certificate)".into(),
                identifier: self.identifier.clone(),
                err: e.to_string(),
            },
        }
    }
    fn identifier(&self) -> String {
        self.identifier.clone()
    }
}

// ---- the Switch 2 package ---------------------------------------------------------------------------------------------------------------------------

/// `gameapp_pipeline.extract_nup` through `ibuilder-nup` (the Rust port of `pack_nup.py`): the config's `nup` container into `extract_out` (`ExeFS/`, `RomFS.img`, `control.nacp`,
/// `icon.jpg`, `romfs_programs/`) and its DLC into `Documents/games/<title id>/aoc`. The newest version of the highest program is read; every file is checked against the container's
/// SHA-256; the RomFS image is written by `threads` workers straight from the container (never unpacked into loose files). The stage's progress goes to the stage file and the log
/// (a line every 5 s), the pipeline's cancel flag stops it between chunks.
#[cfg(feature = "nup")]
pub struct RustNup;

#[cfg(feature = "nup")]
impl NupReader for RustNup {
    fn extract_nup(&self, v: &View<'_>) -> Result<String> {
        use ibuilder_nup::{Nup, Options, Progress, extract_application};
        build_pool();
        use ibuilder_pipeline::stage::write_stage;
        use std::sync::atomic::{AtomicBool, Ordering};
        let path = PathBuf::from(
            v.cfg
                .get_nonempty("nup")
                .ok_or_else(|| PipelineError::missing("nup is not in the config"))?,
        );
        let extract = v
            .cfg
            .get_nonempty("extract_out")
            .map(PathBuf::from)
            .unwrap_or_else(|| v.docs.extract());
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let nup_program = match v.cfg.get_nonempty("nup_program") {
            Some(s) => Some(s.parse::<u32>().map_err(|_| {
                PipelineError::failed(format!("invalid nup_program {s:?}: expected an integer"))
            })?),
            None => None,
        };
        let nup_version = match v.cfg.get_nonempty("nup_version") {
            Some(s) => Some(parse_nup_version(s).map_err(PipelineError::failed)?),
            None => None,
        };
        let nup = Nup::open(&path).map_err(|e| PipelineError::failed(e.to_string()))?;
        let cancel = Arc::new(AtomicBool::new(false));
        let mut opts = Options {
            threads: v
                .cfg
                .get_nonempty("nup_jobs")
                .and_then(|s| s.parse().ok())
                .unwrap_or(0),
            cancel: cancel.clone(),
            progress_ms: 5000,
            romfs_source: romfs_source_asked(v),
            ..Options::default()
        };
        let (log, docs) = (v.log, v.docs);
        let lines: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
        {
            let lines = lines.clone();
            opts.say = Some(Arc::new(move |l: &str| {
                lines.lock().unwrap().push(l.to_string())
            }));
        }
        let (tx, rx) = std::sync::mpsc::channel::<Progress>();
        let (tx, rx) = (std::sync::Mutex::new(tx), std::sync::Mutex::new(rx));
        opts.progress = Some(Arc::new(move |p: &Progress| {
            let _ = tx.lock().unwrap().send(p.clone());
        }));
        let games = v.docs.clone();
        let aoc = move |tid: &str| games.game_dir(tid).join("aoc");
        let done = AtomicBool::new(false);
        let result = std::thread::scope(|s| {
            // the pipeline's cancel flag (a borrow) to the reader's (an Arc), and the reader's progress and lines to the pipeline's stage file and log
            s.spawn(|| {
                while !done.load(Ordering::Relaxed) {
                    if v.cancelled() {
                        cancel.store(true, Ordering::Relaxed);
                    }
                    while let Ok(p) = rx.lock().unwrap().try_recv() {
                        let text = format!(
                            "reading the Switch 2 package ({name}): {} {:.1} of {:.1} GB",
                            p.step,
                            p.done_bytes as f64 / 1e9,
                            p.total_bytes as f64 / 1e9
                        );
                        write_stage(docs, 1, 5, &text, Some(log));
                    }
                    flush_lines(&lines, log);
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
            });
            let r = extract_application(
                &path,
                &extract,
                Some(&aoc),
                nup_program,
                nup_version,
                Some(nup),
                &opts,
            );
            done.store(true, Ordering::Relaxed);
            r
        });
        flush_lines(&lines, log);
        match result {
            Ok(x) => {
                log.line(&format!("nup: image {} ({} DLC)", x.how.as_str(), x.dlc));
                let say = |l: &str| log.line(l);
                #[cfg(feature = "nsp")]
                if !v.cfg.nsp_dlc().is_empty() {
                    let (_, keys) = load_prod_keys(v)?;
                    let direct = romfs_source_asked(v);
                    stage_nup_attached_dlc(
                        v,
                        &keys,
                        &extract,
                        x.application,
                        &x.title_id,
                        x.dlc > 0,
                        direct,
                        &say,
                    )?;
                }
                // no DLC inside the .nup and none attached: the images of DLC attached to an earlier build go, so a DLC taken off the game's page is not
                // mounted by the next one (as stage_dlc does for a .nsp with an empty list)
                if x.dlc == 0 && v.cfg.nsp_dlc().is_empty() {
                    let gone =
                        ibuilder_nup::dlc::prune(&v.docs.game_dir(&x.title_id).join("aoc"), &[]);
                    if !gone.is_empty() {
                        say(&format!(
                            "dlc: images of DLC no longer attached removed (index {gone:?})"
                        ));
                    }
                }
                if let Some(aoc_src) = v.cfg.get_nonempty("aoc_dir") {
                    let aoc_dst = v.docs.game_dir(&x.title_id).join("aoc");
                    stage_aoc_dir(Path::new(aoc_src), &aoc_dst, &say)?;
                }
                Ok(x.title_id)
            }
            Err(ibuilder_nup::Error::Cancelled) => Err(PipelineError::failed(
                "reading the Switch 2 package was cancelled",
            )),
            Err(e) => Err(PipelineError::failed(e.to_string())),
        }
    }
}

/// Parse a `.nup` version selector (`base` -> 0, `v<N>` / `V<N>` -> N, or `<N>` -> N).
#[cfg(feature = "nup")]
pub fn parse_nup_version(s: &str) -> std::result::Result<u32, String> {
    let t = s.trim();
    if t.eq_ignore_ascii_case("base") {
        return Ok(0);
    }
    let digits = t
        .strip_prefix('v')
        .or_else(|| t.strip_prefix('V'))
        .unwrap_or(t);
    digits
        .parse::<u32>()
        .map_err(|_| format!("invalid nup_version {s:?}: expected 'base', 'v<N>', or an integer"))
}

/// The reader's lines so far, to the pipeline's log. The batch is taken under the lock and logged after it: the log is the app's callback, and the reader's threads push their lines under
/// that lock (review r3 §4.7; a `for` over `lock().drain(..)` keeps the guard for the whole loop).
#[cfg(feature = "nup")]
fn flush_lines(lines: &std::sync::Mutex<Vec<String>>, log: &dyn ibuilder_pipeline::log::Log) {
    let batch: Vec<String> = std::mem::take(&mut *lines.lock().unwrap());
    for l in batch {
        log.line(&l);
    }
}

#[cfg(all(test, feature = "nup"))]
mod nup_tests {
    use super::flush_lines;
    use std::sync::Mutex;

    /// Review r3 §4.7: the app's log callback runs with the lines' lock released (the reader's threads push their lines under it).
    #[test]
    fn the_log_is_called_with_the_lines_lock_released() {
        let lines = Mutex::new(vec!["one".to_string(), "two".to_string()]);
        let seen = Mutex::new(Vec::new());
        let log = |l: &str| {
            seen.lock()
                .unwrap()
                .push((l.to_string(), lines.try_lock().is_ok()));
        };
        flush_lines(&lines, &log);
        assert_eq!(
            *seen.lock().unwrap(),
            [("one".to_string(), true), ("two".to_string(), true)]
        );
        assert!(lines.lock().unwrap().is_empty());
    }
}

// ---- a .nsp / .xci container --------------------------------------------------------------------------------------------------------------------------

/// The `prod.keys` a container read needs: the config's `keys` row, else `IBUILDER_PROD_KEYS` in the environment the run was given, else `~/.switch/prod.keys` when it is
/// there. `Err` says both ways to give it.
#[cfg(feature = "nsp")]
fn prod_keys_path(v: &View<'_>) -> Result<PathBuf> {
    if let Some(p) = v.cfg.get_nonempty("keys") {
        return Ok(PathBuf::from(p));
    }
    if let Some(p) = v.env.get("IBUILDER_PROD_KEYS").filter(|p| !p.is_empty()) {
        return Ok(PathBuf::from(p));
    }
    if let Some(home) = v.env.get("HOME").filter(|h| !h.is_empty()) {
        let p = Path::new(&home).join(".switch").join("prod.keys");
        if p.is_file() {
            return Ok(p);
        }
    }
    Err(PipelineError::failed(
        "reading a .nsp/.xci needs the console keys: set `keys=` to a prod.keys (the `--keys` option), or IBUILDER_PROD_KEYS to it",
    ))
}

/// The console keys of [`prod_keys_path`], parsed (never logged): `Err` when the file cannot be read or is not a complete `prod.keys`.
#[cfg(feature = "nsp")]
fn load_prod_keys(v: &View<'_>) -> Result<(PathBuf, Arc<hc_keys::Keys>)> {
    let keys_path = prod_keys_path(v)?;
    let text = std::fs::read_to_string(&keys_path).map_err(|e| {
        PipelineError::failed(format!(
            "the console keys {} cannot be read: {e} (set `keys=` / --keys or IBUILDER_PROD_KEYS)",
            keys_path.display()
        ))
    })?;
    let keys = hc_keys::Keys::parse(&text)
        .map(Arc::new)
        .map_err(|e| PipelineError::failed(format!("{}: {e}", keys_path.display())))?;
    if !keys.has("header_key") {
        return Err(PipelineError::failed(format!(
            "{}: no header_key in it: this is not a complete prod.keys",
            keys_path.display()
        )));
    }
    Ok((keys_path, keys))
}

/// Register only the game's main RomFS image (no DLC images). Used by stage 0 (`ProfileStage::derive`)
/// before `Documents/profile.tsv` is overwritten for the current game: reading `profile.tsv` there would
/// pick up the previous game's `title_id` and fail if that game had DirectArchive `.nsp`/`.xci` DLCs
/// while the current `.nup` build has no `keys=` configured (or the previous game's container was deleted).
#[cfg(any(feature = "nup", feature = "nsp"))]
pub fn prepare_romfs_main(romfs: &Path, v: &View<'_>) -> Result<Option<String>> {
    let keys = || -> ibuilder_nup::Result<Arc<ibuilder_nup::image_data::Keys>> {
        #[cfg(feature = "nsp")]
        {
            load_prod_keys(v)
                .map(|(_, k)| k)
                .map_err(|e| ibuilder_nup::Error::Msg(e.to_string()))
        }
        #[cfg(not(feature = "nsp"))]
        {
            let _ = v;
            Err(ibuilder_nup::Error::Msg(
                "a DMSRC002 descriptor is read with the console keys, and this build has no .nsp support (cargo feature nsp)".into(),
            ))
        }
    };
    ibuilder_nup::image_data::register(romfs, &keys)
        .map(|done| {
            done.map(|what| {
                format!(
                    "{}: DirectArchive image, its data registered for the chain's readers ({what})",
                    romfs.display()
                )
            })
        })
        .map_err(|e| PipelineError::failed(e.to_string()))
}

#[cfg(not(any(feature = "nup", feature = "nsp")))]
pub fn prepare_romfs_main(_romfs: &Path, _v: &View<'_>) -> Result<Option<String>> {
    Ok(None)
}

/// The game's RomFS image made readable by every reader of the chain (`docs/DIRECT-ARCHIVE.md`), before one reads it: a DirectArchive image (`DMROMFS2`, its
/// data region a hole) gets its sidecar opened -- `DMSRC001`: the `.nup`'s raw extents; `DMSRC002`: the NCA's RomFS through `romfs_nca::Mount`, with the run's
/// keys (`keys=`, as stage 1) -- and registered in `ibuilder_shadersplit::image`, the one image reader the profile's listing, the split, its probe and the
/// GL / Vulkan layer all go through. `Ok(None)`: nothing to do (a full image, a folder, or already registered for this file); `Err`: the sidecar is missing or
/// refused, by name (the image is then not registered, and every reader refuses it rather than reading its hole).
#[cfg(any(feature = "nup", feature = "nsp"))]
pub fn prepare_romfs(romfs: &Path, v: &View<'_>) -> Result<Option<String>> {
    let main = prepare_romfs_main(romfs, v)?;
    let keys = || -> ibuilder_nup::Result<Arc<ibuilder_nup::image_data::Keys>> {
        #[cfg(feature = "nsp")]
        {
            load_prod_keys(v)
                .map(|(_, k)| k)
                .map_err(|e| ibuilder_nup::Error::Msg(e.to_string()))
        }
        #[cfg(not(feature = "nsp"))]
        {
            let _ = v;
            Err(ibuilder_nup::Error::Msg(
                "a DMSRC002 descriptor is read with the console keys, and this build has no .nsp support (cargo feature nsp)".into(),
            ))
        }
    };
    // the game's DLC images (`Documents/games/<id>/aoc/<index>.img`, stage 1's `stage_dlc` or a `.nup`'s): the split reads them beside the RomFS, and a DirectArchive one is just as
    // much a hole as the game's own
    let mut notes: Vec<String> = main.into_iter().collect();
    if let Some(tid) = v
        .cfg
        .get_nonempty("profile")
        .and_then(|p| ibuilder_pipeline::tsv::profile_title_id(Path::new(p)))
    {
        let aoc = v.docs.game_dir(&tid).join("aoc");
        let mut images: Vec<PathBuf> = std::fs::read_dir(&aoc)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.extension().is_some_and(|x| x == "img")
                    && !p
                        .file_name()
                        .is_some_and(|n| n.to_string_lossy().starts_with('.'))
            })
            .collect();
        images.sort();
        for img in images {
            if let Some(what) = ibuilder_nup::image_data::register(&img, &keys)
                .map_err(|e| PipelineError::failed(e.to_string()))?
            {
                notes.push(format!(
                    "{}: DirectArchive DLC image, its data registered ({what})",
                    img.display()
                ));
            }
        }
    }
    Ok((!notes.is_empty()).then(|| notes.join("; ")))
}

/// Without a container reader there is no sidecar reader either: a DirectArchive image is refused by its readers, by name.
#[cfg(not(any(feature = "nup", feature = "nsp")))]
pub fn prepare_romfs(_romfs: &Path, _v: &View<'_>) -> Result<Option<String>> {
    Ok(None)
}

/// The switch DirectArchive answers to, for a `.nup` (`ibuilder_nup::Options::romfs_source`) and for a `.nsp` / `.xci` alike: set in the run's environment or the process's
/// to a value other than empty or `0` (`romfs_source_asked`).
#[cfg(any(feature = "nup", feature = "nsp"))]
pub const ROMFS_SOURCE_ENV: &str = "IBUILDER_ROMFS_SOURCE";

/// A value of `ROMFS_SOURCE_ENV` that asks for DirectArchive: `IBUILDER_ROMFS_SOURCE=0` (or empty) is off, not on.
#[cfg(any(feature = "nup", feature = "nsp"))]
fn romfs_source_on(value: Option<&str>) -> bool {
    value.is_some_and(|s| !matches!(s.trim(), "" | "0"))
}

/// Whether the run asks for DirectArchive (`ROMFS_SOURCE_ENV`), in its environment or the process's.
#[cfg(any(feature = "nup", feature = "nsp"))]
fn romfs_source_asked(v: &View<'_>) -> bool {
    romfs_source_on(v.env.get(ROMFS_SOURCE_ENV).as_deref())
        || romfs_source_on(ibuilder_pipeline::env::rust_option(ROMFS_SOURCE_ENV).as_deref())
}

/// DirectArchive for a `.nsp` / `.xci` (`docs/DIRECT-ARCHIVE.md`): `extract/RomFS.img` written as a DMROMFS2 descriptor (header + index, the data a hole) and `RomFS.img.src`
/// (`DMSRC002`) instead of the multi-GB image; the host reads the files out of the container at run time through the app's seam. `Err` is the refusal's reason (a solid `.nsz`, an
/// `NCZBLOCK` entry of an `.xcz` without its opt-in, a container outside Documents, unreadable tables...): the caller then extracts the image in full, as before.
#[cfg(feature = "nsp")]
fn write_direct_descriptor(
    container: &Path,
    update: Option<&Path>,
    title: Option<u64>,
    keys: &Arc<hc_keys::Keys>,
    image: &Path,
    say: &dyn Fn(&str),
) -> std::result::Result<(ibuilder_nup::romfs_nca::DescriptorReport, usize), String> {
    use ibuilder_nup::romfs_nca::{
        DescriptorOptions, MANIFEST, Mount, write_descriptor_in_documents, write_manifest,
    };
    let opts = DescriptorOptions {
        allow_solid_ncz: false,
        say: Some(say),
        title,
    };
    let r = write_descriptor_in_documents(container, update, keys, image, &opts)
        .map_err(|e| e.to_string())?;
    // Mounted once here, as the host will at the boot: a descriptor that does not serve its files fails now, with a full extraction left to do, not in the game. The profile's
    // listing of the RomFS (every file's size and first 32 bytes) is read through it, so the profile never opens the DMROMFS2 image as if it held the data.
    let mount = Mount::open_in_documents(&r.sidecar, keys.clone())
        .map_err(|e| format!("the descriptor does not mount: {e}"))?;
    let threads = mount.romfs().workers().max(1);
    let manifest = image.with_file_name(MANIFEST);
    let n = write_manifest(image, &mount, &manifest, threads)
        .map_err(|e| format!("the RomFS listing could not be read through the mount: {e}"))?;
    Ok((r, n))
}

/// The applications of a container, one line each (`ibuilder titles`, and stage 1's log for a container of several).
#[cfg(feature = "nsp")]
fn application_lines(apps: &[hc_vfs::extract::Application], title: Option<u64>) -> Vec<String> {
    let ver = |v: u32| format!("{}.{}.{}", v >> 16, (v >> 8) & 0xFF, v & 0xFF);
    apps.iter()
        .map(|a| {
            let built = match title {
                Some(t) => t == a.title_id || a.programs.iter().any(|p| p.title_id == t),
                None => a.default,
            };
            let programs = a
                .programs
                .iter()
                .map(|p| {
                    format!(
                        "{:016X} {} {:.2} GB{}{}",
                        p.title_id,
                        p.nca,
                        p.bytes as f64 / 1e9,
                        if p.from_update { " (update)" } else { "" },
                        if p.ctr_ex { " CTR-Ex" } else { "" }
                    )
                })
                .collect::<Vec<_>>()
                .join("; ");
            format!(
                "{:016X}  {}  base {}, update {}  [{}]{}",
                a.title_id,
                a.name.as_deref().unwrap_or("(no name)"),
                ver(a.version),
                a.update_version.map(ver).unwrap_or_else(|| "none".into()),
                programs,
                if built {
                    if title.is_some() {
                        "  <- built (--title)"
                    } else {
                        "  <- built (default)"
                    }
                } else {
                    ""
                }
            )
        })
        .collect()
}

/// Stage 1's log of a container of several applications: each one, and which is built.  Nothing for a container of one.
#[cfg(feature = "nsp")]
fn log_applications(v: &View<'_>, path: &Path, keys: &hc_keys::Keys, title: Option<u64>) {
    use hc_vfs::extract::{self, Opened, Options};
    let quiet = Options::default();
    let Ok(c) = Opened::open(path, keys, &quiet) else {
        return;
    };
    let apps = extract::applications(&c, keys, &quiet);
    if apps.len() < 2 && title.is_none() {
        return;
    }
    v.log.line(&format!(
        "nsp: {} applications in this container{}",
        apps.len(),
        if title.is_none() {
            " (no nsp_title / --title: the largest is built; another one with --title <id>)"
        } else {
            ""
        }
    ));
    for l in application_lines(&apps, title) {
        v.log.line(&format!("nsp:   {l}"));
    }
}

/// `ibuilder titles FILE [--keys FILE]`: the applications of a container (keys: `--keys`, else `IBUILDER_PROD_KEYS`, else `~/.switch/prod.keys`).
#[cfg(feature = "nsp")]
pub fn list_titles(container: &Path, keys: Option<&Path>) -> std::result::Result<String, String> {
    use hc_vfs::extract::{self, Opened, Options};
    let keys_path = keys
        .map(Path::to_path_buf)
        .or_else(|| std::env::var_os("IBUILDER_PROD_KEYS").map(PathBuf::from))
        .or_else(|| {
            std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".switch").join("prod.keys"))
        })
        .ok_or("no prod.keys: pass --keys")?;
    let text =
        std::fs::read_to_string(&keys_path).map_err(|e| format!("{}: {e}", keys_path.display()))?;
    let keys = hc_keys::Keys::parse(&text).map_err(|e| format!("{}: {e}", keys_path.display()))?;
    let quiet = Options::default();
    let c = Opened::open(container, &keys, &quiet)
        .map_err(|e| format!("{}: {e}", container.display()))?;
    let apps = extract::applications(&c, &keys, &quiet);
    if apps.is_empty() {
        return Ok(format!(
            "{}: no base CNMT (0x80): no application listed\n",
            container.display()
        ));
    }
    let mut out = format!("{}: {} application(s)\n", container.display(), apps.len());
    for l in application_lines(&apps, None) {
        out.push_str(&l);
        out.push('\n');
    }
    Ok(out)
}

#[cfg(not(feature = "nsp"))]
pub fn list_titles(_: &Path, _: Option<&Path>) -> std::result::Result<String, String> {
    Err("needs a build with the nsp feature (on by default)".into())
}

/// A descriptor of an earlier DirectArchive run, gone before a full extraction (its sidecar and listing would otherwise outlive the DMROMFS2 image they described), or after a
/// failed one.
#[cfg(feature = "nsp")]
fn remove_descriptor(image: &Path) {
    // best effort: a file that cannot go is replaced by the next write (each is written to a `.part` and renamed)
    for p in [
        image.to_path_buf(),
        ibuilder_nup::romfs_nca::sidecar_path(image),
        image.with_file_name(ibuilder_nup::romfs_nca::MANIFEST),
    ] {
        let _ = std::fs::remove_file(&p);
    }
}

/// Stage 1 for a `.nsp` / `.xci` game, through `hc-vfs`: what the file is is detected first (a `.nsz` / `.xcz` is refused with its reason before any key is read),
/// then the program NCA's ExeFS and its RomFS, the control data and the icon are written into `extract_out` -- the same layout the `.nup` path leaves. Everything is
/// read by extents in 4 MiB chunks: a 2.5 GB RomFS is never held in memory. The title id comes back as 16 upper-case hex digits.
#[cfg(feature = "nsp")]
pub struct RustNsp;

#[cfg(feature = "nsp")]
impl NspReader for RustNsp {
    fn extract_nsp(&self, v: &View<'_>) -> Result<String> {
        use hc_vfs::container::{self, Kind};
        use hc_vfs::extract::{self, Options};
        use std::time::Instant;
        let path = PathBuf::from(
            v.cfg
                .get_nonempty("nsp")
                .ok_or_else(|| PipelineError::missing("nsp is not in the config"))?,
        );
        if !path.is_file() {
            return Err(PipelineError::missing(format!(
                "nsp {}: no such file",
                path.display()
            )));
        }
        let extract_out = v
            .cfg
            .get_nonempty("extract_out")
            .map(PathBuf::from)
            .unwrap_or_else(|| v.docs.extract());
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        // The update to superpose (config `nsp_update`: another .nsp, or the same .xci again for a SuperXCI): the RomFS is then the merged one, the ExeFS the update's.
        let mut update = v.cfg.get_nonempty("nsp_update").map(PathBuf::from);
        if let Some(u) = &update
            && !u.is_file()
        {
            return Err(PipelineError::missing(format!(
                "nsp_update {}: no such file",
                u.display()
            )));
        }
        // the application to build in a container of several (config `nsp_title`, `--title`): 16 hex digits
        let title = match v.cfg.get_nonempty("nsp_title") {
            None => None,
            Some(t) => Some(
                u64::from_str_radix(t.trim().trim_start_matches("0x"), 16)
                    .ok()
                    .filter(|t| *t != 0)
                    .ok_or_else(|| {
                        PipelineError::failed(format!(
                            "nsp_title {t}: not a title id (16 hex digits)"
                        ))
                    })?,
            ),
        };
        if v.cancelled() {
            return Err(PipelineError::Cancelled);
        }
        // 1. what the container is, before a key is asked for: a compressed one is named, not half-read
        let mut probe = std::fs::File::open(&path)
            .map_err(|e| PipelineError::io(format!("open {}", path.display()), e))?;
        let len = probe
            .metadata()
            .map_err(|e| PipelineError::io(format!("{}", path.display()), e))?
            .len();
        let kind = container::detect(&mut probe, len)
            .map_err(|e| PipelineError::failed(format!("{name}: {e}")))?;
        match &kind {
            Kind::Nsp => v.log.line(&format!(
                "nsp: {name}: NSP, a PFS0 of NCAs ({:.2} GB)",
                len as f64 / 1e9
            )),
            Kind::Xci { root } => v.log.line(&format!(
                "nsp: {name}: XCI, root HFS0 at 0x{root:x} ({:.2} GB)",
                len as f64 / 1e9
            )),
            Kind::Nsz { entries, ncz } => v.log.line(&format!(
                "nsp: {name}: NSZ, a PFS0 of {entries} entries with {ncz} .ncz (read as a virtual NCA)"
            )),
            Kind::Ncz => v.log.line(&format!(
                "nsp: {name}: a bare .ncz read as a virtual NCA"
            )),
            Kind::Unknown => {
                return Err(PipelineError::failed(format!(
                    "{name}: not a .nsp / .xci container (no PFS0 table, no HEAD header)"
                )));
            }
        }
        // 2. the keys
        let (keys_path, keys) = load_prod_keys(v)?;
        v.log.line(&format!(
            "nsp: keys: {} ({} entries)",
            keys_path.display(),
            keys.len()
        ));
        // a container of several applications (a collection's SuperNSP): each one listed, the one built named (hc_vfs::extract::applications)
        log_applications(v, &path, &keys, title);
        if update.is_none() && extract::has_embedded_update_for(&path, &keys, title) {
            v.log
                .line(&format!("nsp: SuperXCI update auto-detected inside {name}"));
            update = Some(path.clone());
        }
        // 3. the read itself: the crate logs each step of its walk through `say`
        let log = v.log;
        let say = |line: &str| log.line(line);
        let t0 = Instant::now();
        let image = extract_out.join(extract::ROMFS_IMG);
        // DirectArchive (IBUILDER_ROMFS_SOURCE, the `.nup` path's switch): the descriptor first (tens of ms: the RomFS tables only), so a refusal costs nothing and the full
        // extraction below writes the image as before. Any refusal falls back, with one line naming the reason.
        let asked = romfs_source_asked(v);
        let mut direct = None;
        if asked {
            match write_direct_descriptor(&path, update.as_deref(), title, &keys, &image, &say) {
                Ok((r, listed)) => {
                    v.log.line(&format!(
                        "nsp: DirectArchive: the descriptor mounts; {listed} files listed through it into {} for the profile",
                        ibuilder_nup::romfs_nca::MANIFEST
                    ));
                    direct = Some(r)
                }
                Err(e) => {
                    v.log.line(&format!(
                        "nsp: DirectArchive refused, RomFS.img extracted in full instead: {e}"
                    ));
                    remove_descriptor(&image);
                }
            }
        } else {
            // a full image replaces whatever an earlier DirectArchive run left there, sidecar and listing included
            remove_descriptor(&image);
        }
        // The ExeFS is proven against its fs-header's HierarchicalSha256 master hash before a module
        // is written (blueprint §5.1.1): a corrupt or mis-decrypted ExeFS fails stage 1 by name.
        // hc-vfs writes the ExeFS and the control data only: its RomFS.img would be the raw Nintendo RomFS, which no reader of the chain nor the host reads. The image is
        // written below, as the DMROMFS1 every reader takes (romfs_nca::write_image), or it is the descriptor above.
        let allow_damaged = v
            .cfg
            .get_nonempty("allow_damaged")
            .is_some_and(|s| s == "1" || s.eq_ignore_ascii_case("true"));
        let mut opts = Options::with_say(&say)
            .with_exefs_verification()
            .without_romfs()
            .for_title(title);
        opts.extract_html = true;
        let opts = if allow_damaged {
            opts.allowing_damaged()
        } else {
            opts
        };
        let report = match &update {
            None => extract::extract_to_with(&path, &keys, &extract_out, &opts),
            Some(u) => extract::extract_with_update_with(&path, u, &keys, &extract_out, &opts),
        }
        .map_err(|e| {
            if direct.is_some() {
                remove_descriptor(&image);
            }
            PipelineError::failed(format!("{name}: {e}"))
        })?;
        if !report.damaged.is_empty() {
            v.log.line(&format!(
                "nsp: allow_damaged: tolerated {} integrity mismatch(es)",
                report.damaged.len()
            ));
        }
        // the RomFS and the ExeFS must name the same programme (they share the chooser; a mismatch would boot one game's code over another's data)
        let same_programme = |src: &hc_vfs::extract::LogicalSource| {
            src.title_id == report.title_id
                && match &src.update {
                    Some(u) => *u == report.program,
                    None => src.program == report.program,
                }
        };
        if let Some(d) = &direct
            && !same_programme(&d.identity.source)
        {
            v.log.line(&format!(
                "nsp: DirectArchive refused, RomFS.img extracted in full instead: the descriptor describes {} but the ExeFS is {:016X} {}",
                d.identity, report.title_id, report.program
            ));
            remove_descriptor(&image);
            direct = None;
        }
        let mut full_image = None;
        let mut empty_romfs_bytes: Option<u64> = None;
        if direct.is_none() && report.no_romfs {
            remove_descriptor(&image);
            let bytes = ibuilder_nup::romfs_nca::write_empty_image(&image)
                .map_err(|e| PipelineError::failed(format!("{name}: RomFS.img: {e}")))?;
            empty_romfs_bytes = Some(bytes);
        } else if direct.is_none() {
            let threads = std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(4)
                .min(8);
            let cancelled = || v.cancelled();
            let o = ibuilder_nup::romfs_nca::ImageOptions {
                threads,
                say: Some(&say),
                cancelled: Some(&cancelled),
                title,
                ..Default::default()
            };
            let t = Instant::now();
            let r = ibuilder_nup::romfs_nca::write_image(
                &path,
                update.as_deref(),
                keys.clone(),
                &image,
                &o,
            )
            .map_err(|e| match e {
                ibuilder_nup::Error::Cancelled => PipelineError::Cancelled,
                e => PipelineError::failed(format!("{name}: RomFS.img: {e}")),
            })?;
            if !same_programme(&r.identity.source) {
                let _ = std::fs::remove_file(&image);
                return Err(PipelineError::failed(format!(
                    "{name}: the RomFS read is {} but the ExeFS is {:016X} {}: refused",
                    r.identity, report.title_id, report.program
                )));
            }
            full_image = Some((r, t.elapsed().as_secs_f64()));
        }
        // 4. what came out, in the log (the stage's own summary line adds the timing)
        let modules: Vec<&str> = report.exefs.iter().map(|w| w.name.as_str()).collect();
        let exefs_bytes: u64 = report.exefs.iter().map(|w| w.bytes).sum();
        v.log.line(&format!(
            "nsp: ExeFS: {} files, {exefs_bytes} bytes ({})",
            modules.len(),
            modules.join(", ")
        ));
        if let Some(h) = &report.exefs_hash {
            v.log.line(&format!(
                "nsp: ExeFS HierarchicalSha256: {} blocks of 0x{:x}, master {} verified",
                h.blocks,
                h.block_size,
                h.master
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<String>()
            ));
        }
        if let Some(d) = &direct {
            v.log.line(&format!(
                "nsp: RomFS.img: DirectArchive descriptor (DMROMFS2 + DMSRC002): {} files, {} directories, {} bytes of RomFS left in {}; image {} bytes apparent, {} allocated, sidecar {} bytes",
                d.files,
                d.dirs,
                d.identity.len,
                name,
                d.image_len,
                d.image_allocated,
                d.sidecar_len
            ));
        }
        if let Some(bytes) = empty_romfs_bytes {
            v.log.line(&format!(
                "nsp: RomFS.img: DMROMFS1 vide ({bytes} bytes : {} n'a pas de section RomFS)",
                report.program
            ));
        }
        if let Some((r, secs)) = &full_image {
            v.log.line(&format!(
                "nsp: RomFS.img: DMROMFS1, {} files, {} directories, {} bytes ({} bytes of RomFS{}), written in {secs:.1}s by {} decoding threads",
                r.files,
                r.dirs,
                r.image_len,
                r.identity.len,
                if r.identity.source.compressed {
                    ", decompressed from LZ4 buckets"
                } else {
                    ""
                },
                r.threads
            ));
        }
        v.log.line(&format!(
            "nsp: control.nacp: {}, icon.jpg: {}",
            report
                .control_nacp
                .map(|n| format!("{n} bytes"))
                .unwrap_or_else(|| "absent".into()),
            report
                .icon
                .map(|n| format!("{n} bytes"))
                .unwrap_or_else(|| "absent".into())
        ));
        v.log.line(&format!(
            "nsp: title {:016X}, version {}, program {} (in {:.1}s)",
            report.title_id,
            report
                .version
                .map(|x| format!("{}.{}.{}", x >> 16, (x >> 8) & 0xFF, x & 0xFF))
                .unwrap_or_else(|| "unknown".into()),
            report.program,
            t0.elapsed().as_secs_f64()
        ));
        // Multi-program applications (e.g. collections with index > 0 sibling programs): extract each sibling's ExeFS and RomFS into
        // `<extract_out>/program/<idx>/` (so `shaders.rs`'s `discover_sibling_roms` picks up their RomFS automatically) and write
        // `<extract_out>/programs.txt` listing program indices and title IDs.
        stage_sibling_programs(
            v,
            &keys,
            &extract_out,
            &path,
            update.as_deref(),
            report.title_id,
            asked,
            &say,
        )?;
        // the DLC the player attached (config `nsp_dlc`), paired with this game by title id: aoc/<index>.img, the folder the host's add-on content service reads
        stage_dlc(v, &keys, &extract_out, &path, report.title_id, asked, &say)?;
        if let Some(aoc_src) = v.cfg.get_nonempty("aoc_dir") {
            let aoc_dst = v
                .docs
                .game_dir(&format!("{:016X}", report.title_id))
                .join("aoc");
            stage_aoc_dir(Path::new(aoc_src), &aoc_dst, &say)?;
        }
        Ok(format!("{:016X}", report.title_id))
    }
}

/// Detect and extract sibling programs (`index > 0`) of a multi-program application into
/// `<extract_out>/program/<idx>/{ExeFS/,RomFS.img}` and write `<extract_out>/programs.txt`.
/// Removes any stale `<extract_out>/program/` and `<extract_out>/programs.txt` when the game
/// has no sibling programs so single-program builds stay unaffected.
#[cfg(feature = "nsp")]
#[allow(clippy::too_many_arguments)]
fn stage_sibling_programs(
    v: &View<'_>,
    keys: &Arc<hc_keys::Keys>,
    extract_out: &Path,
    container: &Path,
    update: Option<&Path>,
    primary_title: u64,
    direct: bool,
    say: &dyn Fn(&str),
) -> Result<usize> {
    use hc_vfs::extract::{self, Opened, Options};

    let program_root = extract_out.join("program");
    let manifest_path = extract_out.join(ibuilder_pipeline::assemble::PROGRAMS_TXT);
    let _ = std::fs::remove_dir_all(&program_root);
    let _ = std::fs::remove_file(&manifest_path);
    let _ = std::fs::remove_dir_all(extract_out.join("romfs_programs"));
    let _ = std::fs::remove_dir_all(extract_out.join("programs"));

    let quiet = Options::default();
    let Ok(base_opened) = Opened::open(container, keys, &quiet) else {
        return Ok(0);
    };
    let upd_opened = match update {
        Some(u) if u != container => Opened::open(u, keys, &quiet).ok(),
        _ => None,
    };
    let siblings = extract::discover_sibling_programs(
        &base_opened,
        upd_opened.as_ref(),
        primary_title,
        keys,
        &quiet,
    );
    if siblings.is_empty() {
        return Ok(0);
    }

    say(&format!(
        "nsp: multi-program application {:016X}: {} sibling program(s) discovered",
        primary_title,
        siblings.len()
    ));

    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .min(8);
    let upd_path = update.unwrap_or(container);
    let mut manifest_lines = vec![
        "# index\ttitle_id".to_string(),
        format!("0\t{primary_title:016X}"),
    ];

    for sib in &siblings {
        if v.cancelled() {
            return Err(PipelineError::Cancelled);
        }
        let sib_dir = program_root.join(sib.index.to_string());
        std::fs::create_dir_all(&sib_dir)
            .map_err(|e| PipelineError::io(format!("create {}", sib_dir.display()), e))?;

        let allow_damaged = v
            .cfg
            .get_nonempty("allow_damaged")
            .is_some_and(|s| s == "1" || s.eq_ignore_ascii_case("true"));
        let sib_opts = Options::with_say(say)
            .with_exefs_verification()
            .without_romfs()
            .for_title(Some(sib.title_id));
        let sib_opts = if allow_damaged {
            sib_opts.allowing_damaged()
        } else {
            sib_opts
        };
        let sib_report = if sib.in_base && sib.in_update {
            extract::extract_with_update_with(container, upd_path, keys, &sib_dir, &sib_opts)
        } else if sib.in_update {
            extract::extract_to_with(upd_path, keys, &sib_dir, &sib_opts)
        } else {
            extract::extract_to_with(container, keys, &sib_dir, &sib_opts)
        }
        .map_err(|e| {
            PipelineError::failed(format!(
                "sibling program {} ({:016X}): {e}",
                sib.index, sib.title_id
            ))
        })?;

        let (rom_base, rom_upd) = if sib.in_base && sib.in_update {
            (container, Some(upd_path))
        } else if sib.in_update {
            (upd_path, None)
        } else {
            (container, None)
        };
        let sib_image = sib_dir.join(extract::ROMFS_IMG);
        let mut sib_direct = false;
        if direct {
            match write_direct_descriptor(
                rom_base,
                rom_upd,
                Some(sib.title_id),
                keys,
                &sib_image,
                say,
            ) {
                Ok((_, listed)) => {
                    say(&format!(
                        "nsp: program {} ({:016X}): DirectArchive descriptor ({listed} files)",
                        sib.index, sib.title_id
                    ));
                    sib_direct = true;
                }
                Err(e) => {
                    say(&format!(
                        "nsp: program {} ({:016X}): DirectArchive refused, extracting RomFS.img ({e})",
                        sib.index, sib.title_id
                    ));
                    remove_descriptor(&sib_image);
                }
            }
        }
        if !sib_direct {
            let cancelled = || v.cancelled();
            let o = ibuilder_nup::romfs_nca::ImageOptions {
                threads,
                say: Some(say),
                cancelled: Some(&cancelled),
                title: Some(sib.title_id),
                ..Default::default()
            };
            match ibuilder_nup::romfs_nca::write_image(
                rom_base,
                rom_upd,
                keys.clone(),
                &sib_image,
                &o,
            ) {
                Ok(r) => {
                    say(&format!(
                        "nsp: program {} ({:016X}): RomFS.img {} files ({} bytes)",
                        sib.index, sib.title_id, r.files, r.image_len
                    ));
                }
                Err(ibuilder_nup::Error::Cancelled) => return Err(PipelineError::Cancelled),
                Err(e) => {
                    say(&format!(
                        "nsp: program {} ({:016X}): RomFS not extracted ({e})",
                        sib.index, sib.title_id
                    ));
                }
            }
        }

        manifest_lines.push(format!("{}\t{:016X}", sib.index, sib.title_id));
        say(&format!(
            "nsp: program {} ({:016X}): {} ExeFS file(s) -> {}",
            sib.index,
            sib.title_id,
            sib_report.exefs.len(),
            sib_dir.display()
        ));
    }

    std::fs::write(&manifest_path, manifest_lines.join("\n") + "\n")
        .map_err(|e| PipelineError::io(format!("write {}", manifest_path.display()), e))?;
    say(&format!(
        "nsp: wrote {} ({} program(s))",
        manifest_path.display(),
        1 + siblings.len()
    ));
    Ok(siblings.len())
}

/// Stage pre-extracted DLC images (`<index>.img`) from `--aoc-dir` into `games/<title>/aoc/`.
/// Refuses `src == dst` (or nested paths), validates `<1..=2000>.img` names and `DMROMFS1`/`DMROMFS2`
/// magic, and stages via a temporary file + rename so existing targets are never destroyed on error.
#[cfg(any(feature = "nsp", feature = "nup"))]
fn stage_aoc_dir(
    src: &Path,
    dst: &Path,
    say: &dyn Fn(&str),
) -> Result<std::collections::BTreeSet<String>> {
    if !src.is_dir() {
        return Err(PipelineError::failed(format!(
            "aoc_dir {} is not a directory",
            src.display()
        )));
    }
    let canon_src = std::fs::canonicalize(src)
        .map_err(|e| PipelineError::io(format!("canonicalize {}", src.display()), e))?;
    if dst.exists() {
        let canon_dst = std::fs::canonicalize(dst)
            .map_err(|e| PipelineError::io(format!("canonicalize {}", dst.display()), e))?;
        if canon_src == canon_dst
            || canon_dst.starts_with(&canon_src)
            || canon_src.starts_with(&canon_dst)
        {
            return Err(PipelineError::failed(format!(
                "--aoc-dir {} must be outside the DLC staging area {}",
                src.display(),
                dst.display()
            )));
        }
    }
    let mut entries: Vec<(String, PathBuf)> = Vec::new();
    for entry in std::fs::read_dir(src)
        .map_err(|e| PipelineError::io(format!("read {}", src.display()), e))?
        .flatten()
    {
        let p = entry.path();
        if !p.is_file() || p.extension().and_then(|e| e.to_str()) != Some("img") {
            continue;
        }
        let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let stem = &name[..name.len() - 4];
        let valid_idx = !stem.is_empty()
            && !stem.starts_with('0')
            && stem.len() <= 4
            && stem.bytes().all(|b| b.is_ascii_digit())
            && stem
                .parse::<u16>()
                .ok()
                .is_some_and(|n| (1..=2000).contains(&n));
        if !valid_idx {
            return Err(PipelineError::failed(format!(
                "aoc_dir {}: invalid DLC image name '{name}' (expected <1..2000>.img)",
                src.display()
            )));
        }
        let mut magic = [0u8; 8];
        {
            use std::io::Read;
            let mut f = std::fs::File::open(&p)
                .map_err(|e| PipelineError::io(format!("open {}", p.display()), e))?;
            if f.read_exact(&mut magic).is_err() {
                return Err(PipelineError::failed(format!(
                    "aoc_dir {}: '{}' is not a valid DMROMFS1 image",
                    src.display(),
                    name
                )));
            }
            if &magic == b"DMROMFS2" {
                return Err(PipelineError::failed(format!(
                    "aoc_dir {}: '{}' est un descripteur DMROMFS2 sans sa source : joins le fichier d'origine (.nsp / .xci / .nsz)",
                    src.display(),
                    name
                )));
            }
            if &magic != b"DMROMFS1" {
                return Err(PipelineError::failed(format!(
                    "aoc_dir {}: '{}' is not a valid DMROMFS1 image",
                    src.display(),
                    name
                )));
            }
        }
        entries.push((name.to_string(), p));
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));

    std::fs::create_dir_all(dst)
        .map_err(|e| PipelineError::io(format!("create {}", dst.display()), e))?;
    let canon_dst = std::fs::canonicalize(dst)
        .map_err(|e| PipelineError::io(format!("canonicalize {}", dst.display()), e))?;
    if canon_src == canon_dst
        || canon_dst.starts_with(&canon_src)
        || canon_src.starts_with(&canon_dst)
    {
        return Err(PipelineError::failed(format!(
            "--aoc-dir {} must be outside the DLC staging area {}",
            src.display(),
            dst.display()
        )));
    }

    let mut staged = std::collections::BTreeSet::new();
    for (name, p) in &entries {
        let target = dst.join(name);
        let tmp = dst.join(format!(".{name}.stage.tmp"));
        let _ = std::fs::remove_file(&tmp);
        if std::fs::hard_link(p, &tmp).is_err() {
            std::fs::copy(p, &tmp).map_err(|e| {
                PipelineError::io(format!("copy {} -> {}", p.display(), tmp.display()), e)
            })?;
        }
        std::fs::rename(&tmp, &target).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            PipelineError::io(
                format!("rename {} -> {}", tmp.display(), target.display()),
                e,
            )
        })?;
        // Remove any stale DirectArchive sidecars left by an earlier DMROMFS2 image with the same index.
        let _ = std::fs::remove_file(dst.join(format!("{name}.src")));
        let _ = std::fs::remove_file(dst.join(format!("{name}.inputs.json")));
        staged.insert(name.clone());
    }
    if !staged.is_empty() {
        say(&format!(
            "dlc: staged {} image(s) from aoc_dir {} into {}",
            staged.len(),
            src.display(),
            dst.display()
        ));
    }
    Ok(staged)
}

/// Stage separate `.nsp` / `.xci` DLC containers attached (`nsp_dlc=`) to a `.nup` game (R9-M25).
#[cfg(all(feature = "nsp", feature = "nup"))]
#[allow(clippy::too_many_arguments)]
fn stage_nup_attached_dlc(
    v: &View<'_>,
    keys: &Arc<hc_keys::Keys>,
    extract_out: &Path,
    application: u64,
    tid: &str,
    had_embedded_dlc: bool,
    direct: bool,
    say: &dyn Fn(&str),
) -> Result<()> {
    use ibuilder_nup::dlc;
    let list: Vec<PathBuf> = v.cfg.nsp_dlc().into_iter().map(PathBuf::from).collect();
    if list.is_empty() {
        return Ok(());
    }
    if v.cancelled() {
        return Err(PipelineError::Cancelled);
    }
    let aoc = v.docs.game_dir(tid).join("aoc");
    let nacp = std::fs::read(extract_out.join("control.nacp")).ok();
    let base = dlc::aoc_base(nacp.as_deref(), application);
    say(&format!(
        "dlc: {} separate file(s) attached to .nup {tid}; add-on content base id {base:016X}",
        list.len()
    ));
    let chosen = dlc::plan(&list, keys, application, base, say).map_err(|e| match e {
        ibuilder_nup::Error::Cancelled => PipelineError::Cancelled,
        e => PipelineError::failed(e.to_string()),
    })?;
    let cancelled = || v.cancelled();
    let root = if direct {
        ibuilder_nup::romfs_src::documents_root().ok()
    } else {
        None
    };
    let written =
        dlc::write(&chosen, &aoc, keys, root.as_deref(), say, &cancelled).map_err(|e| match e {
            ibuilder_nup::Error::Cancelled => PipelineError::Cancelled,
            e => PipelineError::failed(e.to_string()),
        })?;
    if !had_embedded_dlc {
        let wanted: Vec<u32> = chosen.iter().map(|c| c.index).collect();
        let gone = dlc::prune(&aoc, &wanted);
        if !gone.is_empty() {
            say(&format!(
                "dlc: images of DLC no longer attached removed (index {gone:?})"
            ));
        }
    }
    let direct_n = written.iter().filter(|w| w.direct).count();
    say(&format!(
        "dlc: {} separate DLC in {} ({direct_n} DirectArchive, {} full)",
        written.len(),
        aoc.display(),
        written.len() - direct_n
    ));
    Ok(())
}

/// DLC for a `.nsp` / `.xci` game (`docs/DLC.md`): the containers of the config's `nsp_dlc` (`|`-separated; a `.nsp` per DLC, or the SuperXCI that holds base, update and
/// DLC) read for their add-on contents; the ones that belong to the game (the add-on's meta names its application, which is `title`) become `Documents/games/<title>/aoc/<index>.img`
/// (a DirectArchive descriptor when `IBUILDER_ROMFS_SOURCE` asks for it and the container allows it, the full image otherwise), the index being the DLC's title id minus the
/// control data's `AddOnContentBaseId`. A file for another game, a DLC without its ticket, an index the engine cannot list: stage 1 stops, naming the file. The images of DLC no
/// longer attached are removed, so a DLC taken off the game's page is gone from the next build (and `DM_AOC_DIR`, set by the boot, lists what is there).
#[cfg(feature = "nsp")]
fn should_auto_detect_embedded_dlc(already_in_list: bool, dlc_list_path: &Path) -> bool {
    !already_in_list && !dlc_list_path.is_file()
}

#[cfg(feature = "nsp")]
fn stage_dlc(
    v: &View<'_>,
    keys: &Arc<hc_keys::Keys>,
    extract_out: &Path,
    container: &Path,
    title: u64,
    direct: bool,
    say: &dyn Fn(&str),
) -> Result<()> {
    use ibuilder_nup::dlc;
    let tid = format!("{title:016X}");
    let aoc = v.docs.game_dir(&tid).join("aoc");
    let nacp = std::fs::read(extract_out.join("control.nacp")).ok();
    let base = dlc::aoc_base(nacp.as_deref(), title);
    let mut list: Vec<PathBuf> = v.cfg.nsp_dlc().into_iter().map(PathBuf::from).collect();
    let already_in_list = list.iter().any(|p| p == container);
    if should_auto_detect_embedded_dlc(already_in_list, &v.docs.game_dir(&tid).join("dlc.list"))
        && container.is_file()
        && let Ok(found) = dlc::inspect(container, keys, None)
    {
        let mine: Vec<_> = found
            .add_ons
            .iter()
            .filter(|a| a.application == title)
            .collect();
        if !mine.is_empty() {
            let all_valid = mine.iter().all(|a| {
                a.romfs_error.is_none() && a.title_id > base && a.title_id - base <= dlc::MAX_INDEX
            });
            let name = container
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            if all_valid {
                say(&format!(
                    "dlc: SuperXCI add-on content auto-detected inside {name}"
                ));
                list.push(container.to_path_buf());
            } else {
                say(&format!(
                    "dlc: SuperXCI add-on content inside {name} skipped (missing ticket or out-of-range id)"
                ));
            }
        }
    }
    if list.is_empty() {
        let gone = dlc::prune(&aoc, &[]);
        if !gone.is_empty() {
            say(&format!(
                "dlc: none attached; the images of the DLC taken off the game are removed (index {gone:?})"
            ));
        }
        return Ok(());
    }
    if v.cancelled() {
        return Err(PipelineError::Cancelled);
    }
    say(&format!(
        "dlc: {} file(s) attached to {tid}; add-on content base id {base:016X}",
        list.len()
    ));
    let chosen = dlc::plan(&list, keys, title, base, say).map_err(|e| match e {
        ibuilder_nup::Error::Cancelled => PipelineError::Cancelled,
        e => PipelineError::failed(e.to_string()),
    })?;
    let cancelled = || v.cancelled();
    let root = if direct {
        match ibuilder_nup::romfs_src::documents_root() {
            Ok(r) => Some(r),
            Err(e) => {
                say(&format!(
                    "dlc: DirectArchive not possible, the full images are written: {e}"
                ));
                None
            }
        }
    } else {
        None
    };
    let written =
        dlc::write(&chosen, &aoc, keys, root.as_deref(), say, &cancelled).map_err(|e| match e {
            ibuilder_nup::Error::Cancelled => PipelineError::Cancelled,
            e => PipelineError::failed(e.to_string()),
        })?;
    let wanted: Vec<u32> = chosen.iter().map(|c| c.index).collect();
    let gone = dlc::prune(&aoc, &wanted);
    if !gone.is_empty() {
        say(&format!(
            "dlc: images of DLC no longer attached removed (index {gone:?})"
        ));
    }
    let direct_n = written.iter().filter(|w| w.direct).count();
    say(&format!(
        "dlc: {} DLC in {} ({direct_n} DirectArchive, {} full){}",
        written.len(),
        aoc.display(),
        written.len() - direct_n,
        written
            .iter()
            .filter_map(|w| w.ivfc_master.as_ref().map(|m| format!(
                "; {}: IVFC master {}",
                w.index,
                &m[..16]
            )))
            .collect::<String>()
    ));
    Ok(())
}

#[cfg(all(test, feature = "nsp"))]
mod direct_tests {
    use super::{remove_descriptor, romfs_source_on};
    use std::path::PathBuf;

    fn dir(tag: &str) -> PathBuf {
        let d =
            std::env::temp_dir().join(format!("ibuilder-cli-direct-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// A full extraction replaces a descriptor whole: the image, its sidecar and its listing go before the full image is written.
    #[test]
    fn a_full_extraction_removes_an_earlier_descriptor_whole() {
        let d = dir("remove");
        let img = d.join("RomFS.img");
        let manifest = d.join(ibuilder_nup::romfs_nca::MANIFEST);
        let src = ibuilder_nup::romfs_nca::sidecar_path(&img);
        std::fs::write(&img, b"DMROMFS2 a descriptor").unwrap();
        std::fs::write(&manifest, "/a\t1\t00\n").unwrap();
        std::fs::write(&src, b"DMSRC002").unwrap();
        remove_descriptor(&img);
        assert!(!img.exists() && !manifest.exists() && !src.exists());
        std::fs::remove_dir_all(&d).ok();
    }

    /// `IBUILDER_ROMFS_SOURCE=0` (or empty) is off.
    #[test]
    fn romfs_source_zero_is_off() {
        assert!(!romfs_source_on(None));
        assert!(!romfs_source_on(Some("")));
        assert!(!romfs_source_on(Some("0")));
        assert!(romfs_source_on(Some("1")));
        assert!(romfs_source_on(Some("yes")));
    }

    #[test]
    fn superxci_auto_detect_respects_explicit_dlc_list() {
        let d = dir("superxci-list");
        let list_file = d.join("dlc.list");
        assert!(super::should_auto_detect_embedded_dlc(false, &list_file));
        assert!(!super::should_auto_detect_embedded_dlc(true, &list_file));
        std::fs::write(&list_file, "# empty\n").unwrap();
        assert!(!super::should_auto_detect_embedded_dlc(false, &list_file));
        std::fs::remove_dir_all(&d).ok();
    }
}

/// DLC at stage 1 (`nsp_dlc=` in the config): the containers attached are paired with the game by title id and become `games/<title id>/aoc/<index>.img`, the folder the host's
/// add-on content service reads; a file of another game stops the stage by name; a DLC taken off the list goes. Synthetic containers (`hc_vfs::testgen`, test keys). One test
/// function: DirectArchive reads the Documents root from the process's environment.
#[cfg(all(test, feature = "nsp"))]
mod dlc_tests {
    use super::stage_dlc;
    use hc_vfs::testgen as g;
    use ibuilder_pipeline::ctx::Ctx;
    use ibuilder_pipeline::log::{Log, MemLog};
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    fn files(tag: &str) -> Vec<(&'static str, Vec<u8>)> {
        vec![
            ("contents.dat", g::pattern(5, 4000)),
            ("version.txt", tag.as_bytes().to_vec()),
        ]
    }

    fn dlc_nsp(path: &Path, keys: &hc_keys::Keys, app: u64, n: u64, ticketed: bool, tag: &str) {
        let title = app + 0x1000 + n;
        let name = format!("{:032x}", title as u128);
        let (data, tik) = if ticketed {
            let mut rid = [0u8; 16];
            rid[..8].copy_from_slice(&title.to_be_bytes());
            let key = [n as u8 + 9; 16];
            (
                g::data_nca_ticketed(4, title, rid, &key, &files(tag)),
                Some((format!("{}.tik", hex(&rid)), g::ticket(keys, &key))),
            )
        } else {
            (g::data_nca(4, title, &files(tag)), None)
        };
        let meta = g::meta_nca(0x82, title, 0x10000, Some(app), &[g::content_id_of(&name)]);
        let (nca, cnmt) = (
            format!("{name}.nca"),
            format!("{:032x}.cnmt.nca", (title as u128) | 1 << 100),
        );
        let mut parts: Vec<(&str, Vec<u8>)> = vec![(&nca, data), (&cnmt, meta)];
        if let Some((n, t)) = &tik {
            parts.push((n, t.clone()));
        }
        std::fs::write(path, g::pfs0(&parts)).unwrap();
    }

    /// `stage_dlc` for `g::TITLE` with `dlc` attached, in the Documents `docs`; `direct` is DirectArchive asked.
    fn run(
        docs: &Path,
        keys: &Arc<hc_keys::Keys>,
        dlc: &[PathBuf],
        direct: bool,
    ) -> (ibuilder_pipeline::Result<()>, Arc<MemLog>) {
        let cfg = format!(
            "nsp_dlc={}\n",
            dlc.iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join("|")
        );
        let path = docs.join("gameapp.config");
        std::fs::write(&path, cfg).unwrap();
        let log = MemLog::new();
        let mut ctx = Ctx::builder(docs).log(log.clone()).build();
        ibuilder_pipeline::chain::load_config(&mut ctx, Some(&path));
        let v = ctx.view();
        let say = |l: &str| log.line(l);
        let r = stage_dlc(
            &v,
            keys,
            &docs.join("extract"),
            &docs.join("none.nsp"),
            g::TITLE,
            direct,
            &say,
        );
        (r, log)
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir)
            .map(|r| {
                r.flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    // not the `<index>.img.inputs.json` stamp each image has next to it (C-1.15)
                    .filter(|n| !n.ends_with(".inputs.json"))
                    .collect()
            })
            .unwrap_or_default();
        v.sort();
        v
    }

    #[test]
    fn dlc_attached_to_a_nsp_game_become_the_aoc_images_and_leave_with_the_list() {
        let docs = std::env::temp_dir().join(format!("ibuilder-cli-dlc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&docs);
        std::fs::create_dir_all(docs.join("games")).unwrap();
        std::fs::create_dir_all(docs.join("extract")).unwrap();
        let keys = Arc::new(hc_keys::Keys::parse(&g::keys_text_with_titlekek()).unwrap());
        let (d1, d2) = (docs.join("games/dlc1.nsp"), docs.join("games/dlc2.nsp"));
        dlc_nsp(&d1, &keys, g::TITLE, 1, false, "one");
        dlc_nsp(&d2, &keys, g::TITLE, 2, true, "two");
        let aoc = docs
            .join("games")
            .join(format!("{:016X}", g::TITLE))
            .join("aoc");

        // 1. two DLC, full images (DirectArchive not asked)
        let (r, log) = run(&docs, &keys, &[d1.clone(), d2.clone()], false);
        assert!(r.is_ok(), "{r:?}\n{}", log.text());
        assert_eq!(names(&aoc), vec!["1.img", "2.img"], "{}", log.text());
        assert_eq!(&std::fs::read(aoc.join("1.img")).unwrap()[..8], b"DMROMFS1");
        assert!(
            log.any(|l| l.contains("index 2") && l.contains("ticket")),
            "{}",
            log.text()
        );
        assert!(
            log.any(|l| l.contains("2 DLC in ") && l.contains("0 DirectArchive")),
            "{}",
            log.text()
        );

        // 2. one taken off the list: its image goes, the other stays
        let (r, log) = run(&docs, &keys, std::slice::from_ref(&d2), false);
        assert!(r.is_ok(), "{r:?}\n{}", log.text());
        assert_eq!(names(&aoc), vec!["2.img"], "{}", log.text());

        // 3. a DLC of another game is refused by name, and what was there is left alone
        let other = docs.join("games/Other Game DLC.nsp");
        dlc_nsp(&other, &keys, 0x0100_0000_0000_7000, 1, false, "x");
        let (r, log) = run(&docs, &keys, &[d2.clone(), other], false);
        let e = r
            .err()
            .unwrap_or_else(|| panic!("a DLC of another game must stop stage 1\n{}", log.text()))
            .to_string();
        assert!(
            e.contains("Other Game DLC.nsp")
                && e.contains("0100000000007000")
                && e.contains("0100000000000001"),
            "{e}"
        );
        assert_eq!(names(&aoc), vec!["2.img"]);

        // 4. DirectArchive asked and possible (the containers are under the Documents root): descriptors, mounted at once
        // SAFETY: the only test that sets this variable, and no other one of this crate's tests reads it
        unsafe { std::env::set_var("IBUILDER_DOCS_ROOT", &docs) };
        let (r, log) = run(&docs, &keys, &[d1.clone(), d2.clone()], true);
        assert!(r.is_ok(), "{r:?}\n{}", log.text());
        assert_eq!(
            names(&aoc),
            vec!["1.img", "1.img.src", "2.img", "2.img.src"],
            "{}",
            log.text()
        );
        assert_eq!(&std::fs::read(aoc.join("2.img")).unwrap()[..8], b"DMROMFS2");
        assert!(
            log.any(|l| l.contains("2 DLC in ") && l.contains("2 DirectArchive")),
            "{}",
            log.text()
        );

        // 4a. stage 0 (`ProfileStage::derive`) runs `prepare_romfs_main` while `profile.tsv` is still the previous game's
        // (rebuilding a `.nup` right after a game whose DLC are DirectArchive `DMSRC002` images): with no console keys
        // anywhere (no `keys=`, an empty environment) and those images never registered, `prepare_romfs` stops on the
        // keys but `prepare_romfs_main` leaves the previous game's `aoc/` alone and succeeds
        std::fs::write(
            docs.join("profile.tsv"),
            format!("title_id\t{:016X}\n", g::TITLE),
        )
        .unwrap();
        std::fs::write(
            docs.join("gameapp.nokeys.config"),
            format!("profile={}\n", docs.join("profile.tsv").display()),
        )
        .unwrap();
        let mut ctx_nokeys = Ctx::builder(&docs)
            .log(MemLog::new())
            .env(Arc::new(ibuilder_pipeline::env::MapEnv::with(&[])))
            .build();
        ibuilder_pipeline::chain::load_config(
            &mut ctx_nokeys,
            Some(&docs.join("gameapp.nokeys.config")),
        );
        let plain = docs.join("extract/plain.bin");
        std::fs::write(&plain, b"not an image").unwrap();
        for i in ["1.img", "2.img"] {
            assert!(
                ibuilder_shadersplit::image::image_data(&aoc.join(i)).is_none(),
                "{i} is not registered yet, or 4a would not reach the keys"
            );
        }
        let e = super::prepare_romfs(&plain, &ctx_nokeys.view())
            .expect_err("the previous game's DMSRC002 DLC images need the console keys")
            .to_string();
        assert!(e.contains("console keys"), "{e}");
        assert!(
            super::prepare_romfs_main(&plain, &ctx_nokeys.view())
                .unwrap()
                .is_none(),
            "prepare_romfs_main ignores the previous game's DLC images"
        );

        // 4b. the chain's readers (stage 3's split) read the DLC images beside the game's RomFS through the same registry: `prepare_romfs` registers the DirectArchive ones
        std::fs::write(docs.join("prod.keys"), g::keys_text_with_titlekek()).unwrap();
        std::fs::write(
            docs.join("gameapp.config"),
            format!(
                "keys={}\nprofile={}\n",
                docs.join("prod.keys").display(),
                docs.join("profile.tsv").display()
            ),
        )
        .unwrap();
        let mut ctx = Ctx::builder(&docs).log(MemLog::new()).build();
        ibuilder_pipeline::chain::load_config(&mut ctx, Some(&docs.join("gameapp.config")));
        let note = super::prepare_romfs(&plain, &ctx.view())
            .unwrap()
            .expect("the DLC images are registered");
        assert!(
            note.contains("DirectArchive DLC image")
                && note.contains("1.img")
                && note.contains("2.img"),
            "{note}"
        );
        for i in ["1.img", "2.img"] {
            assert!(
                ibuilder_shadersplit::image::image_data(&aoc.join(i)).is_some(),
                "{i} is registered for the split's readers"
            );
        }

        // 5. nothing attached any more: every DLC image and sidecar goes
        let (r, log) = run(&docs, &keys, &[], true);
        assert!(r.is_ok(), "{r:?}\n{}", log.text());
        assert!(names(&aoc).is_empty(), "{:?}", names(&aoc));
        unsafe { std::env::remove_var("IBUILDER_DOCS_ROOT") };
        let _ = std::fs::remove_dir_all(&docs);
    }
}

// ---- mods -------------------------------------------------------------------------------------------------------------------------------------------

/// `gameapp/mods.py` through `ibuilder-mods`: the enabled mods' exefs patches before stage 2, the RomFS overlay and the cheats at the boot.
#[cfg(feature = "mods")]
pub struct RustMods;

#[cfg(feature = "mods")]
fn failure(e: ibuilder_mods::ModsError) -> ModsFailure {
    ModsFailure {
        exc: e.exc_name().to_string(),
        msg: e.message().to_string(),
    }
}

/// `ibuilder_pipeline::env::Env` as the `os.environ` `apply_boot` writes to.
#[cfg(feature = "mods")]
struct EnvAdapter<'a>(&'a dyn ibuilder_pipeline::env::Env);

#[cfg(feature = "mods")]
impl ibuilder_mods::Environ for EnvAdapter<'_> {
    fn get(&self, name: &str) -> Option<String> {
        self.0.get(name)
    }
    fn set(&mut self, name: &str, value: &str) {
        self.0.set(name, value);
    }
}

#[cfg(feature = "mods")]
impl ModsHost for RustMods {
    fn plan(
        &self,
        docs: &Path,
        tid: &str,
        exe_dir: &Path,
        modules: &[String],
        log: &dyn ibuilder_pipeline::log::Log,
        quiet: bool,
    ) -> std::result::Result<Vec<(String, ModPlanEntry)>, ModsFailure> {
        let plan = ibuilder_mods::plan(docs, tid, exe_dir, modules, &mut |l| log.line(l), quiet)
            .map_err(failure)?;
        Ok(plan
            .modules
            .into_iter()
            .map(|(m, e)| {
                let labels = e.patches.iter().map(|p| p.label()).collect();
                (
                    m,
                    ModPlanEntry {
                        digest: e.digest,
                        labels,
                        token: Arc::new(e.patches),
                    },
                )
            })
            .collect())
    }

    fn apply_module(
        &self,
        docs: &Path,
        tid: &str,
        exe_dir: &Path,
        module: &str,
        entry: &ModPlanEntry,
        log: &dyn ibuilder_pipeline::log::Log,
    ) -> std::result::Result<Option<std::path::PathBuf>, ModsFailure> {
        let Some(patches) = entry.token.downcast_ref::<Vec<ibuilder_mods::Patch>>() else {
            return Err(ModsFailure {
                exc: "TypeError".into(),
                msg: "the plan entry was not made by this mods host".into(),
            });
        };
        ibuilder_mods::apply_module(docs, tid, exe_dir, module, patches, &mut |l| log.line(l))
            .map_err(failure)
    }

    fn remove_patched(&self, docs: &Path, tid: &str) {
        ibuilder_mods::remove_patched(docs, tid);
    }

    fn signature(&self, docs: &Path, tid: &str) -> std::result::Result<String, ModsFailure> {
        ibuilder_mods::exefs_signature(docs, tid).map_err(failure)
    }

    fn mark_applied(
        &self,
        docs: &Path,
        tid: &str,
        seen: Option<&str>,
        log: &dyn ibuilder_pipeline::log::Log,
    ) -> std::result::Result<(), ModsFailure> {
        ibuilder_mods::mark_applied_as(docs, tid, seen, &mut |l| log.line(l)).map_err(failure)
    }

    fn apply_boot(
        &self,
        docs: &Path,
        tid: &str,
        log: &dyn ibuilder_pipeline::log::Log,
        env: &dyn ibuilder_pipeline::env::Env,
    ) -> std::result::Result<std::collections::BTreeMap<String, String>, ModsFailure> {
        let mut adapter = EnvAdapter(env);
        ibuilder_mods::apply_boot(docs, tid, &mut |l| log.line(l), &mut adapter)
            .map(|v| v.into_iter().collect())
            .map_err(failure)
    }
}

// ---- shaders (stage 3) --------------------------------------------------------------------------------------------------------------------------------

/// `gameapp/shader_device.py` (`build`, `live_translate`, `split`) through `ibuilder-shaderbuild` / `ibuilder-shadersplit`. The pipeline's tools (`Adapters::tools`: the app's C callbacks, already
/// behind the memory / thermal gate) become `ibuilder_shader::tools::ShaderTools`; their argv carries the program name first (as `gameapp_tool_fn` always did), the build's does not.
#[cfg(feature = "shaders")]
pub mod shaders {
    use super::*;
    use ibuilder_pipeline::log::Log;
    use ibuilder_shaderbuild::live::{LiveEntry as BEntry, live_translate};
    use ibuilder_shaderbuild::tools::{FnTools, ToolRun};
    use ibuilder_shaderbuild::{BuildEnv, BuildOptions, Finisher, build};
    use std::sync::mpsc;

    pub struct RustShaders;

    /// The pipeline's `ShaderTools` closures as the build's tools
    pub fn fn_tools(t: &ShaderTools) -> FnTools {
        let wrap = |f: ToolFn, prog: &'static str| -> ibuilder_shaderbuild::tools::ToolFnS {
            Arc::new(move |argv: &[String]| {
                let mut full = Vec::with_capacity(argv.len() + 1);
                full.push(prog.to_string());
                full.extend_from_slice(argv);
                let o = f(&full);
                ToolRun {
                    rc: o.rc,
                    stdout: o.stdout,
                    stderr: o.stderr,
                }
            })
        };
        let xlate_mem = t.xlate_mem.as_ref().map(|f| {
            let f = f.clone();
            Arc::new(move |jobs: &str, codes: &[(&str, &[u8])]| {
                let o = f(jobs, codes)?;
                let items = o
                    .items
                    .into_iter()
                    .map(|(k, v)| {
                        (
                            k,
                            ibuilder_shaderbuild::tools::MemXlateItem {
                                spv: v.spv,
                                reader_spv: v.reader_spv,
                                res_json: v.res_json,
                            },
                        )
                    })
                    .collect();
                Some(ibuilder_shaderbuild::tools::MemXlateResult {
                    items,
                    stderr: o.stderr,
                    rc: o.rc,
                })
            }) as ibuilder_shaderbuild::tools::XlateMemFnS
        });
        let spirv_cross_mem = t.spirv_cross_mem.as_ref().map(|f| {
            let f = f.clone();
            Arc::new(move |spv: &[u8], argv: &[String]| {
                let mut full = Vec::with_capacity(argv.len() + 1);
                full.push("spirv-cross".to_string());
                full.extend_from_slice(argv);
                let o = f(spv, &full)?;
                Some(ToolRun {
                    rc: o.rc,
                    stdout: o.stdout,
                    stderr: o.stderr,
                })
            }) as ibuilder_shaderbuild::tools::SpvcMemFnS
        });
        FnTools::new(
            wrap(t.xlate.clone(), "dmsh_xlate"),
            wrap(t.spirv_cross.clone(), "spirv-cross"),
        )
        .with_mem(xlate_mem, spirv_cross_mem)
    }

    /// The engine's native tools as pipeline `ShaderTools` (Mac / CLI runs; the app passes callbacks): `xlate` and `spirv-cross` binaries as child processes. argv: program name first, ignored.
    #[cfg(feature = "shader-host-tools")]
    pub fn process_tools(xlate_bin: &Path, spirv_cross_bin: &Path) -> ShaderTools {
        use ibuilder_shaderbuild::tools::ShaderTools as BuildTools; // the trait whose `xlate` / `spirv_cross` the process tools implement
        let p = Arc::new(ibuilder_shaderbuild::tools::ProcessTools::new(
            xlate_bin,
            spirv_cross_bin,
        ));
        let (a, b) = (p.clone(), p);
        let conv = |r: ToolRun| ToolOutput {
            rc: r.rc,
            stdout: r.stdout,
            stderr: r.stderr,
        };
        ShaderTools {
            xlate: Arc::new(move |argv: &[String]| conv(a.xlate(&argv[1..]))),
            spirv_cross: Arc::new(move |argv: &[String]| conv(b.spirv_cross(&argv[1..]))),
            glslang: None, // layer_tools: the Mac's glslangValidator ($GLSLANG or on PATH)
            xlate_mem: None,
            spirv_cross_mem: None,
        }
    }

    /// The per-shader finisher for a profile folder: `ibuilder_shader::finish` (feature `shader-finish`), else the build refuses (never a stand-in: its files are not a library)
    pub fn make_finisher(
        profile_dir: &Path,
        game_id: &str,
        chain: &str,
        pulling: bool,
    ) -> std::result::Result<Box<dyn Finisher>, String> {
        #[cfg(feature = "shader-finish")]
        {
            let dir = ibuilder_shaderbuild::game::game_dir(profile_dir, game_id);
            Ok(Box::new(
                ibuilder_shaderbuild::finish_adapter::RustFinisher::load(
                    &dir, game_id, chain, pulling,
                )?
                .with_lazy_variants(ibuilder_pipeline::shaderpack::lazy_variants()),
            ))
        }
        #[cfg(not(feature = "shader-finish"))]
        {
            let _ = (profile_dir, game_id, chain, pulling);
            Err("the per-shader finish (ibuilder_shader::finish) is not wired into this build (cargo feature shader-finish)".to_string())
        }
    }

    /// The Vulkan layer's AIR libraries (`ibuilder_glvk::air`, `<out>/vk/air/<key>.metallib`) beside the `.metal` source `Layer::write` wrote: the same compiler and
    /// target as stage 3's NVN libraries (iOS 18), each function under its MSL name (`vk_<key>`) with the MSL path's slots (`BindingMode::Direct`). A function the compiler
    /// refuses keeps its source only (the host's loader falls back to it); a write error loses the AIR libraries, never the layer. Returns the libraries written.
    #[cfg(feature = "glvk")]
    pub fn layer_air(
        layer: &ibuilder_glvk::Layer,
        out: &std::path::Path,
        lines: &mut Vec<String>,
    ) -> usize {
        if layer.air.is_empty() {
            return 0;
        }
        let translate = |job: &ibuilder_glvk::air::AirJob,
                         name: &str|
         -> std::result::Result<Vec<u8>, String> {
            let argbuf0_layout = job.argbuf0_layout.as_ref().map(|v| {
                v.iter()
                    .map(|s| ibuilder_air::ArgSlot {
                        name: s.name.clone(),
                        arg_id: s.arg_id,
                        n: s.n,
                    })
                    .collect()
            });
            let opts = ibuilder_air::TranslateOptions {
                platform: ibuilder_air::TargetPlatform::IOS,
                min_major: 18,
                min_minor: 0,
                entry_name: name.into(),
                binding_mode: if job.argument_buffer {
                    ibuilder_air::BindingMode::ArgumentBuffer
                } else {
                    ibuilder_air::BindingMode::Direct
                },
                expected_argbuf0_slots: job.expected_argbuf0_slots,
                argbuf0_layout,
                flip_vert_y: job.flip_vert_y,
                fixup_clipspace: job.fixup_clipspace,
                use_opname_for_user_attr: job.use_opname_for_user_attr,
                ..Default::default()
            };
            ibuilder_air::translate_spirv(&job.spv, &opts)
        };
        match layer.write_air(out, &translate) {
            Ok((n, refused)) => {
                lines.push(format!(
                    "{}: AIR for {n} of {} eligible shader(s) ({}/air/*.metallib); the rest keep their Metal source",
                    layer.api.dir(),
                    layer.air.len(),
                    layer.api.dir()
                ));
                for (k, why) in refused.iter().take(8) {
                    lines.push(format!("{}: AIR refused {k}: {why}", layer.api.dir()));
                }
                n
            }
            Err(e) => {
                lines.push(format!(
                    "[RED] {}: the AIR libraries could not be written ({e}): Metal source only",
                    layer.api.dir()
                ));
                0
            }
        }
    }

    /// The layer a game's profile names ([`LayerRequest::named`], a folder name of the pack) as ibuilder-glvk's
    #[cfg(feature = "glvk")]
    fn named_api(dir: Option<&str>) -> Option<ibuilder_glvk::Api> {
        use ibuilder_glvk::Api;
        [Api::Vk, Api::Gl]
            .into_iter()
            .find(|a| Some(a.dir()) == dir)
    }

    /// C-4.5: the profile's word reaches the layer builder: with one, `main`'s imports are not asked (this `main` has none and is no NSO at all).
    #[cfg(all(test, feature = "glvk"))]
    #[test]
    fn the_layer_the_profile_names_is_the_one_made() {
        let tmp = std::env::temp_dir().join(format!("ibuilder-named-layer-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let romfs = tmp.join("romfs");
        std::fs::create_dir_all(&romfs).unwrap();
        std::fs::write(tmp.join("main"), b"not an NSO").unwrap();
        let tools = ibuilder_pipeline::mock::mock_tools();
        let make = |named| {
            RustShaders.build_layer(
                &LayerRequest {
                    named,
                    romfs: &romfs,
                    main_nso: &tmp.join("main"),
                    dlc: &[],
                    vk_capture: None,
                    out_dir: &tmp.join("out"),
                    work: &tmp.join("work"),
                    jobs: 1,
                    tools: &tools,
                    air: false,
                },
                &ibuilder_pipeline::log::NullLog,
            )
        };
        let vk = make(Some("vk")).unwrap().unwrap();
        assert_eq!(vk.api, "vk");
        assert!(
            vk.lines.iter().any(|l| l.contains("SPIR-V")),
            "{:?}",
            vk.lines
        );
        assert_eq!(make(Some("gl")).unwrap().unwrap().api, "gl");
        let main = make(None).unwrap_err().to_string();
        assert!(!main.contains("SPIR-V"), "main is read: {main}");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// GL / Vulkan games (ibuilder-glvk): SPIRV-Cross and glslang from the pipeline's tools (program name first, as `fn_tools` passes it). glslang is the app's
    /// `gameapp_glslang` (`app/c/glslang_cli.cpp`, the `glslang` callback of `ibuilder_options`); a pipeline without one takes the Mac's `glslangValidator`
    /// (`$GLSLANG` or on PATH) with feature `shader-host-tools`, else none: an OpenGL game's shaders each fail with `ibuilder_glvk::tools::NO_GLSLANG`.
    #[cfg(feature = "glvk")]
    pub fn layer_tools(t: &ShaderTools) -> ibuilder_glvk::tools::FnLayerTools {
        use ibuilder_glvk::tools::{FnLayerTools, ToolCallback, ToolRun as LayerRun};
        let named = |f: ToolFn, prog: &'static str| -> ToolCallback {
            Arc::new(move |argv: &[String]| {
                let mut full = Vec::with_capacity(argv.len() + 1);
                full.push(prog.to_string());
                full.extend_from_slice(argv);
                let o = f(&full);
                LayerRun {
                    rc: o.rc,
                    stdout: o.stdout,
                    stderr: o.stderr,
                }
            })
        };
        let spirv_cross = named(t.spirv_cross.clone(), "spirv-cross");
        let glslang: Option<ToolCallback> = match &t.glslang {
            Some(g) => Some(named(g.clone(), "glslangValidator")),
            None => {
                #[cfg(feature = "shader-host-tools")]
                {
                    use ibuilder_glvk::LayerTools;
                    let p = ibuilder_glvk::tools::ProcessLayerTools::from_env();
                    Some(Arc::new(move |argv: &[String]| p.glslang(argv)) as ToolCallback)
                }
                #[cfg(not(feature = "shader-host-tools"))]
                {
                    None
                }
            }
        };
        FnLayerTools {
            spirv_cross,
            glslang,
        }
    }

    impl ShaderBackend for RustShaders {
        fn shader_chain(&self) -> Option<String> {
            Some(ibuilder_shaderbuild::SHADER_CHAIN.to_string())
        }
        fn air_compiler_fp(&self) -> Option<String> {
            Some(ibuilder_shaderbuild::AIR_COMPILER_FP.to_string())
        }
        fn split_version(&self) -> String {
            #[cfg(feature = "shadersplit")]
            {
                ibuilder_shadersplit::split_version()
            }
            #[cfg(not(feature = "shadersplit"))]
            {
                "-".to_string()
            }
        }

        fn split_revisions(&self) -> Option<ibuilder_pipeline::adapters::SplitRevisions> {
            #[cfg(feature = "shadersplit")]
            {
                use ibuilder_shadersplit::record::{LEGACY, READERS};
                Some(ibuilder_pipeline::adapters::SplitRevisions {
                    readers: READERS
                        .iter()
                        .map(|r| ibuilder_pipeline::adapters::SplitReader {
                            name: r.name.to_string(),
                            rev: r.rev,
                            claims: r.claims.iter().map(|c| c.to_string()).collect(),
                        })
                        .collect(),
                    legacy: LEGACY.iter().map(|(n, r)| (n.to_string(), *r)).collect(),
                })
            }
            #[cfg(not(feature = "shadersplit"))]
            {
                None
            }
        }

        fn split_probe(
            &self,
            romfs: &Path,
            dlc: &[PathBuf],
            shader_map: Option<&Path>,
        ) -> Option<String> {
            #[cfg(feature = "shadersplit")]
            {
                let dlc: Vec<&Path> = dlc.iter().map(|p| p.as_path()).collect();
                ibuilder_shadersplit::record::probe_text(romfs, &dlc, shader_map).ok()
            }
            #[cfg(not(feature = "shadersplit"))]
            {
                let _ = (romfs, dlc, shader_map);
                None
            }
        }

        fn prepare_romfs(&self, romfs: &Path, v: &View<'_>) -> Result<Option<String>> {
            super::prepare_romfs(romfs, v)
        }

        fn split(&self, req: &SplitRequest<'_>, log: &dyn Log) -> Result<SplitResult> {
            #[cfg(feature = "shadersplit")]
            {
                use ibuilder_shadersplit::{Ruzstd, SplitOptions, split};
                // a pause or cancel asked before the split starts: do not start it (C-2.5)
                if ibuilder_pipeline::stop::requested() != ibuilder_pipeline::stop::NONE {
                    return Err(PipelineError::Cancelled);
                }
                super::build_pool();
                struct Gate<'a>(&'a Arc<ibuilder_pipeline::gate::ShaderMemoryGate>);
                impl ibuilder_shadersplit::JobGate for Gate<'_> {
                    fn run(&self, f: &mut dyn FnMut()) {
                        self.0.run(f)
                    }
                }
                let dlc: Vec<&Path> = req.dlc.iter().map(|p| p.as_path()).collect();
                let sibling_roms: Vec<&Path> =
                    req.sibling_roms.iter().map(|p| p.as_path()).collect();
                let mut o = SplitOptions::single(
                    req.romfs,
                    req.main_nso,
                    req.pkg_dir,
                    req.tables_dir,
                    req.profile_dir,
                    req.game_id,
                );
                o.dlc = dlc;
                o.sibling_roms = sibling_roms;
                o.jobs = req.jobs.max(1);
                o.memo_dir = Some(req.memo_dir);
                o.glslc_capture = req.glslc_capture;
                o.glslc_play = req.glslc_play;
                o.carve = match ibuilder_pipeline::env::rust_option("IBUILDER_SHADER_CARVE")
                    .as_deref()
                    .map(|s| s.trim().to_ascii_lowercase())
                    .as_deref()
                {
                    // the app's setting, else the variable (`shaderpack::shader_carve_wanted`)
                    _ if req.carve => {
                        ibuilder_shadersplit::Carve::On(ibuilder_shadersplit::CarveLimits::default())
                    }
                    Some("0" | "off" | "no" | "false") => ibuilder_shadersplit::Carve::Off,
                    _ => ibuilder_shadersplit::Carve::Fallback(
                        ibuilder_shadersplit::CarveLimits::default(),
                    ),
                };
                // which readers the game needed, for a targeted re-split (the pipeline keeps it in pack.txt)
                let record = ibuilder_pipeline::adapters::split_record_path(req.tables_dir);
                o.record = Some(&record);
                // Oodle / LZ5: the built-in decoder (oozextract + LZ5, no game binary, no certificate) first, then the
                // game's own when the pipeline opened it (`req.oodle`) for a block the built-in one could not read.
                // IBUILDER_BUILTIN_OODLE=0 turns the built-in one off (the game's decoder alone, as before).
                struct Layered<'a> {
                    builtin: Option<&'a ibuilder_shadersplit::BuiltinOodle>,
                    game: Option<ibuilder_pipeline::adapters::OodleDecodeFn>,
                }
                impl ibuilder_shadersplit::OodleDecoder for Layered<'_> {
                    fn decode(
                        &self,
                        comp: &[u8],
                        raw_len: usize,
                        legacy_lzna: bool,
                    ) -> std::result::Result<Vec<u8>, String> {
                        let first = match self.builtin {
                            Some(b) => match b.decode(comp, raw_len, legacy_lzna) {
                                Ok(v) => return Ok(v),
                                Err(e) => Some(e),
                            },
                            None => None,
                        };
                        match (&self.game, first) {
                            (Some(g), _) => g(comp, raw_len, legacy_lzna),
                            (None, Some(e)) => Err(e),
                            (None, None) => Err("no Oodle decoder".into()),
                        }
                    }
                    fn try_decode(
                        &self,
                        comp: &[u8],
                        raw_len: usize,
                        legacy_lzna: bool,
                    ) -> Option<Vec<u8>> {
                        self.builtin
                            .and_then(|b| b.try_decode(comp, raw_len, legacy_lzna))
                            .or_else(|| {
                                self.game
                                    .as_ref()
                                    .and_then(|g| g(comp, raw_len, legacy_lzna).ok())
                            })
                    }
                    fn memo_tag(&self) -> &'static str {
                        match (self.builtin.is_some(), self.game.is_some()) {
                            (true, true) => "builtin+game",
                            (true, false) => "builtin",
                            (false, true) => "game",
                            (false, false) => "none",
                        }
                    }
                    fn misses(&self) -> usize {
                        if self.game.is_some() {
                            0
                        } else {
                            self.builtin.map_or(0, |b| b.misses())
                        }
                    }
                }
                let builtin_on = !matches!(
                    ibuilder_pipeline::env::rust_option("IBUILDER_BUILTIN_OODLE")
                        .as_deref()
                        .map(|s| s.trim().to_ascii_lowercase())
                        .as_deref(),
                    Some("0" | "off" | "no" | "false")
                );
                let builtin = ibuilder_shadersplit::BuiltinOodle::new();
                let layered = Layered {
                    builtin: builtin_on.then_some(&builtin),
                    game: req.oodle.clone(),
                };
                if layered.builtin.is_some() || layered.game.is_some() {
                    o.oodle = Some(&layered as &dyn ibuilder_shadersplit::OodleDecoder);
                }
                let l = |s: &str| log.line(s);
                let st = split(&o, &Ruzstd, &Gate(req.gate), &l)
                    .map_err(|e| PipelineError::failed(e.to_string()))?;
                // a reader that went on past a block the built-in decoder could not read: let the pipeline retry with
                // the game's decoder (its Oodle fallback) rather than ship fewer shaders
                if req.oodle.is_none() && builtin.misses() > 0 {
                    return Err(PipelineError::failed(format!(
                        "built-in Oodle decoder could not read {} block(s); the game's own Oodle decoder is needed",
                        builtin.misses()
                    )));
                }
                if builtin.hits() > 0 {
                    log.line(&format!(
                        "Oodle/LZ5: {} block(s) decoded by the built-in decoder{}",
                        builtin.hits(),
                        if builtin.misses() > 0 {
                            format!(", {} by the game's own", builtin.misses())
                        } else {
                            String::new()
                        }
                    ));
                }
                Ok(SplitResult {
                    shaders: st.shaders,
                    jobs_reused: st.jobs_reused,
                    jobs_ran: st.jobs_ran,
                })
            }
            #[cfg(not(feature = "shadersplit"))]
            {
                let _ = (req, log);
                Err(PipelineError::failed(
                    "the shader split (ibuilder-shadersplit) is not wired into this build (cargo feature shadersplit)",
                ))
            }
        }

        fn build(&self, req: &BuildRequest<'_>, progress: &mut dyn FnMut(&str)) -> Result<PathBuf> {
            super::build_pool();
            let finisher = make_finisher(req.profile_dir, req.game_id, req.chain, req.pulling)
                .map_err(PipelineError::failed)?;
            let tools = fn_tools(req.tools);
            let mut o = BuildOptions::new(
                req.pkg_dir,
                req.profile_dir,
                req.game_id,
                req.out_dir,
                req.chain,
                req.cas,
            );
            o.jobs = req.jobs.max(1);
            o.tables = req.tables;
            o.pulling = req.pulling;
            o.air_emit = req.air_emit; // stage 3's choice (`shaderpack::air_emit_wanted`), recorded in pack.txt from the same value
            // the build logs from its worker threads; `progress` is the caller's (not `Send`), so the lines travel to this thread
            let (tx, rx) = mpsc::channel::<String>();
            let report = std::thread::scope(|s| {
                let h = s.spawn(move || {
                    ibuilder_pipeline::sys::qos::lower_worker_qos(); // the build's own thread (never the caller's): the workers it starts follow
                    let log = move |l: &str| {
                        let _ = tx.send(l.to_string());
                    };
                    build(
                        &o,
                        &BuildEnv {
                            tools: &tools,
                            finisher: &*finisher,
                            log: &log,
                            cancel: None,
                        },
                    )
                });
                for line in rx {
                    progress(&line);
                }
                h.join()
            });
            match report {
                Ok(Ok(r)) => Ok(r.image),
                Ok(Err(e)) => Err(PipelineError::failed(e)),
                Err(_) => Err(PipelineError::failed("the shader build thread panicked")),
            }
        }

        fn live_translate(&self, req: &LiveRequest<'_>, log: &dyn Log) -> Result<LiveResult> {
            let entries: Vec<BEntry> = req
                .entries
                .iter()
                .map(|e| BEntry {
                    key: e.key.clone(),
                    ctl: e.ctl.clone(),
                    code: e.code.clone(),
                })
                .collect();
            let tools = fn_tools(req.tools);
            let chain = req.chain.to_string();
            let make = move |prof: &Path, gid: &str| make_finisher(prof, gid, &chain, false);
            let l = |s: &str| log.line(s);
            let r = live_translate(
                &entries,
                req.pack,
                req.derived,
                req.game_id,
                req.work,
                req.chain,
                &tools,
                &make,
                &l,
                req.cas,
                req.air_emit,
            )
            .map_err(PipelineError::failed)?;
            Ok(LiveResult {
                ok: r.ok,
                bad: r.bad,
                files: r.files,
            })
        }

        // ---- GL / Vulkan games (ibuilder-glvk): their GLSL / SPIR-V -> the host layer's table + MSL; see ibuilder_pipeline::layers ----
        fn layer_version(&self) -> String {
            #[cfg(feature = "glvk")]
            {
                ibuilder_glvk::layer_version()
            }
            #[cfg(not(feature = "glvk"))]
            {
                "-".to_string()
            }
        }

        fn build_layer(
            &self,
            req: &LayerRequest<'_>,
            log: &dyn Log,
        ) -> Result<Option<LayerResult>> {
            #[cfg(feature = "glvk")]
            {
                super::build_pool();
                let tools = layer_tools(req.tools);
                let r = ibuilder_glvk::game::build_for_game_as(
                    named_api(req.named),
                    req.romfs,
                    req.main_nso,
                    req.dlc,
                    req.vk_capture,
                    &tools,
                    req.work,
                    req.jobs.max(1),
                );
                match r {
                    Ok(None) => Ok(None),
                    Ok(Some(layer)) => {
                        layer.write(req.out_dir).map_err(|e| {
                            PipelineError::failed(format!("{}: {e}", req.out_dir.display()))
                        })?;
                        let mut lines = layer.log.clone();
                        let air = if req.air {
                            layer_air(&layer, req.out_dir, &mut lines)
                        } else {
                            0
                        };
                        Ok(Some(LayerResult {
                            api: layer.api.dir().to_string(),
                            shaders: layer.shaders,
                            lines,
                            air,
                        }))
                    }
                    Err(e) => {
                        log.line(&format!("glvk: {e}"));
                        Err(PipelineError::failed(e.0))
                    }
                }
            }
            #[cfg(not(feature = "glvk"))]
            {
                let _ = (req, log);
                Ok(None)
            }
        }

        fn build_gl(
            &self,
            req: &LayerRequest<'_>,
            roots: &[PathBuf],
            log: &dyn Log,
        ) -> Result<Option<LayerResult>> {
            #[cfg(feature = "glvk")]
            {
                super::build_pool();
                let tools = layer_tools(req.tools);
                std::fs::create_dir_all(req.work)
                    .map_err(|e| PipelineError::failed(format!("{}: {e}", req.work.display())))?;
                match ibuilder_glvk::gl::build(roots, &tools, req.work, req.jobs.max(1), false) {
                    Ok(layer) => {
                        layer.write(req.out_dir).map_err(|e| {
                            PipelineError::failed(format!("{}: {e}", req.out_dir.display()))
                        })?;
                        let mut lines = layer.log.clone();
                        let air = if req.air {
                            layer_air(&layer, req.out_dir, &mut lines)
                        } else {
                            0
                        };
                        Ok(Some(LayerResult {
                            api: layer.api.dir().to_string(),
                            shaders: layer.shaders,
                            lines,
                            air,
                        }))
                    }
                    Err(e) => {
                        log.line(&format!("glvk: {e}"));
                        Err(PipelineError::failed(e.0))
                    }
                }
            }
            #[cfg(not(feature = "glvk"))]
            {
                let _ = (req, roots, log);
                Ok(None)
            }
        }
    }
}

/// Inspects an unpacked dump or KaiDump folder (`base/`, `updates/<ver>/`, `dlc/`, flat `exefs/`+`romfs/`,
/// or `game_switch1/`+`game_switch2/`) without unpacking any files.
/// Returns `key=value` lines: `title_id`, `updates` (comma-separated decimal versions), `dlc_count`, `kaidump` (`0`|`1`).
#[cfg(feature = "nsp")]
pub fn inspect_dump(folder: &Path) -> std::result::Result<String, String> {
    let layout = hc_vfs::dump::scan(folder).map_err(|e| e.to_string())?;
    let updates: Vec<String> = layout.updates.keys().map(|v| v.to_string()).collect();
    Ok(format!(
        "title_id={:016X}\nupdates={}\ndlc_count={}\nkaidump={}\n",
        layout.title_id,
        updates.join(","),
        layout.dlc.len(),
        if layout.kaidump_programs.len() > 1 {
            1
        } else {
            0
        }
    ))
}

#[cfg(not(feature = "nsp"))]
pub fn inspect_dump(_folder: &Path) -> std::result::Result<String, String> {
    Err("unpacked dump reader is not in this build (nsp feature off)".into())
}

#[cfg(feature = "nsp")]
pub struct RustDump;

#[cfg(feature = "nsp")]
impl DumpReader for RustDump {
    fn extract_dump(&self, v: &View<'_>) -> Result<String> {
        use std::fs;
        use std::time::Instant;

        let dump_path = PathBuf::from(
            v.cfg
                .get_nonempty("dump")
                .ok_or_else(|| PipelineError::missing("dump is not in the config"))?,
        );
        if !dump_path.is_dir() {
            return Err(PipelineError::missing(format!(
                "dump {}: not a directory",
                dump_path.display()
            )));
        }
        let extract_out = v
            .cfg
            .get_nonempty("extract_out")
            .map(PathBuf::from)
            .unwrap_or_else(|| v.docs.extract());
        let version: Option<u32> = match v.cfg.get_nonempty("dump_version") {
            None => None,
            Some(s) => Some(s.trim().parse::<u32>().map_err(|_| {
                PipelineError::failed(format!("dump_version {s}: expected a decimal version"))
            })?),
        };
        if v.cancelled() {
            return Err(PipelineError::Cancelled);
        }

        let t0 = Instant::now();
        let layout = hc_vfs::dump::scan(&dump_path)
            .map_err(|e| PipelineError::failed(format!("dump {}: {e}", dump_path.display())))?;
        let (ver, mut version_dir, mut pid) = layout
            .select_version(version)
            .map_err(|e| PipelineError::failed(format!("dump {}: {e}", dump_path.display())))?;
        // R10-6: for a Switch 2 Edition KaiDump, select the requested program (or the highest index
        // by default, matching upstream build_ipa_from_nsp.py / ibuilder-nup) when building base.
        let mut selected_kaidump_idx: u16 = 0;
        if layout.kaidump_programs.len() > 1 && ver == 0 {
            let req_prog: Option<u16> = match v.cfg.get_nonempty("nup_program") {
                None => None,
                Some(s) => Some(s.trim().parse::<u16>().map_err(|_| {
                    PipelineError::failed(format!(
                        "nup_program {s}: expected a non-negative integer program index"
                    ))
                })?),
            };
            let chosen = match req_prog {
                Some(idx) => {
                    if !layout.kaidump_programs.contains_key(&idx) {
                        return Err(PipelineError::failed(format!(
                            "dump {}: KaiDump has no program {idx}",
                            dump_path.display()
                        )));
                    }
                    idx
                }
                None => *layout.kaidump_programs.keys().next_back().unwrap_or(&0),
            };
            if let Some(dir) = layout.kaidump_programs.get(&chosen) {
                selected_kaidump_idx = chosen;
                version_dir = dir.as_path();
                pid = hc_vfs::dump::read_npdm_program_id(&dir.join("exefs").join("main.npdm"))
                    .map_err(|e| {
                        PipelineError::failed(format!("dump KaiDump p{chosen} npdm: {e}"))
                    })?;
            }
        }
        // R10-7: use the selected version/program's pid (e.g. Ounce 0x04... or KaiDump p1) for identity and staging.
        let tid = format!("{pid:016X}");
        v.log.line(&format!(
            "dump: {} (title {tid}, version {ver}, {} update(s), {} DLC)",
            dump_path.display(),
            layout.updates.len(),
            layout.dlc.len()
        ));

        fs::create_dir_all(&extract_out)
            .map_err(|e| PipelineError::io(format!("mkdir {}", extract_out.display()), e))?;

        // 1. ExeFS
        let exefs_out = extract_out.join("ExeFS");
        if exefs_out.exists() {
            let _ = fs::remove_dir_all(&exefs_out);
        }
        fs::create_dir_all(&exefs_out)
            .map_err(|e| PipelineError::io(format!("mkdir {}", exefs_out.display()), e))?;
        let exefs_files = hc_vfs::dump::DumpLayout::exefs_files(version_dir)
            .map_err(|e| PipelineError::failed(format!("dump exefs: {e}")))?;
        for src in &exefs_files {
            if v.cancelled() {
                return Err(PipelineError::Cancelled);
            }
            let Some(name) = src.file_name() else {
                continue;
            };
            let dst = exefs_out.join(name);
            fs::copy(src, &dst)
                .map_err(|e| PipelineError::io(format!("copy {}", src.display()), e))?;
        }

        // 2. Control metadata (control.nacp, icon.jpg) — version dir first, base fallback
        let mut ctrl = hc_vfs::dump::control_sources(version_dir, Some(pid));
        if (ctrl.nacp.is_none() || ctrl.icon.is_none())
            && let Some(base) = layout.base.as_deref()
            && base != version_dir
        {
            let base_ctrl = hc_vfs::dump::control_sources(base, Some(pid));
            if ctrl.nacp.is_none() {
                ctrl.nacp = base_ctrl.nacp;
            }
            if ctrl.icon.is_none() {
                ctrl.icon = base_ctrl.icon;
            }
        }
        // a missing one is removed, not left from the game built before (pack_dump.py copy_control: "clearing stale outputs")
        for (src, name) in [(&ctrl.nacp, "control.nacp"), (&ctrl.icon, "icon.jpg")] {
            let dst = extract_out.join(name);
            match src {
                Some(src) => {
                    if let Err(e) = fs::copy(src, &dst) {
                        let _ = fs::remove_file(&dst);
                        v.log.line(&format!("dump: {name} not copied ({e})"));
                    }
                }
                None => {
                    let _ = fs::remove_file(&dst);
                }
            }
        }

        // 3. Layered RomFS -> DMROMFS1 image
        let own_romfs = version_dir.join("romfs");
        let under_romfs = if ver != 0 {
            layout
                .base
                .as_deref()
                .map(|b| b.join("romfs"))
                .filter(|p| p.is_dir())
        } else {
            None
        };
        let empty = Path::new("");
        let layered =
            hc_vfs::dump::layered_romfs_files(under_romfs.as_deref().unwrap_or(empty), &own_romfs)
                .map_err(|e| PipelineError::failed(format!("dump romfs: {e}")))?;
        let romfs_out = extract_out.join("RomFS.img");
        let mut stamps = DumpStamps::open(&dump_path, v.docs.game_dir(&tid));
        let (bytes, packed) = stamps.pack("romfs", &layered, &romfs_out, &|| v.cancelled())?;
        v.log.line(&format!(
            "dump: {} {} RomFS files ({:.2} MB) into {} in {:.1}s",
            if packed {
                "packed"
            } else {
                "nothing changed since the last build, kept"
            },
            layered.len(),
            bytes as f64 / 1_048_576.0,
            romfs_out.display(),
            t0.elapsed().as_secs_f64()
        ));

        // 4. Optional KaiDump sibling programs (`romfs_programs/<idx>.img`)
        let progs_dir = extract_out.join("romfs_programs");
        if layout.kaidump_programs.len() > 1 {
            fs::create_dir_all(&progs_dir)
                .map_err(|e| PipelineError::io(format!("mkdir {}", progs_dir.display()), e))?;
            for (&idx, prog_dir) in &layout.kaidump_programs {
                if idx == selected_kaidump_idx {
                    continue;
                }
                let sib_files =
                    hc_vfs::dump::layered_romfs_files(empty, &prog_dir.join("romfs"))
                        .map_err(|e| PipelineError::failed(format!("dump sibling {idx}: {e}")))?;
                let sib_img = progs_dir.join(format!("{idx}.img"));
                stamps.pack(&format!("program {idx}"), &sib_files, &sib_img, &|| {
                    v.cancelled()
                })?;
            }
            // the images of programs this dump no longer has are removed (pack_dump.py pack_version keeps only the wanted ones)
            let want: std::collections::BTreeSet<String> = layout
                .kaidump_programs
                .keys()
                .filter(|&&i| i != selected_kaidump_idx)
                .map(|i| format!("{i}.img"))
                .collect();
            prune_stale_images(&progs_dir, &want);
        } else if progs_dir.is_dir() {
            let _ = fs::remove_dir_all(&progs_dir);
        }

        // 5. Optional DLC (`Documents/games/<TID>/aoc/<tid - aoc_base_id>.img`)
        let aoc_dir = v.docs.game_dir(&tid).join("aoc");
        let mut want = std::collections::BTreeSet::new();
        if !layout.dlc.is_empty() {
            fs::create_dir_all(&aoc_dir)
                .map_err(|e| PipelineError::io(format!("mkdir {}", aoc_dir.display()), e))?;
            for (&dlc_tid, dlc_romfs) in &layout.dlc {
                let idx = dlc_tid.wrapping_sub(layout.aoc_base_id);
                let fname = format!("{idx}.img");
                want.insert(fname.clone());
                let dlc_files = hc_vfs::dump::layered_romfs_files(empty, dlc_romfs)
                    .map_err(|e| PipelineError::failed(format!("dump dlc {dlc_tid:016X}: {e}")))?;
                let dst = aoc_dir.join(&fname);
                stamps.pack(&format!("dlc {idx}"), &dlc_files, &dst, &|| v.cancelled())?;
                v.log.line(&format!(
                    "dump: packed DLC {dlc_tid:016X} -> {} ({} files)",
                    dst.display(),
                    dlc_files.len()
                ));
            }
        }

        // 6. DLC attached on the game's page (`nsp_dlc`, .nsp/.xci containers) and a pre-extracted `aoc_dir`, as for a `.nup` (R9-M25).
        // R10-8: pass layout.owner_id (NACP SaveDataOwnerId) so DLC ownership matches even when pid != owner_id.
        // R10-9: stage external sources BEFORE pruning so a failed key load or aoc_dir error never wipes existing images.
        let say = |l: &str| v.log.line(l);
        let has_attached_dlc = !v.cfg.nsp_dlc().is_empty();
        #[cfg(feature = "nup")]
        if has_attached_dlc {
            match load_prod_keys(v) {
                Ok((_, keys)) => stage_nup_attached_dlc(
                    v,
                    &keys,
                    &extract_out,
                    layout.owner_id,
                    &tid,
                    !layout.dlc.is_empty(),
                    romfs_source_asked(v),
                    &say,
                )?,
                Err(e) => say(&format!(
                    "dlc: {} attached DLC file(s) skipped: reading them needs prod.keys ({e})",
                    v.cfg.nsp_dlc().len()
                )),
            }
        }
        if let Some(aoc_src) = v.cfg.get_nonempty("aoc_dir") {
            let staged = stage_aoc_dir(Path::new(aoc_src), &aoc_dir, &say)?;
            want.extend(staged);
        }
        if !has_attached_dlc {
            let gone = prune_stale_images(&aoc_dir, &want);
            if gone > 0 {
                v.log.line(&format!(
                    "dump: {gone} DLC image(s) no longer in the dump removed from {}",
                    aoc_dir.display()
                ));
            }
        }

        Ok(tid)
    }
}

/// Remove the `<n>.img` files of `dir` (and their `<n>.img.inputs.json` / `<n>.img.src` sidecars) whose image is not in `want`; returns how many images went.
/// A missing `dir` is nothing to prune.
#[cfg(feature = "nsp")]
fn prune_stale_images(dir: &Path, want: &std::collections::BTreeSet<String>) -> usize {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut gone = 0;
    for entry in rd.flatten() {
        let p = entry.path();
        let Some(n) = p.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let img = [".img.inputs.json", ".img.src"]
            .iter()
            .find_map(|sfx| n.strip_suffix(sfx).map(|b| format!("{b}.img")))
            .unwrap_or_else(|| n.to_string());
        if img.ends_with(".img")
            && p.is_file()
            && !want.contains(&img)
            && std::fs::remove_file(&p).is_ok()
            && n == img
        {
            gone += 1;
        }
    }
    gone
}

/// Which files of a dump folder each image of the game was packed from (`games/<TID>/dump_images.tsv`: image name, digest of the files, the image's size and time), so a rebuild
/// does not read and write a whole game again when neither the dump nor the image changed. Kept with the game: `extract/` holds one game at a time.
#[cfg(feature = "nsp")]
struct DumpStamps {
    dump: PathBuf,
    file: PathBuf,
    rows: std::collections::BTreeMap<String, String>,
}

#[cfg(feature = "nsp")]
impl DumpStamps {
    /// Changed when `pack_layered_romfs_image` writes another image from the same files.
    const PACKER: &'static str = "1";

    fn open(dump: &Path, game_dir: PathBuf) -> DumpStamps {
        let file = game_dir.join("dump_images.tsv");
        let rows = std::fs::read_to_string(&file)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.split_once('\t'))
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        DumpStamps {
            dump: dump.to_path_buf(),
            file,
            rows,
        }
    }

    fn size_and_time(p: &Path) -> Option<String> {
        let m = std::fs::metadata(p).ok()?;
        let t = m
            .modified()
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?;
        Some(format!("{}\t{}", m.len(), t.as_nanos()))
    }

    /// Paths from the dump folder on: the app's container moves with every update of the app.
    fn digest(&self, files: &[hc_vfs::dump::LayeredFile]) -> Option<String> {
        use sha2::{Digest, Sha256};
        let mut h = Sha256::new();
        h.update(Self::PACKER);
        for f in files {
            let from = f.host_path.strip_prefix(&self.dump).unwrap_or(&f.host_path);
            h.update(format!(
                "\n{}\t{}\t{}",
                f.rel_path,
                from.display(),
                Self::size_and_time(&f.host_path)?
            ));
        }
        Some(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
    }

    /// `pack_layered_romfs_image`, unless `out` is the image it made from the same files: the image's size, and whether it was written.
    fn pack(
        &mut self,
        name: &str,
        files: &[hc_vfs::dump::LayeredFile],
        out: &Path,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(u64, bool)> {
        let digest = self.digest(files);
        let row = |out: &Path| {
            Some(format!(
                "{}\t{}",
                digest.as_ref()?,
                Self::size_and_time(out)?
            ))
        };
        if let Some(r) = row(out)
            && self.rows.get(name) == Some(&r)
        {
            let size = std::fs::metadata(out).map(|m| m.len()).unwrap_or(0);
            return Ok((size, false));
        }
        let size = pack_layered_romfs_image(files, out, cancelled)?;
        match row(out) {
            Some(r) => self.rows.insert(name.to_string(), r),
            None => self.rows.remove(name),
        };
        let text: String = self
            .rows
            .iter()
            .map(|(k, v)| format!("{k}\t{v}\n"))
            .collect();
        // only saves time: without it the next build packs again
        if let Some(dir) = self.file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = ibuilder_pipeline::util::write_atomic(&self.file, text.as_bytes());
        Ok((size, true))
    }
}

/// Packs a sorted list of `hc_vfs::dump::LayeredFile` into a `DMROMFS1` image (`ibuilder_nup::romfs`),
/// streaming file bytes in 64 KiB chunks and writing atomically via `<out>.part` + rename.
#[cfg(feature = "nsp")]
fn pack_layered_romfs_image(
    files: &[hc_vfs::dump::LayeredFile],
    out: &Path,
    cancelled: &dyn Fn() -> bool,
) -> Result<u64> {
    use ibuilder_nup::romfs::{Entry, HEAD_SIZE, layout};
    use std::collections::BTreeMap;
    use std::fs::{self, File};
    use std::io::{Read, Seek, SeekFrom, Write};

    enum Node<'a> {
        Dir(BTreeMap<Vec<u8>, Node<'a>>),
        File(&'a Path, u64),
    }

    let mut root = BTreeMap::<Vec<u8>, Node<'_>>::new();
    for f in files {
        let meta = fs::metadata(&f.host_path)
            .map_err(|e| PipelineError::io(format!("stat {}", f.host_path.display()), e))?;
        let parts: Vec<&str> = f.rel_path.split('/').filter(|s| !s.is_empty()).collect();
        if parts.is_empty() {
            continue;
        }
        let mut cur = &mut root;
        for dir in &parts[..parts.len() - 1] {
            let key = dir.as_bytes().to_vec();
            if !matches!(cur.get(&key), Some(Node::Dir(_))) {
                cur.insert(key.clone(), Node::Dir(BTreeMap::new()));
            }
            let Some(Node::Dir(map)) = cur.get_mut(&key) else {
                unreachable!()
            };
            cur = map;
        }
        cur.insert(
            parts[parts.len() - 1].as_bytes().to_vec(),
            Node::File(&f.host_path, meta.len()),
        );
    }

    // Breadth-first flattening matching `romfs_image.py` / `ibuilder_nup::romfs::entries`
    enum QueueItem<'a> {
        Dir(&'a BTreeMap<Vec<u8>, Node<'a>>),
        File(&'a Path, u64),
    }

    let mut ents: Vec<Entry> = vec![Entry {
        name: Vec::new(),
        node: 0,
        is_dir: true,
        a: 0,
        b: 0,
    }];
    let mut items: Vec<QueueItem<'_>> = vec![QueueItem::Dir(&root)];
    let mut i = 0;
    while i < ents.len() {
        if let QueueItem::Dir(map) = items[i] {
            ents[i].a = ents.len() as u64;
            ents[i].b = map.len() as u64;
            for (name, node) in map {
                match node {
                    Node::Dir(sub) => {
                        ents.push(Entry {
                            name: name.clone(),
                            node: 0,
                            is_dir: true,
                            a: 0,
                            b: 0,
                        });
                        items.push(QueueItem::Dir(sub));
                    }
                    Node::File(path, size) => {
                        ents.push(Entry {
                            name: name.clone(),
                            node: 0,
                            is_dir: false,
                            a: 0,
                            b: *size,
                        });
                        items.push(QueueItem::File(path, *size));
                    }
                }
            }
        }
        i += 1;
    }

    // Assign file offsets
    let mut off = HEAD_SIZE as u64;
    for e in &mut ents {
        if !e.is_dir {
            e.a = off;
            off = off
                .checked_add(e.b)
                .ok_or_else(|| PipelineError::failed("dump RomFS image exceeds u64 byte offset"))?;
        }
    }
    let (head, idx) =
        layout(&ents, off).map_err(|e| PipelineError::failed(format!("dump RomFS layout: {e}")))?;

    if let Some(parent) = out.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| PipelineError::io(format!("mkdir {}", parent.display()), e))?;
    }
    let part = PathBuf::from(format!("{}.part", out.display()));
    let write_res: Result<u64> = (|| {
        let mut dst = File::create(&part)
            .map_err(|e| PipelineError::io(format!("create {}", part.display()), e))?;
        dst.write_all(&[0u8; HEAD_SIZE])
            .map_err(|e| PipelineError::io("write RomFS header placeholder", e))?;

        let mut buf = vec![0u8; 64 * 1024];
        for (e, item) in ents.iter().zip(items.iter()) {
            if cancelled() {
                return Err(PipelineError::Cancelled);
            }
            if let QueueItem::File(src_path, expected) = item {
                let mut src = File::open(src_path)
                    .map_err(|e| PipelineError::io(format!("open {}", src_path.display()), e))?;
                let mut copied = 0u64;
                loop {
                    if cancelled() {
                        return Err(PipelineError::Cancelled);
                    }
                    let n = src.read(&mut buf).map_err(|e| {
                        PipelineError::io(format!("read {}", src_path.display()), e)
                    })?;
                    if n == 0 {
                        break;
                    }
                    dst.write_all(&buf[..n])
                        .map_err(|e| PipelineError::io("write RomFS payload", e))?;
                    copied += n as u64;
                }
                if copied != *expected {
                    return Err(PipelineError::failed(format!(
                        "dump file {} changed size while packing ({copied} != {expected}, expected offset {})",
                        src_path.display(),
                        e.a
                    )));
                }
            }
        }
        dst.write_all(&idx)
            .map_err(|e| PipelineError::io("write RomFS index", e))?;
        dst.seek(SeekFrom::Start(0))
            .map_err(|e| PipelineError::io("seek RomFS header", e))?;
        dst.write_all(&head)
            .map_err(|e| PipelineError::io("write RomFS header", e))?;
        dst.sync_all()
            .map_err(|e| PipelineError::io("fsync RomFS image", e))?;
        Ok(off + idx.len() as u64)
    })();

    match write_res {
        Ok(total) => {
            fs::rename(&part, out).map_err(|e| {
                let _ = fs::remove_file(&part);
                PipelineError::io(format!("rename {}", out.display()), e)
            })?;
            Ok(total)
        }
        Err(e) => {
            let _ = fs::remove_file(&part);
            Err(e)
        }
    }
}

#[cfg(all(test, feature = "nsp"))]
mod dump_adapter_tests {
    use super::*;
    use ibuilder_pipeline::config::Config;
    use ibuilder_pipeline::ctx::Ctx;

    fn make_npdm(title_id: u64) -> Vec<u8> {
        let mut buf = vec![0u8; 0x80 + 0x18];
        buf[0..4].copy_from_slice(b"META");
        buf[0x70..0x74].copy_from_slice(&(0x80u32).to_le_bytes());
        buf[0x74..0x78].copy_from_slice(&(0x18u32).to_le_bytes());
        buf[0x80..0x84].copy_from_slice(b"ACI0");
        buf[0x90..0x98].copy_from_slice(&title_id.to_le_bytes());
        buf
    }

    #[test]
    fn inspect_and_extract_dump_packs_layered_romfs_exefs_and_dlc() {
        let tmp =
            std::env::temp_dir().join(format!("ibuilder_dump_adapter_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let dump = tmp.join("game_dump");
        let docs = tmp.join("docs");
        let tid: u64 = 0x010015100B514000;
        let dlc_tid: u64 = tid + 0x1001;

        // base
        std::fs::create_dir_all(dump.join("base/exefs")).unwrap();
        std::fs::create_dir_all(dump.join("base/romfs/sub")).unwrap();
        std::fs::write(dump.join("base/exefs/main.npdm"), make_npdm(tid)).unwrap();
        std::fs::write(dump.join("base/exefs/main"), b"NSO0base").unwrap();
        std::fs::write(dump.join("base/romfs/a.txt"), b"base-a").unwrap();
        std::fs::write(dump.join("base/romfs/sub/keep.txt"), b"keep").unwrap();

        // update 65536 overrides a.txt and main
        std::fs::create_dir_all(dump.join("updates/65536/exefs")).unwrap();
        std::fs::create_dir_all(dump.join("updates/65536/romfs")).unwrap();
        std::fs::write(dump.join("updates/65536/exefs/main.npdm"), make_npdm(tid)).unwrap();
        std::fs::write(dump.join("updates/65536/exefs/main"), b"NSO0upd").unwrap();
        std::fs::write(dump.join("updates/65536/romfs/a.txt"), b"upd-a!").unwrap();

        // dlc
        std::fs::create_dir_all(dump.join(format!("dlc/{dlc_tid:016X}/0/romfs"))).unwrap();
        std::fs::write(
            dump.join(format!("dlc/{dlc_tid:016X}/0/romfs/pack.bin")),
            b"dlc-bytes",
        )
        .unwrap();

        let info = inspect_dump(&dump).unwrap();
        assert!(info.contains("title_id=010015100B514000\n"));
        assert!(info.contains("updates=65536\n"));
        assert!(info.contains("dlc_count=1\n"));
        assert!(info.contains("kaidump=0\n"));

        let mut ctx = Ctx::builder(&docs).build();
        ctx.cfg = Config::parse(&format!(
            "dump={}\nextract_out={}\n",
            dump.display(),
            docs.join("extract").display()
        ));
        let got_tid = RustDump.extract_dump(&ctx.view()).unwrap();
        assert_eq!(got_tid, "010015100B514000");

        // ExeFS came from update
        assert_eq!(
            std::fs::read(docs.join("extract/ExeFS/main")).unwrap(),
            b"NSO0upd"
        );
        // RomFS.img is a valid DMROMFS1 with layered files
        let romfs_img = docs.join("extract/RomFS.img");
        let idx = ibuilder_nup::romfs::read_index(&romfs_img).unwrap();
        let (_, is_dir_a, off_a, len_a) = idx
            .iter()
            .find(|(p, _, _, _)| p == "a.txt")
            .cloned()
            .expect("a.txt in RomFS.img");
        assert!(!is_dir_a);
        assert_eq!(len_a, 6);
        let raw = std::fs::read(&romfs_img).unwrap();
        assert_eq!(&raw[off_a as usize..(off_a + len_a) as usize], b"upd-a!");
        assert!(idx.iter().any(|(p, _, _, _)| p == "sub/keep.txt"));

        // DLC packed into games/<TID>/aoc/1.img
        let aoc_img = docs.join("games/010015100B514000/aoc/1.img");
        let dlc_idx = ibuilder_nup::romfs::read_index(&aoc_img).unwrap();
        assert!(dlc_idx.iter().any(|(p, _, _, _)| p == "pack.bin"));

        // built again: an image whose files did not change is kept; one written by something else, or a dump file that changed, is packed again
        let inode = |p: &Path| {
            use std::os::unix::fs::MetadataExt;
            std::fs::metadata(p).unwrap().ino()
        };
        let (rom0, aoc0) = (inode(&romfs_img), inode(&aoc_img));
        RustDump.extract_dump(&ctx.view()).unwrap();
        assert_eq!((inode(&romfs_img), inode(&aoc_img)), (rom0, aoc0));
        std::fs::write(&romfs_img, b"another game's").unwrap();
        RustDump.extract_dump(&ctx.view()).unwrap();
        assert_eq!(std::fs::read(&romfs_img).unwrap(), raw);
        std::fs::write(dump.join("updates/65536/romfs/a.txt"), b"upd-b!").unwrap();
        RustDump.extract_dump(&ctx.view()).unwrap();
        let raw = std::fs::read(&romfs_img).unwrap();
        assert_eq!(&raw[off_a as usize..(off_a + len_a) as usize], b"upd-b!");
        assert_eq!(inode(&aoc_img), aoc0);

        // stale outputs of a game built before: a dump without control data clears them, a DLC image the dump does not have goes (sidecars too), a wanted one's
        // sidecar stays
        let aoc = docs.join("games/010015100B514000/aoc");
        std::fs::write(docs.join("extract/control.nacp"), b"other game").unwrap();
        std::fs::write(docs.join("extract/icon.jpg"), b"other icon").unwrap();
        std::fs::write(aoc.join("7.img"), b"stale").unwrap();
        std::fs::write(aoc.join("7.img.inputs.json"), b"{}").unwrap();
        std::fs::write(aoc.join("1.img.inputs.json"), b"{}").unwrap();
        RustDump.extract_dump(&ctx.view()).unwrap();
        assert!(!docs.join("extract/control.nacp").exists());
        assert!(!docs.join("extract/icon.jpg").exists());
        assert!(!aoc.join("7.img").exists());
        assert!(!aoc.join("7.img.inputs.json").exists());
        assert!(aoc.join("1.img").is_file());
        assert!(aoc.join("1.img.inputs.json").is_file());

        // the DLC taken out of the dump: its image goes even though the dump now has no DLC at all
        std::fs::remove_dir_all(dump.join("dlc")).unwrap();
        RustDump.extract_dump(&ctx.view()).unwrap();
        assert!(!aoc.join("1.img").exists());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn r10_9_stage_aoc_dir_rejects_self_and_validates_images() {
        let tmp = std::env::temp_dir().join(format!("ibuilder-r10-9-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let src = tmp.join("src_aoc");
        let dst = tmp.join("dst_aoc");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("1.img"), b"DMROMFS1payload").unwrap();

        // src == dst must be refused WITHOUT deleting 1.img
        let err = super::stage_aoc_dir(&src, &src, &|_| {}).unwrap_err();
        assert!(err.to_string().contains("must be outside"), "{err}");
        assert!(src.join("1.img").is_file());

        // valid DMROMFS1 image stages cleanly
        let staged = super::stage_aoc_dir(&src, &dst, &|_| {}).unwrap();
        assert!(staged.contains("1.img"));
        assert_eq!(
            std::fs::read(dst.join("1.img")).unwrap(),
            b"DMROMFS1payload"
        );

        // DMROMFS2 (DirectArchive) image is rejected with guidance to attach the original container (C2-G-2.13)
        std::fs::write(src.join("2.img"), b"DMROMFS2payload").unwrap();
        let err = super::stage_aoc_dir(&src, &dst, &|_| {}).unwrap_err();
        assert!(
            err.to_string().contains("joins le fichier d'origine"),
            "{err}"
        );

        // invalid magic is rejected
        std::fs::write(src.join("2.img"), b"NOTVALID").unwrap();
        let err = super::stage_aoc_dir(&src, &dst, &|_| {}).unwrap_err();
        assert!(err.to_string().contains("DMROMFS1"), "{err}");
        let _ = std::fs::remove_file(src.join("2.img"));

        // invalid filename (leading zero) is rejected
        std::fs::write(src.join("01.img"), b"DMROMFS1payload").unwrap();
        let err = super::stage_aoc_dir(&src, &dst, &|_| {}).unwrap_err();
        assert!(err.to_string().contains("invalid DLC image name"), "{err}");

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
