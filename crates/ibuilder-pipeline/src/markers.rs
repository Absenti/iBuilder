//! The files the chain writes to talk to the next launch: the framework stamp, the boot-only request, the killed note, the continue request, the load-blocked
//! record (see `state` for the table and the readers).
//!
//! The boot-only request is consumed when the boot has come back, not when it is read (docs/DECISIONS.md trap 28). Two states, told apart by the first word of
//! the file: ARMED (nobody has tried it: a launch starts it by itself) and ATTEMPTED (a boot began from it and never came back: only a tap starts it again).

use crate::assemble::{EXPORT_ONLY_SIGNATURE, RELAXED_JIT_SIGNATURE};
use crate::ctx::Ctx;
use crate::state::BOOT_ONLY_ATTEMPTED;
use crate::timings::read_kv;
use crate::util::{MIB, utc_now_iso};
use std::collections::BTreeMap;
use std::fs;

/// `read_framework_stamp`: the stamp as a map (app_build, framework_id, game, built, content); empty when there is none.
pub fn read_framework_stamp(ctx: &Ctx) -> crate::config::Config {
    crate::config::Config::read(&ctx.docs.framework_stamp())
}

/// Records that THIS build of the app built and signed the framework, for which game. `app_build` is the build script's id; `framework_id`
/// (`GameAppBuild.FrameworkId`) is stamped beside it: an app update whose framework id is the same boots this framework without a rebuild
/// (`state::framework_matches`).
pub fn write_framework_stamp(ctx: &Ctx) {
    let build = ctx.cfg.get_or("app_build", "");
    if build.is_empty() {
        ctx.log("framework stamp: no app_build in the config, so the framework is left unstamped (it will read as stale)");
        return;
    }
    // `game` is the dump the extraction ran on; a chain-only run has none, and keeps the one already stamped.
    let game = match ctx.cfg.get_nonempty("game") {
        Some(g) => g.to_string(),
        None => read_framework_stamp(ctx).get_or("game", "").to_string(),
    };
    // content=: the update and DLC this build took (the app's GameAppUi.ContentSignature, handed over in the config): one added later shows as "rebuild to include it"
    let framework_id = ctx.cfg.get_or("framework_id", "");
    // shader_chain= / hyper_abi=: what a later app needs to boot this framework with its own engine instead of rebuilding it (`crate::previous_engine`)
    // (`signature=` stays the last line, as it always was)
    let mut text = framework_stamp_text(
        build,
        framework_id,
        &game,
        &utc_now_iso(),
        ctx.cfg.get_or("content", ""),
        false,
    ) + &engine_stamp_lines(
        ctx.cfg.get_or("shader_chain", ""),
        crate::previous_engine::HYPER_ABI_VERSION,
    );
    if ctx.cfg.get_or("shader_lib_pack", "") == "1" {
        text.push_str("shader_lib_pack=1\n"); // the app's word on the engine of this build (`shaderpack::lib_pack_asked`)
    }
    if ctx.export_only {
        text.push_str(&format!("signature={EXPORT_ONLY_SIGNATURE}\n"));
    } else if ctx.relaxed_jit {
        text.push_str(&format!("signature={RELAXED_JIT_SIGNATURE}\n"));
    }
    let path = ctx.docs.framework_stamp();
    match crate::util::write_atomic(&path, text.as_bytes()) {
        Ok(()) => ctx.log(&format!(
            "framework stamp: {} (app_build={build}{}, game={}){}",
            path.display(),
            if framework_id.is_empty() {
                String::new()
            } else {
                format!(", framework_id={framework_id}")
            },
            if game.is_empty() { "-" } else { &game },
            if ctx.export_only {
                format!(", signature={EXPORT_ONLY_SIGNATURE}: signed ad hoc, for export only")
            } else if ctx.relaxed_jit {
                format!(", signature={RELAXED_JIT_SIGNATURE}: signed ad hoc under JIT")
            } else {
                String::new()
            }
        )),
        Err(e) => ctx.log(&format!(
            "framework stamp: could not write {}: {e} -- the framework will read as stale",
            path.display()
        )),
    }
}

