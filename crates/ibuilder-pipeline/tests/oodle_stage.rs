use ibuilder_pipeline::adapters::*;
use ibuilder_pipeline::chain::run_chain;
use ibuilder_pipeline::config::Config;
use ibuilder_pipeline::ctx::{Ctx, View};
use ibuilder_pipeline::error::{PipelineError, Result};
use ibuilder_pipeline::log::Log;
use ibuilder_pipeline::mock::mock_adapters;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

struct CountingAssembler {
    calls: Arc<AtomicUsize>,
    inner: Arc<dyn Assembler>,
}

impl Assembler for CountingAssembler {
    fn assemble(&self, req: &AssembleRequest<'_>, v: &View<'_>) -> Result<AssembleInfo> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.inner.assemble(req, v)
    }
}

struct ExportOnlySigner;
impl Signer for ExportOnlySigner {
    fn identifier(&self) -> String {
        "adhoc".into()
    }
    fn sign(&self, _d: &Path, _e: &str, _v: &View<'_>) -> SignOutcome {
        SignOutcome {
            rc: 12, // no .p12 in Keychain -> triggers ad-hoc export_only
            mode: "missing".into(),
            identifier: "adhoc".into(),
            err: "no p12".into(),
        }
    }
    fn sign_adhoc(&self, _d: &Path, _e: &str, _v: &View<'_>) -> Option<SignOutcome> {
        Some(SignOutcome {
            rc: 0,
            mode: "adhoc".into(),
            identifier: "adhoc".into(),
            err: String::new(),
        })
    }
}

struct OodleTestBackend {
    need_oodle: bool,
    /// the blocks that need it are all in DLC shader archives
    dlc_only: bool,
    inner: Arc<dyn ShaderBackend>,
}

impl ShaderBackend for OodleTestBackend {
    fn split_version(&self) -> String {
        self.inner.split_version()
    }
    fn shader_chain(&self) -> Option<String> {
        self.inner.shader_chain()
    }
    fn split(&self, req: &SplitRequest<'_>, log: &dyn Log) -> Result<SplitResult> {
        if self.need_oodle && req.oodle.is_none() && self.dlc_only {
            if !req.dlc_shaders_optional {
                return Err(PipelineError::failed(format!(
                    "built-in Oodle decoder could not read 1 block(s) {DLC_MISSES_ONLY}"
                )));
            }
        } else if self.need_oodle && req.oodle.is_none() {
            return Err(PipelineError::failed(
                "unsupported container: Unreal Engine shader code archive with Oodle-compressed shaders",
            ));
        }
        if let Some(dec) = &req.oodle {
            let decoded = dec(&[1, 2, 3], 3, false).map_err(PipelineError::failed)?;
            assert_eq!(decoded, vec![1, 2, 3]);
        }
        self.inner.split(req, log)
    }
    fn build(&self, req: &BuildRequest<'_>, progress: &mut dyn FnMut(&str)) -> Result<PathBuf> {
        self.inner.build(req, progress)
    }
    fn live_translate(&self, req: &LiveRequest<'_>, log: &dyn Log) -> Result<LiveResult> {
        self.inner.live_translate(req, log)
    }
}

use std::path::PathBuf;

struct TestOodleProvider {
    opened: Arc<AtomicUsize>,
    closed: Arc<AtomicBool>,
}

struct TestSession(Arc<AtomicBool>);
impl Drop for TestSession {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}
impl OodleSession for TestSession {
    fn decode_fn(&self) -> OodleDecodeFn {
        Arc::new(|c, _raw, _| Ok(c.to_vec()))
    }
}

impl OodleProvider for TestOodleProvider {
    fn needs_framework(&self) -> bool {
        true
    }
    fn open(
        &self,
        _fw: &Path,
        _flat: &Path,
        _mods: &str,
        _log: &dyn Log,
    ) -> Result<Box<dyn OodleSession>> {
        self.opened.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(TestSession(self.closed.clone())))
    }
}

