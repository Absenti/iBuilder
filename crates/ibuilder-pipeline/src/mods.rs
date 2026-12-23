//! Mods in the chain (`gameapp_pipeline.py`'s `mods_module()`, `apply_mods` and the hooks in `do_rewrite` / `rewrite_is_cached`): the enabled mods' exefs patches are applied to the
//! NSO modules BEFORE stage 2 (`plan`, `apply_module`), the rewrite cache key includes their digest, and RomFS files and cheats are handed to the engine at each boot (`apply_mods`).
//! The mods themselves are `ibuilder-mods` behind the [`crate::adapters::ModsHost`] trait; this file is only what the chain does with them.

use crate::adapters::{ModPlanEntry, ModsHost};
use crate::ctx::Ctx;
use crate::env::MapEnv;
use crate::error::{PipelineError, Result};
use crate::util::is_dir;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

/// `mods.plan(...)` through the host: `[(module, entry)]`; empty without a title id or a host. A failure is what the Python lets through (an uncaught exception in `plan`):
/// stage 2 fails with it.
pub fn mods_plan(
    ctx: &Ctx,
    exe_dir: &Path,
    modules: &[String],
    quiet: bool,
) -> Result<Vec<(String, ModPlanEntry)>> {
    let Some(tid) = ctx.title_id() else {
        return Ok(vec![]);
    };
    let Some(host) = host_or_say(ctx, &tid, quiet) else {
        return Ok(vec![]);
    };
    host.plan(ctx.docs.root(), &tid, exe_dir, modules, &*ctx.log, quiet)
        .map_err(|f| PipelineError::failed(format!("mods: {f}")))
}

/// The host, or `None` after saying (once per call site, unless `quiet`) that this build has none while the game has a mods folder.
fn host_or_say(ctx: &Ctx, tid: &str, quiet: bool) -> Option<Arc<dyn ModsHost>> {
    if let Some(h) = ctx.adapters.mods.clone() {
        return Some(h);
    }
    let store = ctx.docs.game_dir(tid).join("mods");
    if !quiet
        && is_dir(&store)
        && std::fs::read_dir(&store)
            .map(|mut d| d.next().is_some())
            .unwrap_or(false)
    {
        ctx.log("mods: this build has no mods support: the mods in Documents/games/<id>/mods are not applied");
    }
    None
}

/// `apply_mods`: the enabled mods' RomFS files and cheats, for the engine: `DM_ROMFS_OVERLAY` and `DM_CHEATS`. Read at each boot, so changing them needs no rebuild. A failure here
/// never stops the boot.
pub fn apply_mods(ctx: &Ctx) -> BTreeMap<String, String> {
    let Some(tid) = ctx.title_id() else {
        return BTreeMap::new();
    };
    let Some(host) = host_or_say(ctx, &tid, false) else {
        return BTreeMap::new();
    };
    match host.apply_boot(ctx.docs.root(), &tid, &*ctx.log, &*ctx.env) {
        Ok(set) => set,
        Err(f) => {
            // a mod must not be the reason a game does not start
            ctx.log(&format!(
                "mods: not applied ({}: {}) -- the game starts without them",
                f.exc, f.msg
            ));
            BTreeMap::new()
        }
    }
}

/// The game's build ids written before [`mods_signature`] reads them: it leaves out the cheat files of other versions, which it cannot tell before the first build (a pack with one file per
/// version then asked for a rebuild right after the build). It is stage 2's own plan, made once more just after with its log.
pub fn record_build_ids(ctx: &Ctx, exe_dir: &Path, modules: &[String]) {
    if let (Some(tid), Some(host)) = (ctx.title_id(), ctx.adapters.mods.clone()) {
        let _ = host.plan(
            ctx.docs.root(),
            &tid,
            exe_dir,
            modules,
            &crate::log::NullLog,
            false,
        );
    }
}

/// The enabled mods as stage 2 is about to read them (`ModsHost::signature`); None without a title id, a host, or when it cannot be computed.
pub fn mods_signature(ctx: &Ctx) -> Option<String> {
    let host = ctx.adapters.mods.clone()?;
    host.signature(ctx.docs.root(), &ctx.title_id()?).ok()
}

/// The enabled mods' cheats joined into `cheats-run/` before stage 2 reads it (`rewrite::cheat_dir`: the code cheats are baked into `main`). Only the boot wrote that folder, so a
/// cheat added before the first play was in no build until the one after it (C-5.7). The boot's own step, on an environment of its own; run after the plan, which records the build id
/// the cheat files are picked by. A failure costs the cheats, not the build, as at the boot.
pub fn prepare_cheats(ctx: &Ctx) {
    let (Some(tid), Some(host)) = (ctx.title_id(), ctx.adapters.mods.clone()) else {
        return;
    };
    if let Err(f) = host.apply_boot(ctx.docs.root(), &tid, &*ctx.log, &MapEnv::new()) {
        ctx.log(&format!(
            "mods: the cheats could not be read for the rewrite ({}: {})",
            f.exc, f.msg
        ));
    }
}

/// What stage 2 does after the last module: the patched copies go, and what this rewrite saw is kept for [`mark_applied`].
/// `seen`: [`mods_signature`] as it was before the plan.
pub fn finish_rewrite(ctx: &mut Ctx, seen: Option<String>) {
    let (Some(tid), Some(host)) = (ctx.title_id(), ctx.adapters.mods.clone()) else {
        return;
    };
    host.remove_patched(ctx.docs.root(), &tid);
    ctx.mods_seen = Some(seen);
}

/// The framework holding this run's rewrite is stamped: its mods are the applied ones (the sheet's "Rebuild to apply" compares with them). Not after stage 2: a build stopped later
/// leaves the previous framework, whose code is not these mods' (C-5.9). Nothing without a rewrite in this run (a hot re-assembly).
pub fn mark_applied(ctx: &mut Ctx) {
    let Some(seen) = ctx.mods_seen.take() else {
        return;
    };
    let (Some(tid), Some(host)) = (ctx.title_id(), ctx.adapters.mods.clone()) else {
        return;
    };
    if let Err(f) = host.mark_applied(ctx.docs.root(), &tid, seen.as_deref(), &*ctx.log) {
        ctx.log(&format!(
            "mods: could not record what this build applied ({f}): the game's sheet will ask for a rebuild"
        ));
    }
}