/// The stamp's text. `framework_id` (non-empty) adds `framework_id=` after `app_build=`; `export_only` (stage 4b signed the framework ad hoc: no identity on this install) adds
/// `signature=adhoc-export`; with neither, the stamp has exactly the four lines it always had.
pub fn framework_stamp_text(
    build: &str,
    framework_id: &str,
    game: &str,
    built: &str,
    content: &str,
    export_only: bool,
) -> String {
    let mut text = format!("app_build={build}\n");
    if !framework_id.is_empty() {
        text.push_str(&format!("framework_id={framework_id}\n"));
    }
    text.push_str(&format!("game={game}\nbuilt={built}\ncontent={content}\n"));
    if export_only {
        text.push_str(&format!("signature={EXPORT_ONLY_SIGNATURE}\n"));
    }
    text
}

/// The stamp lines that name the engine the framework was grafted onto: `shader_chain=` (when the config names one) and `hyper_abi=`. Appended after
/// [`framework_stamp_text`]'s lines, which stay as they were.
pub fn engine_stamp_lines(shader_chain: &str, hyper_abi: u32) -> String {
    let mut text = String::new();
    if !shader_chain.is_empty() {
        text.push_str(&format!("shader_chain={shader_chain}\n"));
    }
    text.push_str(&format!("hyper_abi={hyper_abi}\n"));
    text
}

/// The stamp of the framework on disk says it was signed ad hoc for export only (`signature=adhoc-export`).
pub fn stamp_is_export_only(stamp_path: &std::path::Path) -> bool {
    crate::config::Config::read(stamp_path).get_or("signature", "") == EXPORT_ONLY_SIGNATURE
}

/// The stamp of the framework on disk says it was signed ad hoc for export only (`signature=adhoc-export`).
pub fn framework_is_export_only(ctx: &Ctx) -> bool {
    stamp_is_export_only(&ctx.docs.framework_stamp())
}

/// The stamp of the framework on disk says it was signed ad hoc under JIT (`signature=adhoc-relaxed:jit`).
pub fn stamp_requires_jit(stamp_path: &std::path::Path) -> bool {
    crate::config::Config::read(stamp_path).get_or("signature", "") == RELAXED_JIT_SIGNATURE
}

/// The stamp of the framework on disk says it was signed ad hoc under JIT (`signature=adhoc-relaxed:jit`).
pub fn framework_requires_jit(ctx: &Ctx) -> bool {
    stamp_requires_jit(&ctx.docs.framework_stamp())
}

/// `boot_only_mark_attempted`: the boot is about to start: rewrite the request, in place, as `attempted`. It is not removed.
pub fn boot_only_mark_attempted(ctx: &Ctx) {
    let path = ctx.docs.boot_only();
    let text = format!(
        "{BOOT_ONLY_ATTEMPTED} pid {}: a boot started from this request and has not returned. A tap boots again; a launch does not\n",
        std::process::id()
    );
    if let Err(e) = crate::util::write_atomic(&path, text.as_bytes()) {
        ctx.log(&format!(
            "boot-only: could not mark the request attempted ({}): {e} -- it stays armed",
            path.display()
        ));
    }
}

