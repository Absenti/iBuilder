//! Stage 2: the rewrite of each module, with the cache.
//!
//! A module whose `rewrite_key` matches the one cached in `Documents/games/<id>/rewrite-cache/<m>` is taken from there. The key: the module's bytes, the
//! rewriter's version, the game's profile tables (the heap check edits them) and the digest of the exefs patches of the enabled mods that name the module (""
//! adds nothing, so a game without mods keeps its cache).

use crate::adapters::RewriteRequest;
use crate::ctx::Ctx;
use crate::env::Env;
use crate::error::{PipelineError, Result};
use crate::memory::{release_memory, rewrite_jobs_now};
use crate::mods::{finish_rewrite, mods_plan, mods_signature, prepare_cheats};
use crate::profile::table_dir;
use crate::stage::write_stage;
use crate::util::{is_dir, is_file, link_tree, list_names, read_text, rmtree};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Instant;

fn hex(d: &[u8]) -> String {
    d.iter().map(|b| format!("{b:02x}")).collect()
}

/// Which version of the rewriter a cached rewrite belongs to: the config's `framework_id` when it has one (the build script's hash of the stage crates, the host and the tables:
/// the rewriter's own code is not in the app's id, so [`rewrite_key_with`] adds its version), else
/// its `app_build` (a config from before framework ids: the key is then byte for byte what it always was). `None`: neither, no caching.
fn rewriter_version(ctx: &Ctx) -> Option<(&'static str, &str)> {
    match ctx.cfg.get_or("framework_id", "") {
        "" => match ctx.cfg.get_or("app_build", "") {
            "" => None,
            b => Some(("app_build", b)),
        },
        f => Some(("framework_id", f)),
    }
}

/// The environment variable that turns the rewriter's Apple Silicon Turbo pass on (`ibuilder-cli`'s rewrite adapter reads it; the app sets it from its setting).
pub const APPLE_SILICON_TURBO_ENV: &str = "IBUILDER_APPLE_SILICON_TURBO";

/// Whether `IBUILDER_APPLE_SILICON_TURBO` turns the Turbo pass on: `1`, `on`, `yes` or `true` (any case).
pub fn apple_silicon_turbo(ctx: &Ctx) -> bool {
    turbo_wanted(&*ctx.env)
}

/// [`apple_silicon_turbo`] of an environment: the one reading of the switch, the rewrite key's and the rewriter's.
pub fn turbo_wanted(env: &dyn Env) -> bool {
    crate::env::run_option(env, APPLE_SILICON_TURBO_ENV).is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "on" | "yes" | "true"
        )
    })
}

/// What a module's rewrite depends on. `Ok(None)` (no caching) without a `framework_id` or an `app_build` (`rewriter_version`). `mods_digest`: the one
/// `mods.plan` made for this module ("" for none adds nothing). `turbo=1` is in the key; off, the key is what it was before Turbo existed.
pub fn rewrite_key(ctx: &Ctx, src: &Path, mods_digest: &str) -> std::io::Result<Option<String>> {
    rewrite_key_with(ctx, src, mods_digest, apple_silicon_turbo(ctx))
}

