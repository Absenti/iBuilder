//! Stage 2: the rewrite of each module, with the cache (`rewrite_key`, `rewrite_cache_dir`, `do_rewrite`, `rewrite_is_cached`).
//!
//! A module whose `rewrite_key` matches the one cached in `Documents/games/<id>/rewrite-cache/<m>` is taken from there (about 150 s for a large main on the phone with the
//! CPython rewriter: every repeat of the chain, after a failure or a heap-check-free rebuild, paid it again). The key: the module's bytes, this build of the app (the rewriter and
//! the engine come with it), the game's profile tables (the heap check edits them) and the digest of the exefs patches of the enabled mods that name the module (`mods.plan`; "" adds
//! nothing, so a game without mods keeps its cache).

use crate::adapters::RewriteRequest;
use crate::ctx::Ctx;
use crate::error::{PipelineError, Result};
use crate::memory::{release_memory, rewrite_jobs_now};
use crate::mods::{finish_rewrite, mods_plan};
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
/// the rewriter's code is part of it, so the same id and the same inputs give byte-identical output, and an app update that keeps the framework id keeps the cache too), else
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

/// Whether `IBUILDER_APPLE_SILICON_TURBO` turns the Turbo pass on: `1`, `on`, `yes` or `true` (any case), as the rewrite adapter parses it.
pub fn apple_silicon_turbo(ctx: &Ctx) -> bool {
    ctx.env.get(APPLE_SILICON_TURBO_ENV).is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "on" | "yes" | "true"
        )
    })
}

/// `rewrite_key(cfg, src, mods_digest)`: what a module's rewrite depends on. `Ok(None)` (no caching) without a `framework_id` or an `app_build` (`rewriter_version`).
/// `mods_digest` is the digest `mods.plan` made for this module ("" for none: the key is then what it was before mods existed). The Turbo pass changes the output, so it is
/// in the key when on (`turbo=1`); off, the key is what it was before Turbo existed.
pub fn rewrite_key(ctx: &Ctx, src: &Path, mods_digest: &str) -> std::io::Result<Option<String>> {
    rewrite_key_with(ctx, src, mods_digest, apple_silicon_turbo(ctx))
}

fn parse_widescreen_aspect(raw: &str) -> Option<f64> {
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
    let raw = if let Some(raw) = ctx.env.get("IBUILDER_WIDESCREEN_ASPECT") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            trimmed.to_string()
        } else {
            String::new()
        }
    } else {
        String::new()
    };
    if !raw.is_empty() {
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

/// [`rewrite_key`] with the Turbo switch given instead of read from the environment.
pub fn rewrite_key_with(
    ctx: &Ctx,
    src: &Path,
    mods_digest: &str,
    turbo: bool,
) -> std::io::Result<Option<String>> {
    let Some((label, version)) = rewriter_version(ctx) else {
        return Ok(None);
    };
    let mut h = Sha256::new();
    h.update(label.as_bytes());
    h.update(b"=");
    h.update(version.as_bytes());
    h.update(b"\0");
    if !mods_digest.is_empty() {
        h.update(b"mods=");
        h.update(mods_digest.as_bytes());
        h.update(b"\0");
    }
    if turbo {
        h.update(b"turbo=1\0");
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
    let mut f = fs::File::open(src)?;
    let mut buf = vec![0u8; 1 << 22];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    if let Some(tid) = ctx.title_id()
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
    let modplan = mods_plan(ctx, &exe_dir, &modules, false)?;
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
        let mut src = src;
        if let (Some(entry), Some(host), Some(tid)) =
            (entry_of(m), ctx.adapters.mods.clone(), ctx.title_id())
            && let Some(p) = host
                .apply_module(ctx.docs.root(), &tid, &exe_dir, m, entry, &*ctx.log)
                .map_err(|f| PipelineError::failed(format!("mods: {f}")))?
        {
            src = p;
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
        let rewriter = ctx.adapters.rewriter.clone();
        if let Err(e) = rewriter.rewrite(
            &RewriteRequest {
                src: &src,
                out_dir: &sub,
                module: m,
                jobs,
                target_aspect: target_aspect.as_deref(),
                arm32: is_arm32,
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
    finish_rewrite(ctx)?;
    Ok(out_dir)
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
}