/// `boot_only_consume`: the request is honoured (or can never be): remove it, and say why.
pub fn boot_only_consume(ctx: &Ctx, why: &str) {
    let path = ctx.docs.boot_only();
    match fs::remove_file(&path) {
        Ok(()) => ctx.log(&format!("Documents/gameapp.boot-only consumed: {why}")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => ctx.log(&format!(
            "boot-only: could not remove the request ({}): {e}",
            path.display()
        )),
    }
}

/// After a boot: a dlopen the sandbox refused ("file system sandbox blocked mmap()") means this install may not run code from Documents at all (a distribution
/// certificate). `Documents/gameapp.load-blocked` records it (the app then offers Export instead of Play) and the boot request is withdrawn, or the app would
/// start again in a loop. A boot that ran removes the marker. True when the load was refused that way.
pub fn note_boot_result(ctx: &Ctx, rc: i32) -> bool {
    if rc == 0 {
        let _ = fs::remove_file(ctx.docs.load_blocked());
        return false;
    }
    if rc != 3 {
        return false;
    }
    if !last_guest_run_refused(&ctx.docs.guest_log()) {
        return false;
    }
    let text = format!(
        "the dlopen of the built framework in Documents was refused by the sandbox ({}): this install's certificate does not let the app run code from Documents; export the game as an .ipa\n",
        utc_now_iso()
    );
    if let Err(e) = crate::util::write_atomic(&ctx.docs.load_blocked(), text.as_bytes()) {
        ctx.log(&format!("stage 5: could not write {}: {e} -- the app will not know this install cannot run a game from Documents", ctx.docs.load_blocked().display()));
    }
    boot_only_consume(
        ctx,
        "the sandbox refused the dlopen: this certificate cannot run a game from Documents",
    );
    ctx.log("stage 5: [RED] this install cannot run a game from Documents: the sandbox refused the dlopen (\"file system sandbox blocked mmap()\"). A distribution certificate (no get-task-allow) only runs code inside an app: the game is built and signed; use Export as .ipa (game settings) and install it as its own app");
    true
}

/// The line the guest log's every boot starts with (`sys::redirect::redirect_guest_output`).
pub const GUEST_RUN_BANNER: &str = "==== guest output, pid ";
/// What dyld says when the sandbox refuses to map the framework from Documents (a distribution certificate).
pub const SANDBOX_REFUSAL: &str = "sandbox blocked mmap";

/// Whether the LAST boot's section of the guest log (from its last `GUEST_RUN_BANNER` line; the whole file when it has none) says the sandbox refused the
/// dlopen. The log holds every boot of every game and is read from its end to the banner (`util::rfind_line`): a refusal of an EARLIER boot is not this one's.
/// False when the log cannot be read.
pub fn last_guest_run_refused(guest_log: &std::path::Path) -> bool {
    let found = crate::util::rfind_line(guest_log, |l| {
        if l.contains(SANDBOX_REFUSAL) {
            Some(true)
        } else if l.starts_with(GUEST_RUN_BANNER) {
            Some(false)
        } else {
            None
        }
    });
    matches!(found, Ok(Some((true, _))))
}

/// `note_killed_run`: the app found at launch that iOS ended the last build (`Documents/gameapp.killed`: the game, the last stage and the last memory line the killed
/// run left). Says so in this run's log, with those two lines, and takes the note away: this run is the answer to it. Returns the note.
pub fn note_killed_run(ctx: &Ctx) -> BTreeMap<String, String> {
    let note = read_kv(&ctx.docs.killed());
    if note.is_empty() {
        return note;
    }
    let game = note
        .get("game")
        .filter(|g| !g.is_empty())
        .map(|g| format!(" of {g}"))
        .unwrap_or_default();
    let sig = note
        .get("sig")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("SIGKILL"));
    if let Some(sig) = sig {
        ctx.log(&format!(
            "the previous build{game} was ended by signal {sig}"
        ));
    } else {
        ctx.log(&format!(
            "the previous build{game} was ended by iOS (the app was killed: no signal, nothing logged -- a memory kill)"
        ));
    }
    ctx.log(&format!(
        "  last stage reached: {}",
        note.get("stage")
            .filter(|s| !s.is_empty())
            .map(String::as_str)
            .unwrap_or("(unknown)")
    ));
    ctx.log(&format!(
        "  last memory line:   {}",
        note.get("mem")
            .filter(|s| !s.is_empty())
            .map(String::as_str)
            .unwrap_or("(none)")
    ));
    let _ = fs::remove_file(ctx.docs.killed());
    note
}

/// Stable identity of the container inputs (base file, optional update basename, sorted DLC basenames) so a
/// continuation note is ignored when an update or DLC was added/removed between stop and resume.
pub fn content_identity(ctx: &Ctx) -> String {
    let base = ctx.cfg.get_or("game", "").trim();
    let upd = ctx
        .cfg
        .get_nonempty("nsp_update")
        .and_then(|p| std::path::Path::new(p).file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "-".into());
    let mut dlcs: Vec<String> = ctx
        .cfg
        .get_or("nsp_dlc", "")
        .split('|')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .filter_map(|p| {
            std::path::Path::new(p)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
        })
        .collect();
    dlcs.sort();
    dlcs.dedup();
    let dlc = if dlcs.is_empty() {
        "-".into()
    } else {
        dlcs.join(",")
    };
    format!("base={base}|upd={upd}|dlc={dlc}")
}