/// `16:9`, `2.37`...: the ratio, or `None` for `"off"` and anything that is not a positive number.
pub fn parse_widescreen_aspect(raw: &str) -> Option<f64> {
    let s = raw.trim();
    if s.is_empty() || s.eq_ignore_ascii_case("off") {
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

/// Resolve the active widescreen aspect target (`IBUILDER_WIDESCREEN_ASPECT` env overrides the game's
/// `settings.tsv` `widescreen_aspect` row). Returns canonical `format!("{aspect:.6}")`, or `None` when unset, `"off"`, or invalid.
pub fn widescreen_aspect(ctx: &Ctx) -> Option<String> {
    if let Some(raw) = crate::env::run_option(&*ctx.env, "IBUILDER_WIDESCREEN_ASPECT")
        && !raw.trim().is_empty()
    {
        return parse_widescreen_aspect(&raw).map(|a| format!("{a:.6}"));
    }
    let tid = ctx.title_id()?;
    let text = read_text(&ctx.docs.game_dir(&tid).join("settings.tsv")).ok()?;
    let mut found: Option<String> = None;
    for line in text.lines() {
        let mut parts = line.split('\t');
        if parts.next().map(str::trim) == Some("widescreen_aspect")
            && let Some(val) = parts.next()
        {
            found = Some(val.trim().to_string());
        }
    }
    found.and_then(|v| parse_widescreen_aspect(&v).map(|a| format!("{a:.6}")))
}

/// Whether `exe_dir/main.npdm` declares a 32-bit ARM program (`Is64BitInstruction == 0`).
pub(crate) fn exefs_is_arm32(exe_dir: &Path) -> bool {
    fs::read(exe_dir.join("main.npdm"))
        .ok()
        .as_deref()
        .and_then(crate::preflight::npdm_flags)
        .is_some_and(|(is64, _)| !is64)
}

/// Expected output files for one rewritten module in `dir`.
fn rewrite_outputs_present(dir: &Path, module: &str, arm32: bool) -> bool {
    if arm32 {
        ["bin", "tr.bin", "tr.idx", "fixups.tsv"]
            .iter()
            .all(|ext| is_file(&dir.join(format!("{module}.{ext}"))))
    } else {
        is_file(&dir.join(format!("{module}.patched.bin")))
    }
}

/// The Atmosphère cheat folder `main`'s rewrite bakes from (`cheat_bake`): `cheats-run/` (written at boot
/// and before the rewrite, `mods::prepare_cheats`, from the enabled mods), else `cheats/`. None when the game has neither.
fn cheat_dir(ctx: &Ctx) -> Option<PathBuf> {
    let gdir = ctx.docs.game_dir(&ctx.title_id()?);
    let run_dir = gdir.join("cheats-run");
    if run_dir.is_dir() {
        return Some(run_dir);
    }
    let raw_dir = gdir.join("cheats");
    raw_dir.is_dir().then_some(raw_dir)
}

/// [`rewrite_key`] with the Turbo switch given instead of read from the environment.
pub fn rewrite_key_with(
    ctx: &Ctx,
    src: &Path,
    mods_digest: &str,
    turbo: bool,
) -> std::io::Result<Option<String>> {
    key_of(ctx, src, mods_digest, turbo, None)
}

/// [`rewrite_key_with`] of a module rewritten under `program`'s profile (another program of a collection, `RewriteRequest::title_id`): that title and its tables are in the key
/// instead of the config's tables. `None`: the config's profile, and the key a game of one program has.
fn key_of(
    ctx: &Ctx,
    src: &Path,
    mods_digest: &str,
    turbo: bool,
    program: Option<&str>,
) -> std::io::Result<Option<String>> {
    let Some((label, version)) = rewriter_version(ctx) else {
        return Ok(None);
    };
    let mut h = Sha256::new();
    h.update(label.as_bytes());
    h.update(b"=");
    h.update(version.as_bytes());
    h.update(b"\0");
    // a corrected rewriter with the same host (so the same framework id) makes the module again at the next build
    let code = ctx.adapters.rewriter.code_version();
    if !code.is_empty() {
        h.update(b"code=");
        h.update(code.as_bytes());
        h.update(b"\0");
    }
    if !mods_digest.is_empty() {
        h.update(b"mods=");
        h.update(mods_digest.as_bytes());
        h.update(b"\0");
    }
    if turbo {
        h.update(b"turbo=1\0");
    }
    if let Some(tid) = program {
        h.update(b"program=");
        h.update(tid.as_bytes());
        h.update(b"\0");
    }
    if let Some(exe_dir) = ctx.cfg.get_nonempty("exe_dir")
        && exefs_is_arm32(Path::new(exe_dir))
    {
        h.update(b"arm32=1\0");
    }
    if src.file_name().and_then(|s| s.to_str()) == Some("main")
        && let Some(aspect) = widescreen_aspect(ctx)
    {
        h.update(b"aspect=");
        h.update(aspect.as_bytes());
        h.update(b"\0");
    }
    // the baked cheats are part of `main`'s output: a cheat file added, changed or removed is a new key
    // (a game without a cheat folder hashes nothing here, its key is unchanged)
    if src.file_name().and_then(|s| s.to_str()) == Some("main")
        && let Some(d) = cheat_dir(ctx)
    {
        let txts: Vec<String> = list_names(&d)
            .into_iter()
            .filter(|n| n.to_ascii_lowercase().ends_with(".txt") && is_file(&d.join(n)))
            .collect();
        if !txts.is_empty() {
            h.update(b"cheats\0");
        }
        for name in txts {
            h.update(name.as_bytes());
            h.update(b"\0");
            h.update(&fs::read(d.join(&name))?);
            h.update(b"\0");
        }
    }
    let mut f = fs::File::open(src)?;
    let mut buf = vec![0u8; 1 << 22];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    if let Some(tid) = program.map(str::to_string).or_else(|| ctx.title_id())
        && let Some(d) = table_dir(ctx, &tid).filter(|d| is_dir(d))
    {
        for name in list_names(&d) {
            let path = d.join(&name);
            if name.ends_with(".tsv") && is_file(&path) {
                h.update(b"\0");
                h.update(name.as_bytes());
                h.update(b"\0");
                h.update(&fs::read(&path)?);
            }
        }
    }
    Ok(Some(hex(&h.finalize())))
}

/// `rewrite_cache_dir`: `Documents/games/<id>/rewrite-cache/<m>`
pub fn rewrite_cache_dir(ctx: &Ctx, module: &str) -> Option<PathBuf> {
    let tid = ctx.title_id()?;
    Some(ctx.docs.game_dir(&tid).join("rewrite-cache").join(module))
}

/// The directory the rewrite writes into (`patched_dir`, else `<extract>/rewrite`).
pub fn patched_dir(ctx: &Ctx) -> PathBuf {
    match ctx.cfg.get_nonempty("patched_dir") {
        Some(p) => PathBuf::from(p),
        None => Path::new(ctx.cfg.get_or("extract_out", "")).join("rewrite"),
    }
}

/// `do_rewrite`: stage 2, memory around each module. Returns the folder the modules were written under.
pub fn do_rewrite(ctx: &mut Ctx) -> Result<PathBuf> {
    let modules = ctx.cfg.modules();
    let exe_dir = PathBuf::from(
        ctx.cfg
            .get("exe_dir")
            .ok_or_else(|| PipelineError::missing("exe_dir is not in the config"))?,
    );
    let out_dir = patched_dir(ctx);
    fs::create_dir_all(&out_dir)
        .map_err(|e| PipelineError::io(format!("create {}", out_dir.display()), e))?;
    ctx.log(&format!(
        "stage 2 rewrite: {} modules from {}",
        modules.len(),
        exe_dir.display()
    ));
    // what this ExeFS is, before any module is read for minutes: a 32-bit program, or a build the profile does not know (see preflight.rs)
    let game_tsv = ctx
        .title_id()
        .and_then(|tid| table_dir(ctx, &tid))
        .and_then(|d| read_text(&d.join("game.tsv")).ok());
    for f in crate::preflight::check(&exe_dir, &modules, game_tsv.as_deref()) {
        ctx.log(&format!(
            "preflight {}: {}",
            if f.fatal { "REFUSED" } else { "warning" },
            f.text
        ));
        if f.fatal {
            return Err(PipelineError::failed(f.text));
        }
    }
    release_memory("before-rewrite", &*ctx.log, &*ctx.mem); // the profile stage's buffers go back first: stage 2 starts from what the process really holds
    let is_arm32 = exefs_is_arm32(&exe_dir);
    // exefs patches (IPS, pchtxt) of the enabled mods, by build id
    crate::mods::record_build_ids(ctx, &exe_dir, &modules);
    let mods_seen = mods_signature(ctx); // before the plan reads them: a mod changed from here on is not in this build
    let modplan = mods_plan(ctx, &exe_dir, &modules, false)?;
    prepare_cheats(ctx);
    let entry_of = |m: &str| modplan.iter().find(|(n, _)| n == m).map(|(_, e)| e);
    let target_aspect = widescreen_aspect(ctx);
    for (i, m) in modules.iter().enumerate() {
        if ctx.cancelled() {
            return Err(PipelineError::Cancelled);
        }
        ctx.thermal.wait(3, "stage 2 rewrite, between modules"); // critical heat: the next module waits
        write_stage(
            &ctx.docs,
            2,
            5,
            &format!("rewriting the modules ({}/{}: {m})", i + 1, modules.len()),
            Some(&*ctx.log),
        );
        let src = exe_dir.join(m);
        if !is_file(&src) {
            ctx.log(&format!("  {m}: no input {} -- skipping", src.display()));
            continue;
        }
        let sub = out_dir.join(m);
        let cache = if ctx.cfg.not_zero("rewrite_cache", "1") {
            rewrite_cache_dir(ctx, m)
        } else {
            None
        };
        let mut key = None;
        if cache.is_some() {
            match rewrite_key(
                ctx,
                &src,
                entry_of(m).map(|e| e.digest.as_str()).unwrap_or(""),
            ) {
                Ok(k) => key = k,
                Err(e) => ctx.log(&format!("  {m}: rewrite cache unusable ({e})")),
            }
        }
        if let (Some(key), Some(cache)) = (&key, &cache)
            && is_file(&cache.join("key"))
        {
            let cached = read_text(&cache.join("key")).unwrap_or_default();
            if cached.trim() == key && rewrite_outputs_present(&cache.join("files"), m, is_arm32) {
                rmtree(&sub);
                link_tree(&cache.join("files"), &sub)
                    .map_err(|e| PipelineError::io(format!("link the cached rewrite of {m}"), e))?;
                ctx.log(&format!(
                    "  {m}: rewrite taken from the cache (same module, app build and profile)"
                ));
                continue;
            }
        }
        // Clear `sub` before rewriting so any previously hard-linked cache files are unlinked instead of truncated in place.
        rmtree(&sub);
        fs::create_dir_all(&sub)
            .map_err(|e| PipelineError::io(format!("create {}", sub.display()), e))?;
        // the rewrite must see the patched code: a patched copy replaces the module as input
        let orig_src = src.clone();
        let mut src = src;
        let mut exefs_orig: Option<&Path> = None;
        if let (Some(entry), Some(host), Some(tid)) =
            (entry_of(m), ctx.adapters.mods.clone(), ctx.title_id())
            && let Some(p) = host
                .apply_module(ctx.docs.root(), &tid, &exe_dir, m, entry, &*ctx.log)
                .map_err(|f| PipelineError::failed(format!("mods: {f}")))?
        {
            src = p;
            exefs_orig = Some(orig_src.as_path());
        }
        // only big modules (>= 4 MiB) or single-module titles are worth threads
        let jobs = if m == "main"
            || modules.len() == 1
            || fs::metadata(&src).is_ok_and(|md| md.len() >= 4 * 1024 * 1024)
        {
            rewrite_jobs_now(&ctx.cfg, &*ctx.log, &*ctx.mem, &ctx.thermal)
        } else {
            1
        };
        if jobs > 1 {
            ctx.log(&format!("  {m}: rewritten on {jobs} threads (DM_REWRITE_JOBS, paches/engine/0301: the same output on any count)"));
            if let Some(l) = crate::sys::qos::log_line(2) {
                ctx.log(&format!("  {l}"));
            }
        }
        let t0 = Instant::now();
        let cheat_dir_buf = if m == "main" { cheat_dir(ctx) } else { None };
        let rewriter = ctx.adapters.rewriter.clone();
        if let Err(e) = rewriter.rewrite(
            &RewriteRequest {
                src: &src,
                out_dir: &sub,
                module: m,
                jobs,
                target_aspect: target_aspect.as_deref(),
                arm32: is_arm32,
                exefs_orig,
                cheat_dir: cheat_dir_buf.as_deref(),
                title_id: None,
            },
            &ctx.view(),
        ) {
            // a parser's own words ("KeyError: 2") mean nothing to a player: say what they usually are
            return Err(match &e {
                PipelineError::Failed(text) => match crate::preflight::rewrite_hint(text) {
                    Some(hint) => PipelineError::failed(format!("{m}: {text} -- {hint}")),
                    None => e,
                },
                _ => e,
            });
        }
        ctx.rewrite_ran.push(m.clone());
        let ok_out = rewrite_outputs_present(&sub, m, is_arm32);
        let primary = if is_arm32 {
            sub.join(format!("{m}.tr.bin"))
        } else {
            sub.join(format!("{m}.patched.bin"))
        };
        ctx.log(&format!(
            "  {m}: rc=0 {} ({:.1}s)",
            if ok_out {
                format!("wrote {}", primary.display())
            } else {
                "NO OUTPUT".to_string()
            },
            t0.elapsed().as_secs_f64()
        ));
        if let (Some(key), Some(cache)) = (&key, &cache)
            && ok_out
        {
            let go = || -> std::io::Result<()> {
                rmtree(cache);
                link_tree(&sub, &cache.join("files"))?;
                fs::write(cache.join("key"), format!("{key}\n")) // last: a half-written cache has no key
            };
            if let Err(e) = go() {
                ctx.log(&format!("  {m}: rewrite not cached ({e})"));
                rmtree(cache);
            }
        }
        release_memory(&format!("after-rewrite-{m}"), &*ctx.log, &*ctx.mem);
    }
    rewrite_nros(ctx, &out_dir, is_arm32)?;
    rewrite_sibling_programs(ctx, &out_dir, target_aspect.as_deref())?;
    finish_rewrite(ctx, mods_seen);
    Ok(out_dir)
}

/// Rewrite sibling programs (`index > 0`) extracted under `<extract_out>/program/<idx>/ExeFS/` into
/// `<out_dir>/program/<idx>/<module>/`. No-op for single-program games.
fn rewrite_sibling_programs(
    ctx: &mut Ctx,
    out_dir: &Path,
    target_aspect: Option<&str>,
) -> Result<()> {
    let extract_out = ctx
        .cfg
        .get_nonempty("extract_out")
        .map(PathBuf::from)
        .unwrap_or_else(|| ctx.docs.extract());
    let siblings =
        crate::assemble::discover_extracted_siblings(&extract_out, ctx.title_id().as_deref());
    if siblings.is_empty() {
        return Ok(());
    }
    for sib in &siblings {
        let sib_out = out_dir.join("program").join(sib.index.to_string());
        let sib_arm32 = exefs_is_arm32(&sib.exe_dir);
        let sib_profile = crate::profile::table_dir(ctx, &sib.title_id)
            .map(|d| d.join("game.tsv"))
            .unwrap_or_else(|| {
                ctx.bundle
                    .join("dm/games")
                    .join(&sib.title_id)
                    .join("game.tsv")
            });
        let listed = crate::assemble::profile_listed_modules(&sib_profile);
        let sib_modules =
            crate::assemble::keep_listed_modules(sib.modules.clone(), listed.as_deref());
        ctx.log(&format!(
            "stage 2 rewrite: sibling program {} ({}) — {} module(s) from {}",
            sib.index,
            sib.title_id,
            sib_modules.len(),
            sib.exe_dir.display()
        ));
        for m in &sib_modules {
            if ctx.cancelled() {
                return Err(PipelineError::Cancelled);
            }
            ctx.thermal.wait(3, "stage 2 rewrite, sibling program");
            let src = sib.exe_dir.join(m);
            if !is_file(&src) {
                continue;
            }
            let sub = sib_out.join(m);
            let label = format!("p{}/{m}", sib.index);
            // the same cache as the primary's modules: without it every build of a collection, and the launch that continues one, rewrites every program again
            let cache = ctx
                .cfg
                .not_zero("rewrite_cache", "1")
                .then(|| rewrite_cache_dir(ctx, &format!("p{}-{m}", sib.index)))
                .flatten();
            let turbo = apple_silicon_turbo(ctx);
            let own = Some(sib.title_id.as_str());
            let key = match cache.as_ref().map(|_| key_of(ctx, &src, "", turbo, own)) {
                Some(Ok(k)) => k,
                Some(Err(e)) => {
                    ctx.log(&format!("  {label}: rewrite cache unusable ({e})"));
                    None
                }
                None => None,
            };
            if let (Some(key), Some(cache)) = (&key, &cache)
                && read_text(&cache.join("key")).is_ok_and(|c| c.trim() == key)
                && rewrite_outputs_present(&cache.join("files"), m, sib_arm32)
            {
                rmtree(&sub);
                link_tree(&cache.join("files"), &sub).map_err(|e| {
                    PipelineError::io(format!("link the cached rewrite of {label}"), e)
                })?;
                ctx.log(&format!(
                    "  {label}: rewrite taken from the cache (same module, app build and profile)"
                ));
                continue;
            }
            rmtree(&sub);
            fs::create_dir_all(&sub)
                .map_err(|e| PipelineError::io(format!("create {}", sub.display()), e))?;
            let jobs = if m == "main"
                || sib_modules.len() == 1
                || fs::metadata(&src).is_ok_and(|md| md.len() >= 4 * 1024 * 1024)
            {
                rewrite_jobs_now(&ctx.cfg, &*ctx.log, &*ctx.mem, &ctx.thermal)
            } else {
                1
            };
            let t0 = Instant::now();
            let rewriter = ctx.adapters.rewriter.clone();
            rewriter.rewrite(
                &RewriteRequest {
                    src: &src,
                    out_dir: &sub,
                    module: m,
                    jobs,
                    target_aspect,
                    arm32: sib_arm32,
                    exefs_orig: None,
                    cheat_dir: None,
                    title_id: own,
                },
                &ctx.view(),
            )?;
            ctx.rewrite_ran.push(label.clone());
            ctx.log(&format!(
                "  {label}: rc=0 ({:.1}s)",
                t0.elapsed().as_secs_f64()
            ));
            if let (Some(key), Some(cache)) = (&key, &cache)
                && rewrite_outputs_present(&sub, m, sib_arm32)
            {
                let go = || -> std::io::Result<()> {
                    rmtree(cache);
                    link_tree(&sub, &cache.join("files"))?;
                    fs::write(cache.join("key"), format!("{key}\n")) // last: a half-written cache has no key
                };
                if let Err(e) = go() {
                    ctx.log(&format!("  {label}: rewrite not cached ({e})"));
                    rmtree(cache);
                }
            }
            release_memory(
                &format!("after-rewrite-p{}-{m}", sib.index),
                &*ctx.log,
                &*ctx.mem,
            );
        }
        if let Some(sib_romfs) = sib.romfs.as_deref().filter(|p| p.exists()) {
            rewrite_nros_from_romfs(
                ctx,
                sib_romfs,
                &sib_out,
                sib_arm32,
                Some(&sib.title_id),
                false,
                Some(sib.index),
            )?;
        }
    }
    Ok(())
}

/// Collect registered NRO modules from the game's RomFS (`crate::nro`) and rewrite each one into `out_dir/<nro<i>>`,
/// writing `out_dir/nro.tsv` when at least one registered NRO is found.
fn rewrite_nros(ctx: &mut Ctx, out_dir: &Path, is_arm32: bool) -> Result<()> {
    let dst_tsv = out_dir.join(crate::nro::NRO_TSV);
    let _ = fs::remove_file(&dst_tsv);
    let romfs = ctx
        .cfg
        .get_nonempty("romfs")
        .map(PathBuf::from)
        .or_else(|| {
            ctx.cfg
                .get_nonempty("extract_out")
                .map(|e| Path::new(e).join("RomFS.img"))
        });
    let Some(romfs) = romfs.filter(|p| p.exists()) else {
        return Ok(());
    };
    let tid = ctx.title_id();
    rewrite_nros_from_romfs(ctx, &romfs, out_dir, is_arm32, tid.as_deref(), true, None)
}

/// Shared NRO collection + rewrite for both the primary program (`sibling_index = None`) and sibling
/// programs (`sibling_index = Some(idx)`, e.g. Super Mario 64's `EmuSystemJITPlugin.nro` in
/// `extract/program/1/RomFS.img`).
fn rewrite_nros_from_romfs(
    ctx: &mut Ctx,
    romfs: &Path,
    out_dir: &Path,
    is_arm32: bool,
    title_id: Option<&str>,
    stage_primary_extras: bool,
    sibling_index: Option<u16>,
) -> Result<()> {
    let dst_tsv = out_dir.join(crate::nro::NRO_TSV);
    let _ = fs::remove_file(&dst_tsv);
    let rewriter = ctx.adapters.rewriter.clone();
    let Some(files) = rewriter.romfs_files(romfs, &ctx.view())? else {
        return Ok(());
    };
    if stage_primary_extras {
        crate::romfs_defaults::stage_for_ctx(ctx, &files);
        crate::trinity_steps::stage_for_ctx(ctx, out_dir, &files);
    } else if let (Some(index), Some(tid)) = (sibling_index, title_id) {
        // another program of a collection has RomFS defaults of its own (`*_defaults.tsv` of its table folder)
        let dir = crate::romfs_defaults::program_overlay_dir(ctx, index);
        crate::romfs_defaults::stage_for_title(ctx, tid, &files, &dir);
    }
    // `collect_nros(..., dlc_roms)`: an add-on can register NROs and hold them (Breath of the Wild's Switch 2 upgrade: `libPorterDll` is in
    // `aoc/3.img` alone). Added after the steps above, which read the game's own files only.
    let mut files = files;
    if stage_primary_extras && let Some(tid) = title_id {
        for img in crate::shaderpack::aoc_images(ctx, tid) {
            match rewriter.romfs_files(&img, &ctx.view()) {
                Ok(more) => files.extend(more.into_iter().flatten()),
                Err(e) => ctx.log(&format!(
                    "stage 2 nro: [RED] {}: {e}: the NROs of this add-on are not looked for",
                    img.display()
                )),
            }
        }
    }
    let nro_raw = out_dir.join(".nro-raw");
    let mut collected = {
        let view = ctx.view();
        let _ = &view;
        let zstd_cb =
            |data: &[u8], dict: Option<&[u8]>| -> std::result::Result<Option<Vec<u8>>, String> {
                rewriter
                    .zstd_decompress(data, dict)
                    .map_err(|e| e.to_string())
            };
        crate::nro::collect_with_zstd(&files, &nro_raw, Some(&zstd_cb))
            .map_err(|e| PipelineError::io(format!("collect NROs from {}", romfs.display()), e))?
    };
    let tag_prefix = sibling_index
        .map(|idx| format!(" (p{idx})"))
        .unwrap_or_default();
    if let Some(profile_dir) = title_id.and_then(|tid| table_dir(ctx, tid)) {
        let opt = crate::nro::optional_hashes_for_profile(&profile_dir);
        let skipped_opt = collected.apply_optional(&opt);
        if skipped_opt > 0 {
            ctx.log(&format!(
                "stage 2 nro{tag_prefix}: {skipped_opt} absent registered NRO(s) marked optional by game.tsv (nro_optional)"
            ));
        }
    }
    if collected.registered > 0 {
        ctx.log(&format!(
            "stage 2 nro{tag_prefix}: {} of {} registered NROs found in {}",
            collected.rows.len(),
            collected.registered,
            romfs.display()
        ));
        if let Some((first_hash, first_nrr)) = collected.missing.first() {
            ctx.log(&format!(
                "stage 2 nro{tag_prefix}: {} registered NROs not found in RomFS (first {} from {first_nrr})",
                collected.missing.len(),
                first_hash
            ));
        }
        if let Some(first) = collected.unreadable.first() {
            ctx.log(&format!(
                "stage 2 nro{tag_prefix}: {} part(s) of the game's archive index could not be read (first: {first})",
                collected.unreadable.len()
            ));
        }
        if !collected.skipped.is_empty() {
            ctx.log(&format!(
                "stage 2 nro{tag_prefix}: skipped {} compressed NRO file(s) (no zstd decoder): {}",
                collected.skipped.len(),
                collected.skipped.join(", ")
            ));
        }
    }
    if collected.rows.is_empty() {
        rmtree(&nro_raw);
        return Ok(());
    }
    for (i, row) in collected.rows.iter().enumerate() {
        if ctx.cancelled() {
            rmtree(&nro_raw);
            return Err(PipelineError::Cancelled);
        }
        ctx.thermal.wait(3, "stage 2 rewrite, between NRO modules");
        let m = &row.name;
        let label = match sibling_index {
            Some(idx) => format!("p{idx}/{m}"),
            None => m.clone(),
        };
        let cache_name = match sibling_index {
            Some(idx) => format!("p{idx}-{m}"),
            None => m.clone(),
        };
        write_stage(
            &ctx.docs,
            2,
            5,
            &format!(
                "rewriting NRO modules ({}/{}: {label})",
                i + 1,
                collected.rows.len()
            ),
            Some(&*ctx.log),
        );
        let src = nro_raw.join(format!("{m}.nro"));
        let sub = out_dir.join(m);
        let cache = if ctx.cfg.not_zero("rewrite_cache", "1") {
            rewrite_cache_dir(ctx, &cache_name)
        } else {
            None
        };
        // another program's NROs take that program's rules too
        let own = sibling_index.and(title_id);
        let mut key = None;
        if cache.is_some() {
            match key_of(ctx, &src, "", apple_silicon_turbo(ctx), own) {
                Ok(k) => key = k,
                Err(e) => ctx.log(&format!("  {label}: rewrite cache unusable ({e})")),
            }
        }
        if let (Some(key), Some(cache)) = (&key, &cache)
            && is_file(&cache.join("key"))
        {
            let cached = read_text(&cache.join("key")).unwrap_or_default();
            if cached.trim() == key && rewrite_outputs_present(&cache.join("files"), m, is_arm32) {
                rmtree(&sub);
                link_tree(&cache.join("files"), &sub).map_err(|e| {
                    PipelineError::io(format!("link the cached rewrite of {label}"), e)
                })?;
                ctx.log(&format!(
                    "  {label}: rewrite taken from the cache (same NRO, app build and profile)"
                ));
                continue;
            }
        }
        rmtree(&sub);
        fs::create_dir_all(&sub)
            .map_err(|e| PipelineError::io(format!("create {}", sub.display()), e))?;
        let jobs = if fs::metadata(&src).is_ok_and(|md| md.len() >= 4 * 1024 * 1024) {
            rewrite_jobs_now(&ctx.cfg, &*ctx.log, &*ctx.mem, &ctx.thermal)
        } else {
            1
        };
        let t0 = Instant::now();
        if let Err(e) = rewriter.rewrite(
            &RewriteRequest {
                src: &src,
                out_dir: &sub,
                module: m,
                jobs,
                target_aspect: None,
                arm32: is_arm32,
                exefs_orig: None,
                cheat_dir: None,
                title_id: own,
            },
            &ctx.view(),
        ) {
            rmtree(&nro_raw);
            return Err(match &e {
                PipelineError::Failed(text) => match crate::preflight::rewrite_hint(text) {
                    Some(hint) => PipelineError::failed(format!("{label}: {text} -- {hint}")),
                    None => e,
                },
                _ => e,
            });
        }
        ctx.rewrite_ran.push(label.clone());
        let ok_out = rewrite_outputs_present(&sub, m, is_arm32);
        let primary = if is_arm32 {
            sub.join(format!("{m}.tr.bin"))
        } else {
            sub.join(format!("{m}.patched.bin"))
        };
        ctx.log(&format!(
            "  {label} ({}): rc=0 {} ({:.1}s)",
            row.found,
            if ok_out {
                format!("wrote {}", primary.display())
            } else {
                "NO OUTPUT".to_string()
            },
            t0.elapsed().as_secs_f64()
        ));
        if let (Some(key), Some(cache)) = (&key, &cache)
            && ok_out
        {
            let go = || -> std::io::Result<()> {
                rmtree(cache);
                link_tree(&sub, &cache.join("files"))?;
                fs::write(cache.join("key"), format!("{key}\n"))
            };
            if let Err(e) = go() {
                ctx.log(&format!("  {label}: rewrite not cached ({e})"));
                rmtree(cache);
            }
        }
        release_memory(&format!("after-rewrite-{cache_name}"), &*ctx.log, &*ctx.mem);
    }
    fs::copy(nro_raw.join(crate::nro::NRO_TSV), &dst_tsv)
        .map_err(|e| PipelineError::io(format!("write {}", dst_tsv.display()), e))?;
    rmtree(&nro_raw);
    Ok(())
}

/// `rewrite_is_cached`: every module of the rewrite is in the rewrite cache for this rewriter (`rewriter_version`) and these inputs (`do_rewrite` would take them all from it): a launch that
/// comes back for stage 3 then does not pay the rewrite again.
pub fn rewrite_is_cached(ctx: &Ctx) -> bool {
    if !ctx.cfg.not_zero("rewrite_cache", "1") || rewriter_version(ctx).is_none() {
        return false;
    }
    let exe_dir = Path::new(ctx.cfg.get_or("exe_dir", ""));
    let is_arm32 = exefs_is_arm32(exe_dir);
    let modules = ctx.cfg.modules();
    // the patches' digests are part of the key; a plan that fails (an exception the Python lets through) is "not cached": stage 2 would fail on it first
    let Ok(modplan) = mods_plan(ctx, exe_dir, &modules, true) else {
        return false;
    };
    for m in modules {
        let src = exe_dir.join(&m);
        if !is_file(&src) {
            continue;
        }
        let Some(cache) = rewrite_cache_dir(ctx, &m) else {
            return false;
        };
        let digest = modplan
            .iter()
            .find(|(n, _)| *n == m)
            .map(|(_, e)| e.digest.as_str())
            .unwrap_or("");
        match rewrite_key(ctx, &src, digest) {
            Ok(Some(key)) => match read_text(&cache.join("key")) {
                Ok(c) if c.trim() == key => {}
                _ => return false,
            },
            _ => return false,
        }
        if !rewrite_outputs_present(&cache.join("files"), &m, is_arm32) {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::env::MapEnv;
    use crate::testutil::{TempDir, write};
    use std::sync::Arc;

    fn ctx_with(dir: &TempDir, env: &[(&str, &str)]) -> Ctx {
        let mut cfg = Config::new();
        cfg.set("app_build", "B1");
        Ctx::builder(dir.path())
            .config(cfg)
            .env(Arc::new(MapEnv::with(env)))
            .build()
    }

    struct Mem(Vec<u8>);
    impl crate::adapters::RomfsRead for Mem {
        fn read_at(&self, off: u64, buf: &mut [u8]) -> std::io::Result<usize> {
            let s = self.0.get(off as usize..).unwrap_or(&[]);
            let n = s.len().min(buf.len());
            buf[..n].copy_from_slice(&s[..n]);
            Ok(n)
        }
    }

    /// A stand-in rewriter's output: the module as it is, with the tables the assembler needs.
    fn copied(req: &crate::adapters::RewriteRequest<'_>) -> Result<()> {
        let bytes = fs::read(req.src).unwrap();
        fs::write(
            req.out_dir.join(format!("{}.patched.bin", req.module)),
            bytes,
        )
        .unwrap();
        fs::write(
            req.out_dir.join(format!("{}.fixups.tsv", req.module)),
            "# TEXT_END\t0x4000\n",
        )
        .unwrap();
        fs::write(req.out_dir.join(format!("{}.gates.tsv", req.module)), "").unwrap();
        Ok(())
    }

    /// The Turbo pass changes the rewritten module, so toggling it changes the key (a cached non-Turbo rewrite is not served to a Turbo build, nor
    /// the reverse); off, the key is byte for byte what it was before Turbo existed.
    #[test]
    fn the_turbo_switch_is_in_the_rewrite_key() {
        let d = TempDir::new("rewrite-key-turbo");
        let src = d.join("main");
        write(&src, "MAIN-1");
        let key =
            |env: &[(&str, &str)]| rewrite_key(&ctx_with(&d, env), &src, "").unwrap().unwrap();
        let off = key(&[]);
        assert_eq!(key(&[(APPLE_SILICON_TURBO_ENV, "0")]), off);
        assert_eq!(key(&[(APPLE_SILICON_TURBO_ENV, "")]), off);
        let on = key(&[(APPLE_SILICON_TURBO_ENV, "1")]);
        assert_ne!(on, off);
        for v in ["on", "YES", " true "] {
            assert_eq!(key(&[(APPLE_SILICON_TURBO_ENV, v)]), on, "{v:?}");
        }
        let ctx = ctx_with(&d, &[]);
        assert_eq!(rewrite_key_with(&ctx, &src, "", true).unwrap().unwrap(), on);
        assert_ne!(
            rewrite_key_with(&ctx, &src, "d1", true).unwrap(),
            rewrite_key_with(&ctx, &src, "d1", false).unwrap()
        );
        // off: sha256("app_build=B1\0" + module), as before
        let mut h = Sha256::new();
        h.update(b"app_build=B1\0MAIN-1");
        assert_eq!(off, hex(&h.finalize()));
    }

    /// Baked cheats change `main`'s output: the cheat files are in its key, and only in its key.
    #[test]
    fn cheat_files_are_in_the_main_rewrite_key() {
        let d = TempDir::new("rewrite-key-cheats");
        let src = d.join("main");
        let sub = d.join("subsdk0");
        write(&src, "MAIN-1");
        write(&sub, "SUB-1");
        let profile_path = d.join("game.tsv");
        write(&profile_path, "title_id\t0100123456789000\n");
        let mut cfg = Config::new();
        cfg.set("app_build", "B1");
        cfg.set("profile", profile_path.to_str().unwrap());
        let ctx = Ctx::builder(d.path())
            .config(cfg)
            .env(Arc::new(MapEnv::with(&[])))
            .build();
        let key = |p: &Path| rewrite_key(&ctx, p, "").unwrap().unwrap();
        let (main0, sub0) = (key(&src), key(&sub));
        let gdir = ctx.docs.game_dir("0100123456789000");
        // an empty folder: no cheat, same key
        fs::create_dir_all(gdir.join("cheats-run")).unwrap();
        assert_eq!(key(&src), main0);
        write(
            gdir.join("cheats-run").join("0123456789abcdef.txt"),
            "[A]\n04000000 00001000 D503201F\n",
        );
        let main1 = key(&src);
        assert_ne!(main1, main0);
        write(
            gdir.join("cheats-run").join("0123456789abcdef.txt"),
            "[A]\n04000000 00001004 D503201F\n",
        );
        assert_ne!(key(&src), main1);
        assert_eq!(key(&sub), sub0, "non-main modules keep their key");
    }

    #[test]
    fn widescreen_aspect_reads_settings_tsv_and_env_overrides() {
        let d = TempDir::new("rewrite-key-aspect");
        let src = d.join("main");
        let sub = d.join("subsdk0");
        write(&src, "MAIN-1");
        write(&sub, "SUB-1");

        let profile_path = d.join("game.tsv");
        write(&profile_path, "title_id\t0100123456789000\n");
        let mut cfg = Config::new();
        cfg.set("app_build", "B1");
        cfg.set("profile", profile_path.to_str().unwrap());
        let ctx_plain = Ctx::builder(d.path())
            .config(cfg.clone())
            .env(Arc::new(MapEnv::with(&[])))
            .build();
        assert_eq!(widescreen_aspect(&ctx_plain), None);
        let key_off = rewrite_key(&ctx_plain, &src, "").unwrap().unwrap();
        let sub_key_off = rewrite_key(&ctx_plain, &sub, "").unwrap().unwrap();

        let settings_path = ctx_plain
            .docs
            .game_dir("0100123456789000")
            .join("settings.tsv");
        write(&settings_path, "fps\t60\nwidescreen_aspect\t16:10\n");
        assert_eq!(widescreen_aspect(&ctx_plain).as_deref(), Some("1.600000"));
        let key_16_10 = rewrite_key(&ctx_plain, &src, "").unwrap().unwrap();
        assert_ne!(key_16_10, key_off);
        assert_eq!(
            rewrite_key(&ctx_plain, &sub, "").unwrap().unwrap(),
            sub_key_off,
            "non-main modules must keep identical rewrite keys"
        );

        let ctx_spaced = Ctx::builder(d.path())
            .config(cfg.clone())
            .env(Arc::new(MapEnv::with(&[(
                "IBUILDER_WIDESCREEN_ASPECT",
                "16 : 10",
            )])))
            .build();
        assert_eq!(widescreen_aspect(&ctx_spaced).as_deref(), Some("1.600000"));
        assert_eq!(
            rewrite_key(&ctx_spaced, &src, "").unwrap().unwrap(),
            key_16_10
        );

        let ctx_env = Ctx::builder(d.path())
            .config(cfg.clone())
            .env(Arc::new(MapEnv::with(&[(
                "IBUILDER_WIDESCREEN_ASPECT",
                "21:9",
            )])))
            .build();
        assert_eq!(widescreen_aspect(&ctx_env).as_deref(), Some("2.333333"));
        let key_21_9 = rewrite_key(&ctx_env, &src, "").unwrap().unwrap();
        assert_ne!(key_21_9, key_16_10);
        assert_eq!(
            rewrite_key(&ctx_env, &sub, "").unwrap().unwrap(),
            sub_key_off
        );

        let ctx_env_off = Ctx::builder(d.path())
            .config(cfg.clone())
            .env(Arc::new(MapEnv::with(&[(
                "IBUILDER_WIDESCREEN_ASPECT",
                "off",
            )])))
            .build();
        assert_eq!(widescreen_aspect(&ctx_env_off), None);
        assert_eq!(
            rewrite_key(&ctx_env_off, &src, "").unwrap().unwrap(),
            key_off
        );

        let ctx_env_bad = Ctx::builder(d.path())
            .config(cfg)
            .env(Arc::new(MapEnv::with(&[(
                "IBUILDER_WIDESCREEN_ASPECT",
                "bogus",
            )])))
            .build();
        assert_eq!(widescreen_aspect(&ctx_env_bad), None);
        assert_eq!(
            rewrite_key(&ctx_env_bad, &src, "").unwrap().unwrap(),
            key_off
        );
    }

    #[test]
    fn do_rewrite_collects_and_rewrites_nros_and_writes_nro_tsv() {
        use crate::adapters::{Adapters, RewriteRequest, Rewriter, RomfsFile};
        use crate::ctx::View;

        struct StubRewriter {
            files: Vec<RomfsFile>,
        }
        impl Rewriter for StubRewriter {
            fn rewrite(&self, req: &RewriteRequest<'_>, _v: &View<'_>) -> Result<()> {
                copied(req)
            }
            fn romfs_files(&self, _romfs: &Path, _v: &View<'_>) -> Result<Option<Vec<RomfsFile>>> {
                Ok(Some(self.files.clone()))
            }
        }

        let d = TempDir::new("rewrite-nro-e2e");
        let exe_dir = d.join("extract/ExeFS");
        let romfs = d.join("extract/RomFS.img");
        write(exe_dir.join("main"), "MAIN-NSO");
        write(&romfs, "ROMFS-PLACEHOLDER");

        // Build a valid loose NRO + NRR v0 registering it
        let mut nro_bytes = vec![0xABu8; 0x200];
        nro_bytes[0x10..0x14].copy_from_slice(b"NRO0");
        nro_bytes[0x18..0x1c].copy_from_slice(&(0x200u32).to_le_bytes());
        let h: [u8; 32] = Sha256::digest(&nro_bytes).into();
        let mut nrr_bytes = vec![0u8; 0x350 + 32];
        nrr_bytes[..4].copy_from_slice(b"NRR0");
        nrr_bytes[0x340..0x344].copy_from_slice(&(0x350u32).to_le_bytes());
        nrr_bytes[0x344..0x348].copy_from_slice(&(1u32).to_le_bytes());
        nrr_bytes[0x350..0x370].copy_from_slice(&h);

        let files = vec![
            RomfsFile {
                path: ".nrr/game.nrr".into(),
                len: nrr_bytes.len() as u64,
                data: Arc::new(Mem(nrr_bytes)),
            },
            RomfsFile {
                path: "nro/mod.nro".into(),
                len: nro_bytes.len() as u64,
                data: Arc::new(Mem(nro_bytes.clone())),
            },
        ];

        let mut cfg = Config::new();
        cfg.set("exe_dir", exe_dir.to_str().unwrap());
        cfg.set("extract_out", d.join("extract").to_str().unwrap());
        cfg.set("romfs", romfs.to_str().unwrap());
        cfg.set("modules", "main");
        cfg.set("rewrite_cache", "0");

        let mut adapters = Adapters::unwired();
        adapters.rewriter = Arc::new(StubRewriter { files });

        let mut ctx = Ctx::builder(d.path())
            .config(cfg)
            .adapters(adapters)
            .build();
        let out = do_rewrite(&mut ctx).unwrap();
        assert!(out.join("main/main.patched.bin").is_file());
        assert!(out.join("nro0/nro0.patched.bin").is_file());
        assert_eq!(
            fs::read(out.join("nro0/nro0.patched.bin")).unwrap(),
            nro_bytes
        );
        assert_eq!(crate::nro::nro_names(&out), vec!["nro0".to_string()]);
        assert!(!out.join(".nro-raw").exists());
    }

    /// An add-on can hold a module the game registers (Breath of the Wild's Switch 2 upgrade: `libPorterDll` is in `aoc/3.img` alone).
    #[test]
    fn a_registered_nro_that_only_an_add_on_holds_is_rewritten() {
        use crate::View;
        use crate::adapters::{Adapters, Rewriter, RomfsFile};
        use sha2::{Digest, Sha256};

        /// the files of the game's image and of the add-on's, by the image's name
        struct ByImage(Vec<RomfsFile>, Vec<RomfsFile>);
        impl Rewriter for ByImage {
            fn rewrite(&self, req: &RewriteRequest<'_>, _v: &View<'_>) -> Result<()> {
                copied(req)
            }
            fn romfs_files(&self, romfs: &Path, _v: &View<'_>) -> Result<Option<Vec<RomfsFile>>> {
                Ok(Some(if romfs.ends_with("aoc/3.img") {
                    self.1.clone()
                } else {
                    self.0.clone()
                }))
            }
        }

        let d = TempDir::new("rewrite-dlc-nro");
        let extract = d.join("extract");
        write(extract.join("ExeFS/main"), "NSO0-MAIN");
        write(extract.join("RomFS.img"), "STUB");
        let profile = d.join("profile.tsv");
        write(&profile, "title_id\t04007EF00011E001\n");

        let mut nro = vec![0xABu8; 0x200];
        nro[0x10..0x14].copy_from_slice(b"NRO0");
        nro[0x18..0x1c].copy_from_slice(&(0x200u32).to_le_bytes());
        let mut nrr = vec![0u8; 0x350 + 32];
        nrr[..4].copy_from_slice(b"NRR0");
        nrr[0x340..0x344].copy_from_slice(&(0x350u32).to_le_bytes());
        nrr[0x344..0x348].copy_from_slice(&(1u32).to_le_bytes());
        nrr[0x350..0x370].copy_from_slice(&<[u8; 32]>::from(Sha256::digest(&nro)));
        let file = |path: &str, b: &[u8]| RomfsFile {
            path: path.into(),
            len: b.len() as u64,
            data: Arc::new(Mem(b.to_vec())),
        };

        let mut cfg = Config::new();
        cfg.set("exe_dir", extract.join("ExeFS").to_str().unwrap());
        cfg.set("extract_out", extract.to_str().unwrap());
        cfg.set("romfs", extract.join("RomFS.img").to_str().unwrap());
        cfg.set("modules", "main");
        cfg.set("rewrite_cache", "0");
        cfg.set("profile", profile.to_str().unwrap());

        let mut adapters = Adapters::unwired();
        adapters.rewriter = Arc::new(ByImage(
            vec![file(".nrr/AllDll.nrr", &nrr)],
            vec![file("nro/libPorterDll.nro", &nro)],
        ));
        let mut ctx = Ctx::builder(d.path())
            .config(cfg)
            .adapters(adapters)
            .build();
        write(
            ctx.docs.game_dir("04007EF00011E001").join("aoc/3.img"),
            "ADD-ON",
        );
        let out = do_rewrite(&mut ctx).unwrap();
        assert_eq!(crate::nro::nro_names(&out), vec!["nro0".to_string()]);
        assert_eq!(fs::read(out.join("nro0/nro0.patched.bin")).unwrap(), nro);
    }

    #[test]
    fn sibling_program_rewrites_its_romfs_nros() {
        use crate::View;
        use crate::adapters::{Adapters, Rewriter, RomfsFile};
        use sha2::{Digest, Sha256};

        struct PerRomfsRewriter {
            sib_romfs: PathBuf,
            sib_files: Vec<RomfsFile>,
        }
        impl Rewriter for PerRomfsRewriter {
            fn rewrite(&self, req: &RewriteRequest<'_>, _v: &View<'_>) -> Result<()> {
                copied(req)
            }
            fn romfs_files(&self, romfs: &Path, _v: &View<'_>) -> Result<Option<Vec<RomfsFile>>> {
                if romfs == self.sib_romfs {
                    Ok(Some(self.sib_files.clone()))
                } else {
                    Ok(Some(Vec::new()))
                }
            }
        }

        let d = TempDir::new("rewrite-sibling-nro");
        let extract = d.join("extract");
        let exe_dir = extract.join("ExeFS");
        let romfs0 = extract.join("RomFS.img");
        write(exe_dir.join("main"), "LAUNCHER-NSO");
        write(&romfs0, "ROMFS0");

        let sib_dir = extract.join("program/1");
        let sib_exe = sib_dir.join("ExeFS");
        let sib_romfs = sib_dir.join("RomFS.img");
        write(sib_exe.join("main"), "NSO0-SM64-MAIN");
        write(sib_exe.join("sdk"), "NSO0-SM64-SDK");
        write(&sib_romfs, "ROMFS1");
        write(
            extract.join("programs.txt"),
            "0\t010049900F546000\n1\t010049900F546001\n",
        );

        let mut nro_bytes = vec![0xCDu8; 0x200];
        nro_bytes[0x10..0x14].copy_from_slice(b"NRO0");
        nro_bytes[0x18..0x1c].copy_from_slice(&(0x200u32).to_le_bytes());
        let h: [u8; 32] = Sha256::digest(&nro_bytes).into();
        let mut nrr_bytes = vec![0u8; 0x350 + 32];
        nrr_bytes[..4].copy_from_slice(b"NRR0");
        nrr_bytes[0x340..0x344].copy_from_slice(&(0x350u32).to_le_bytes());
        nrr_bytes[0x344..0x348].copy_from_slice(&(1u32).to_le_bytes());
        nrr_bytes[0x350..0x370].copy_from_slice(&h);

        let sib_files = vec![
            RomfsFile {
                path: ".nrr/EmuAppNX64.nrr".into(),
                len: nrr_bytes.len() as u64,
                data: Arc::new(Mem(nrr_bytes)),
            },
            RomfsFile {
                path: "nro/EmuSystemJITPlugin.nro".into(),
                len: nro_bytes.len() as u64,
                data: Arc::new(Mem(nro_bytes.clone())),
            },
        ];

        let mut cfg = Config::new();
        cfg.set("exe_dir", exe_dir.to_str().unwrap());
        cfg.set("extract_out", extract.to_str().unwrap());
        cfg.set("romfs", romfs0.to_str().unwrap());
        cfg.set("modules", "main");
        cfg.set("rewrite_cache", "0");

        let mut adapters = Adapters::unwired();
        adapters.rewriter = Arc::new(PerRomfsRewriter {
            sib_romfs: sib_romfs.clone(),
            sib_files,
        });

        let mut ctx = Ctx::builder(d.path())
            .config(cfg)
            .adapters(adapters)
            .build();
        let out = do_rewrite(&mut ctx).unwrap();

        // Primary program has no NROs; sibling program 1 has nro0 rewritten and indexed in nro.tsv.
        assert!(crate::nro::nro_names(&out).is_empty());
        let p1_out = out.join("program/1");
        assert!(p1_out.join("main/main.patched.bin").is_file());
        assert!(p1_out.join("sdk/sdk.patched.bin").is_file());
        assert!(p1_out.join("nro0/nro0.patched.bin").is_file());
        assert_eq!(
            fs::read(p1_out.join("nro0/nro0.patched.bin")).unwrap(),
            nro_bytes
        );
        assert_eq!(crate::nro::nro_names(&p1_out), vec!["nro0".to_string()]);
        assert!(!p1_out.join(".nro-raw").exists());

        // Stage into flat_multi/p1 via make_flat and confirm nro.tsv + nro0.patched.bin land there.
        let p1_flat = d.join("flat_multi/p1");
        let linked =
            crate::assemble::make_flat(&p1_out, &p1_flat, &["main".to_string(), "sdk".to_string()])
                .unwrap();
        assert!(linked >= 10);
        assert!(p1_flat.join("nro.tsv").is_file());
        assert!(p1_flat.join("nro0.patched.bin").is_file());

        // with the cache, a second build takes every program's modules from it (a build that continues one stopped for its memory must not rewrite again), and a module
        // that changed is rewritten alone
        ctx.cfg.set("rewrite_cache", "1");
        ctx.cfg.set("app_build", "B1");
        let profile = d.join("profile.tsv");
        write(&profile, "title_id\t010049900F546000\n");
        ctx.cfg.set("profile", profile.to_str().unwrap());
        assert!(ctx.title_id().is_some());
        do_rewrite(&mut ctx).unwrap();
        ctx.rewrite_ran.clear();
        do_rewrite(&mut ctx).unwrap();
        assert_eq!(ctx.rewrite_ran, Vec::<String>::new());
        assert_eq!(
            fs::read(p1_out.join("sdk/sdk.patched.bin")).unwrap(),
            b"NSO0-SM64-SDK"
        );
        write(sib_exe.join("sdk"), "NSO0-SM64-SDK2");
        do_rewrite(&mut ctx).unwrap();
        assert_eq!(ctx.rewrite_ran, vec!["p1/sdk".to_string()]);
        assert_eq!(
            fs::read(p1_out.join("sdk/sdk.patched.bin")).unwrap(),
            b"NSO0-SM64-SDK2"
        );
    }
}