fn setup_ctx(
    tag: &str,
    need_oodle: bool,
    export_only_signer: bool,
) -> (
    PathBuf,
    Ctx,
    Arc<AtomicUsize>,
    Arc<AtomicUsize>,
    Arc<AtomicBool>,
) {
    let dir = std::env::temp_dir().join(format!("ib-oodle-stage-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let exefs = dir.join("extract/ExeFS");
    std::fs::create_dir_all(&exefs).unwrap();
    std::fs::write(exefs.join("main"), b"NSO0main").unwrap();
    std::fs::write(exefs.join("subsdk0"), b"NSO0subsdk0").unwrap();
    std::fs::write(exefs.join("sdk"), b"NSO0sdk").unwrap();
    std::fs::write(dir.join("extract/RomFS.img"), b"ROMFS").unwrap();
    let host = dir.join("host.dylib");
    std::fs::write(&host, b"HOST").unwrap();

    let mut adapters = mock_adapters("0100F7E00C70E000");
    let asm_calls = Arc::new(AtomicUsize::new(0));
    adapters.assembler = Arc::new(CountingAssembler {
        calls: asm_calls.clone(),
        inner: adapters.assembler,
    });
    if export_only_signer {
        adapters.signer = Arc::new(ExportOnlySigner);
    }
    adapters.shaders = Some(Arc::new(OodleTestBackend {
        need_oodle,
        dlc_only: tag.starts_with("dlc-"),
        inner: adapters.shaders.unwrap(),
    }));
    let opened = Arc::new(AtomicUsize::new(0));
    let closed = Arc::new(AtomicBool::new(false));
    adapters.oodle = Some(Arc::new(TestOodleProvider {
        opened: opened.clone(),
        closed: closed.clone(),
    }));

    let mut cfg = Config::new();
    cfg.set("extract_out", dir.join("extract").to_string_lossy());
    cfg.set("exe_dir", exefs.to_string_lossy());
    cfg.set("romfs", dir.join("extract/RomFS.img").to_string_lossy());
    cfg.set("patched_dir", dir.join("extract/rewrite").to_string_lossy());
    cfg.set("host_dylib", host.to_string_lossy());
    cfg.set(
        "framework_out",
        dir.join("DmGameProbe.framework/DmGameProbe")
            .to_string_lossy(),
    );
    cfg.set("profile", dir.join("profile.tsv").to_string_lossy());
    cfg.set("modules", "main sdk");
    cfg.set("shader_chain", "da51882ee408");
    cfg.set("keep_exefs", "1");

    let mut ctx = Ctx::builder(&dir).adapters(adapters).build();
    ctx.cfg = cfg;
    (dir, ctx, asm_calls, opened, closed)
}

#[test]
fn non_oodle_game_does_not_open_oodle_or_duplicate_assemble() {
    let (dir, mut ctx, asm_calls, opened, _) = setup_ctx("no-oodle", false, false);
    let rep = run_chain(&mut ctx);
    assert_eq!(rep.rc, 0, "{:?}", rep.status);
    assert_eq!(asm_calls.load(Ordering::SeqCst), 1);
    assert_eq!(opened.load(Ordering::SeqCst), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn oodle_game_assembles_once_retries_split_and_closes_session() {
    let (dir, mut ctx, asm_calls, opened, closed) = setup_ctx("with-oodle", true, false);
    let rep = run_chain(&mut ctx);
    assert_eq!(rep.rc, 0, "{:?}", rep.status);
    assert_eq!(asm_calls.load(Ordering::SeqCst), 1);
    assert_eq!(opened.load(Ordering::SeqCst), 1);
    assert!(closed.load(Ordering::SeqCst));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn export_only_oodle_game_refuses_cleanly() {
    let (dir, mut ctx, asm_calls, opened, _) = setup_ctx("export-only", true, true);
    let rep = run_chain(&mut ctx);
    assert_ne!(rep.rc, 0);
    assert_eq!(asm_calls.load(Ordering::SeqCst), 1);
    assert_eq!(opened.load(Ordering::SeqCst), 0);
    assert!(
        rep.status
            .get("shaders")
            .is_some_and(|s| s.contains(".p12")),
        "{:?}",
        rep.status
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Blocks only a DLC's shader archives hold: the game's decoder is still tried; without a certificate the game is built without those shaders.
#[test]
fn oodle_blocks_of_a_dlc_alone_do_not_fail_a_build_that_cannot_open_the_games_decoder() {
    let (dir, mut ctx, _, opened, _) = setup_ctx("dlc-export-only", true, true);
    let rep = run_chain(&mut ctx);
    assert_eq!(rep.rc, 0, "{:?}", rep.status);
    assert_eq!(opened.load(Ordering::SeqCst), 0);
    let _ = std::fs::remove_dir_all(&dir);

    let (dir, mut ctx, _, opened, closed) = setup_ctx("dlc-with-oodle", true, false);
    let rep = run_chain(&mut ctx);
    assert_eq!(rep.rc, 0, "{:?}", rep.status);
    assert_eq!(
        opened.load(Ordering::SeqCst),
        1,
        "the decoder recovers them"
    );
    assert!(closed.load(Ordering::SeqCst));
    let _ = std::fs::remove_dir_all(&dir);
}