/// Beside the extraction: which files it was read from ([`container_stamp`]). [`content_identity`] knows them by name only, and a file replaced by another version under the same name
/// was then built from the old one's extraction.
pub const CONTAINER_STAMP: &str = "container.stamp";

/// Name, size and time of each container file this build reads (the game, its update, its DLC), of the player's own DLC images (`aoc_dir`), and the program and version asked of a
/// `.nup`. `None` when the game's file cannot be looked at or is empty (« Optimiser le stockage » empties it once read): nothing to compare.
///
/// A stamp written before the images, and a dump's attached DLC, were in it differs once: that only makes a paused build read its files again.
fn container_stamp(ctx: &Ctx) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    let line = |p: &str| {
        let m = fs::metadata(p)
            .ok()
            .filter(|m| m.is_file() && m.len() > 0)?;
        let name = std::path::Path::new(p).file_name()?.to_string_lossy();
        Some(format!("{name}\t{}\t{}\n", m.len(), m.mtime()))
    };
    let dlcs = ctx.cfg.get_or("nsp_dlc", "").split('|');
    let base = ctx
        .cfg
        .get_nonempty("nsp")
        .or_else(|| ctx.cfg.get_nonempty("nup"));
    let mut out = match base {
        Some(base) => {
            let mut out = line(base)?;
            let mut others: Vec<String> = ctx
                .cfg
                .get_nonempty("nsp_update")
                .into_iter()
                .chain(dlcs)
                .filter_map(|p| line(p.trim()))
                .collect();
            others.sort();
            out.extend(others);
            for k in ["nup_program", "nup_version"] {
                out.push_str(&format!("{k}\t{}\n", ctx.cfg.get_or(k, "")));
            }
            out
        }
        // an unpacked dump: its folder, and the DLC containers attached beside it
        None => {
            let mut out = dump_stamp(std::path::Path::new(ctx.cfg.get_nonempty("dump")?))?;
            let mut others: Vec<String> = dlcs.filter_map(|p| line(p.trim())).collect();
            others.sort();
            out.extend(others);
            out
        }
    };
    if let Some(dir) = ctx.cfg.get_nonempty("aoc_dir") {
        let mut images: Vec<String> = fs::read_dir(dir)
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok()?.path().into_os_string().into_string().ok())
            .filter(|p| p.ends_with(".img"))
            .filter_map(|p| line(&p))
            .map(|l| format!("aoc_dir/{l}"))
            .collect();
        images.sort();
        out.extend(images);
    }
    Some(out)
}

/// The same of an unpacked dump folder, whose update and DLC are files put in it: each file's path in it, size and time. `None` when it cannot be listed or holds nothing.
fn dump_stamp(dump: &std::path::Path) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    let mut out = Vec::new();
    let mut dirs = vec![dump.to_path_buf()];
    while let Some(d) = dirs.pop() {
        for e in fs::read_dir(&d).ok()? {
            let e = e.ok()?;
            let (p, m) = (e.path(), e.metadata().ok()?); // of a link itself: never followed
            if m.is_dir() {
                dirs.push(p);
            } else if e.file_name() != ".DS_Store" {
                let rel = p.strip_prefix(dump).unwrap_or(&p).to_string_lossy();
                out.push(format!("{rel}\t{}\t{}\n", m.len(), m.mtime()));
            }
        }
    }
    out.sort();
    (!out.is_empty()).then(|| out.concat())
}

/// Stage 1 is about to read a container into `extract/`: what was there is no longer the file the stamp names.
pub fn drop_container_stamp(extract: &std::path::Path) {
    let _ = fs::remove_file(extract.join(CONTAINER_STAMP));
}

/// Stage 1 read the container into `extract/`: remember which one.
pub fn note_container(ctx: &Ctx, extract: &std::path::Path) {
    if let Some(s) = container_stamp(ctx)
        && let Err(e) = crate::util::write_atomic(&extract.join(CONTAINER_STAMP), s.as_bytes())
    {
        ctx.log(&format!(
            "stage 1: the container's stamp could not be written ({e})"
        ));
    }
}

/// `extract/` was read from the files this build names: false when one of them changed since. True without a stamp (an extraction from before it) or when the file cannot be looked at.
pub fn container_unchanged(ctx: &Ctx, extract: &std::path::Path) -> bool {
    let (Ok(was), Some(now)) = (
        fs::read_to_string(extract.join(CONTAINER_STAMP)),
        container_stamp(ctx),
    ) else {
        return true;
    };
    if was != now {
        ctx.log("stage 1: continuation ignored: the game's file, its update or its DLC changed since the build that stopped read them; read again");
    }
    was == now
}

/// `take_continue`: the build this one continues (`Documents/gameapp.continue.run`: the app renamed gameapp.continue, or gameapp.killed's Resume wrote it), taken away so
/// it is used once. Empty for a build that continues nothing, and for a note another game left (game A stopped for its shaders, then game B was started:
/// B's build would skip reading its container and build A's `extract/` under B's name).
pub fn take_continue(ctx: &Ctx) -> BTreeMap<String, String> {
    let mut note = BTreeMap::new();
    for path in [ctx.docs.continue_run(), ctx.docs.continue_file()] {
        let got = read_kv(&path);
        if !got.is_empty() && note.is_empty() {
            note = got;
        }
        let _ = fs::remove_file(&path);
    }
    let game = ctx.cfg.get_or("game", "");
    if let Some(other) = note.get("game").filter(|g| !g.is_empty())
        && !game.is_empty()
        && other != game
    {
        ctx.log(&format!(
            "a continue note of another game ({other}) is ignored: this build ({game}) reads its own container"
        ));
        return BTreeMap::new();
    }
    if let Some(prev_content) = note.get("content").filter(|c| !c.is_empty()) {
        let cur_content = content_identity(ctx);
        if *prev_content != cur_content {
            ctx.log(&format!(
                "a continue note has different inputs ({prev_content} vs {cur_content}): ignored, reading container again"
            ));
            return BTreeMap::new();
        }
    }
    if !note.is_empty() {
        ctx.log(&format!(
            "this build continues one that stopped at stage {} ({}): {}",
            note.get("stage").map(String::as_str).unwrap_or("?"),
            note.get("why").map(String::as_str).unwrap_or("resume"),
            note.get("game").map(String::as_str).unwrap_or("")
        ));
    }
    note
}

/// 2400 MiB: stage 3 wants this much left under the ceiling (1 GiB kept free + 3 translations).
pub const SHADER_RESTART_MIB: i64 = 2400;

/// `why=` of the note `restart_for_shaders` leaves.
pub const RESTART_WHY: &str = "memory between the rewrite and the shaders";

/// Gives the rewrite's memory back before stage 3, when stage 3 would not fit in what is left: only a new process has the rewrite's peak back (trap 71). iOS
/// cannot start the app again by itself, so the chain ends on purpose (`RESTART_RC`) after leaving `Documents/gameapp.continue`; the app notifies "Tap to
/// continue the build", and the next launch goes on from stage 3.
/// Only when ALL of these hold: the rewrite ran in this process, a device ceiling exists, less than `shader_restart_mib` is left, a new launch would have that
/// much, the whole rewrite is cached (or it would loop) and stage 3 would really translate shaders. Returns true when the chain should end now.
pub fn restart_for_shaders(ctx: &Ctx, rewrote_here: bool, launch_available: u64) -> bool {
    if ctx.cfg.get_or("shader_restart", "1") == "0"
        || !rewrote_here
        || ctx.cfg.get_nonempty("game").is_none()
    {
        return false;
    }
    let left = ctx.mem.mem().available;
    if left == 0 {
        return false; // no ceiling to read (a simulator, a Mac)
    }
    // Give the threads' memory back IN this process first (DECISIONS 82); restart only if that is not enough. (Rust's allocator has no such call: `release_mimalloc` is the documented
    // no-op there, `None`, and this block is skipped.)
    let need = crate::util::mib_bytes(ctx.cfg.int_or("shader_restart_mib", SHADER_RESTART_MIB));
    let mut left = left;
    if left < need
        && crate::memory::release_mimalloc("before-restart-check", &*ctx.log, &*ctx.mem).is_some()
    {
        left = ctx.mem.mem().available;
        ctx.log(&format!(
            "stage 3 shaders: {} MiB left after giving the allocator's memory back ({} needed)",
            left / MIB,
            need / MIB
        ));
    }
    if left >= need {
        ctx.log(&format!(
            "stage 3 shaders: {} MiB left after the rewrite, {} needed: no restart",
            left / MIB,
            need / MIB
        ));
        return false;
    }
    if launch_available < need {
        ctx.log(&format!(
            "stage 3 shaders: {} MiB left after the rewrite ({} needed), but a new launch would not have more ({} MiB at launch): no restart",
            left / MIB,
            need / MIB,
            launch_available / MIB
        ));
        return false;
    }
    if !crate::rewrite::rewrite_is_cached(ctx) || !crate::shaders::shaders_will_build(ctx) {
        return false;
    }
    let text = format!(
        "game={}\nstage=3\nwhy={RESTART_WHY}\nat={}\nleft_mib={}\ncontent={}\n",
        ctx.cfg.get_or("game", ""),
        utc_now_iso(),
        left / MIB,
        content_identity(ctx)
    );
    if let Err(e) = crate::util::write_atomic(&ctx.docs.continue_file(), text.as_bytes()) {
        ctx.log(&format!("stage 3 shaders: the restart request could not be written ({e}): stage 3 runs in this process"));
        return false;
    }
    ctx.log(&format!(
        "stage 3 shaders: only {} MiB left after the rewrite ({} needed; a new launch has {}): the rewrite's memory cannot be handed back inside this process. The app closes and the next launch continues from stage 3 (Documents/gameapp.continue)",
        left / MIB,
        need / MIB,
        launch_available / MIB
    ));
    true
}

/// `Documents/pipeline.boot`: what stage 5 needs (the signed framework, the patched dir, the modules, the profile, the RomFS), one per line.
pub fn write_pipeline_boot(
    ctx: &Ctx,
    framework: &str,
    flat: &str,
    modules: &str,
    profile: &str,
    romfs: &str,
) {
    let text = [framework, flat, modules, profile, romfs].join("\n") + "\n";
    if let Err(e) = crate::util::write_atomic(&ctx.docs.pipeline_boot(), text.as_bytes()) {
        ctx.log(&format!(
            "stage 5: could not write {}: {e}",
            ctx.docs.pipeline_boot().display()
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::note_killed_run;
    use crate::ctx::Ctx;
    use crate::log::MemLog;
    use crate::testutil::{TempDir, write};
    use std::sync::Arc;

    #[test]
    fn note_killed_run_reports_signal_instead_of_memory_kill() {
        let d = TempDir::new("killed-sig");
        let log = Arc::new(MemLog::default());
        let ctx = Ctx::builder(d.path()).log(log.clone()).build();
        write(
            ctx.docs.killed(),
            "game=ELDEN RING\nstage=stage 3\nsig=SIGBUS\n",
        );
        let note = note_killed_run(&ctx);
        assert_eq!(note.get("sig").map(String::as_str), Some("SIGBUS"));
        assert!(log.contains("SIGBUS"), "{:?}", log.lines());
        assert!(!log.contains("memory kill"), "{:?}", log.lines());
        assert!(!log.contains("no signal"), "{:?}", log.lines());

        // Without sig=, the existing memory-kill wording stays.
        let log2 = Arc::new(MemLog::default());
        let ctx2 = Ctx::builder(d.path()).log(log2.clone()).build();
        write(ctx2.docs.killed(), "game=ELDEN RING\nstage=stage 3\n");
        note_killed_run(&ctx2);
        assert!(log2.contains("memory kill"), "{:?}", log2.lines());
    }
}
