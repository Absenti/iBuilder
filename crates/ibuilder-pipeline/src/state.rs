//! The run/resume/boot-only state machine. In the Python/C# app it was spread over `gameapp_pipeline.py` (the request files), `GameAppMain.cs` (the launch path,
//! `BeginRun`/`Finish`, `AutoRunFromArgs`, `ReportInterruptedRunIfAny`), `GameAppResume.cs` (`RecordKilledBuild`, `StartContinuedBuild`, `RestartForStage3`) and
//! `GameAppUi.cs` (`ClassifyBootRequest`, `ClassifyFramework`, `ClassifyPreviousRun`, `LastRunLine`). It is one pure-ish module here: every decision is a function of the files
//! in `Documents` and a few facts the UI passes in, and returns what to do plus the lines to put in the screen's log.
//!
//! The files (docs/DECISIONS.md traps 18-21, 28, 74, 75):
//!
//! | file | written by | meaning |
//! |---|---|---|
//! | `gameapp.running` | `begin_run` | a run began and has not finished; present at launch = the previous run was interrupted |
//! | `gameapp.args` | the picker / a harness | a ONE-SHOT request (renamed to `.done` the moment it is honoured, wherever the run was started from) |
//! | `gameapp.boot-only` | the chain / `begin_run` | "boot the framework that is already built": ARMED (a launch starts it by itself) or ATTEMPTED (a boot began from it and never came back: only a tap boots again) |
//! | `gameapp.stage` | the chain | the one-line current step |
//! | `gameapp.killed` | `report_interrupted_run` | iOS ended a BUILD (memory): the library offers Resume |
//! | `gameapp.continue` / `.run` | the chain / the app | the chain ended on purpose before stage 3 (result 75); the next launch continues it |
//! | `gameapp.framework` | the chain, after signing | which build of the app (and which framework id) built the framework on disk, for which game |

use crate::layout::Docs;
use crate::stage::stage_number;
use crate::timings::read_kv;
use crate::util::{is_file, read_text, utc_iso};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

pub const BOOT_ONLY_ATTEMPTED: &str = "attempted";
/// The pipeline's result when it ends the chain on purpose to be restarted (`RESTART_RC`, EX_TEMPFAIL).
pub const RESTART_RC: i32 = 75;

// ---- classification (GameAppUi) -----------------------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BootRequestState {
    None,
    Armed,
    Attempted,
}

/// `ClassifyBootRequest`: `exists` is whether the file is there; `content` what it says, `None` when it could not be read. An unreadable request is treated as
/// attempted: the safe reading, which never starts anything by itself.
pub fn classify_boot_request(exists: bool, content: Option<&str>) -> BootRequestState {
    if !exists {
        return BootRequestState::None;
    }
    match content {
        None => BootRequestState::Attempted,
        Some(c) if c.starts_with(BOOT_ONLY_ATTEMPTED) => BootRequestState::Attempted,
        Some(_) => BootRequestState::Armed,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrameworkStamp {
    pub app_build: String,
    /// `framework_id=`: the build script's FRAMEWORK ID of the app that built it (a hash of only what shapes a built framework and its boot: the host, the stage crates, the
    /// tables, the shader chain; scripts/lib-hash.sh `framework_id_listing`). `None` for a stamp written before it existed.
    pub framework_id: Option<String>,
    pub game: String,
    pub content: Option<String>,
    /// `signature=adhoc-export`: stage 4b signed the framework ad hoc (no identity on this install): built for export only, never booted here
    pub export_only: bool,
    /// `shader_chain=`: the shader chain of the library stage 3 built for this framework (the chain of the host it was grafted onto). `None` for a stamp written before it
    /// existed: `crate::previous_engine` then reads the chain from the game's pack.
    pub shader_chain: Option<String>,
    /// `hyper_abi=`: `HYPER_ABI_VERSION` (`contracts/hyper_abi.h`) of the app that built it: the interface between the app and the host inside the framework. `None` for a stamp
    /// written before it existed (the version was 1 from the first commit until this line was added).
    pub hyper_abi: Option<u32>,
}

/// `ParseFrameworkStamp`: `key=value` lines (app_build, framework_id, game, content). `None` when there is no stamp or it names no build.
pub fn parse_framework_stamp(content: Option<&str>) -> Option<FrameworkStamp> {
    let content = content?;
    let (mut build, mut game, mut built, mut export_only) = (None, None, None, false);
    let mut framework_id = None;
    let (mut shader_chain, mut hyper_abi) = (None, None);
    for raw in content.split('\n') {
        let line = raw.trim();
        let Some(eq) = line.find('=').filter(|&i| i > 0) else {
            continue;
        };
        let (key, value) = (line[..eq].trim(), line[eq + 1..].trim().to_string());
        match key {
            "app_build" => build = Some(value),
            "framework_id" => framework_id = Some(value).filter(|v| !v.is_empty()),
            "game" => game = Some(value),
            "content" => built = Some(value),
            "signature" => export_only = value == crate::assemble::EXPORT_ONLY_SIGNATURE,
            "shader_chain" => shader_chain = Some(value).filter(|v| !v.is_empty()),
            // a value that is not a number is not a version this app knows: u32::MAX matches no app
            "hyper_abi" => hyper_abi = Some(value.parse().unwrap_or(u32::MAX)),
            _ => {}
        }
    }
    match build {
        Some(b) if !b.is_empty() => Some(FrameworkStamp {
            app_build: b,
            framework_id,
            game: game.unwrap_or_default(),
            content: built,
            export_only,
            shader_chain,
            hyper_abi,
        }),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameworkState {
    None,
    Fresh,
    Stale,
}

/// Whether a framework stamped `stamp_build` / `stamp_framework_id` is THIS app's to boot without a rebuild. The rule (the app's `GameAppUi.FrameworkMatches` is the same):
/// - the stamp names a framework id and so does this app: they must be equal; the app's own build id does not matter (an app update that changed nothing a built framework
///   depends on -- only the C# app, the shader crates, the docs -- keeps every built game playable: "Play", no rebuild);
/// - else (a stamp from before framework ids, or a caller that has none): the app build ids must be equal, as before. An empty id on this side never matches.
///
/// A different framework id is always a rebuild: the host or a stage crate changed, and booting the old framework would run the old host and rewrite.
pub fn framework_matches(
    stamp_build: &str,
    stamp_framework_id: &str,
    current_build: &str,
    current_framework_id: &str,
) -> bool {
    if !current_framework_id.is_empty() && !stamp_framework_id.is_empty() {
        return stamp_framework_id == current_framework_id;
    }
    !current_build.is_empty() && stamp_build == current_build
}

/// `ClassifyFramework`: `on_disk`: the framework and the extraction it boots from are both there. A framework with no usable stamp is STALE, not fresh: it predates
/// builds being tracked, and the safe reading of "I cannot tell who built this" is "not this build". The comparison is the build id only (see `classify_framework_id`).
pub fn classify_framework(
    on_disk: bool,
    stamp_content: Option<&str>,
    current_build: &str,
) -> FrameworkState {
    classify_framework_id(on_disk, stamp_content, current_build, "")
}

/// `ClassifyFramework` with this app's framework id: FRESH when `framework_matches` says the framework on disk is this app's (its framework id, or for an older stamp its build id).
pub fn classify_framework_id(
    on_disk: bool,
    stamp_content: Option<&str>,
    current_build: &str,
    current_framework_id: &str,
) -> FrameworkState {
    if !on_disk {
        return FrameworkState::None;
    }
    match parse_framework_stamp(stamp_content) {
        Some(s)
            if framework_matches(
                &s.app_build,
                s.framework_id.as_deref().unwrap_or(""),
                current_build,
                current_framework_id,
            ) =>
        {
            FrameworkState::Fresh
        }
        _ => FrameworkState::Stale,
    }
}

/// How a run that left `Documents/gameapp.running` behind actually ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviousRun {
    /// its boot ran to the time limit, the shim signalled itself, and the guest's graceful exit finished
    DesignedEnd,
    /// the same clean end, ordered by the player with "Quit game"
    PlayerEnd,
    /// the time limit fired but the guest never logged `graceful exit done`: not a clean end, and not to be hidden
    DesignedEndWithoutCleanExit,
    /// the shim named a fatal signal before re-raising
    FaultInGuest,
    /// nothing says how it ended
    KilledOrUnknown,
    /// the GAME ended itself: the guest called `svcExitProcess` (the engine's `received svcExitProcess: graceful exit`) or asked to be started again (`received oe::RestartProgram: …`),
    /// not the player's Quit, not the time limit, not a fault.
    /// Often a service the host does not emulate yet: the guest log's last calls say which.
    GuestExit,
}

/// The guest log's last exit-cause line (`[dm] received <cause>: graceful exit`): `svcExitProcess` when the game ended itself, `SIGTERM` when the shim ended it. The log appends the
/// guest's own output after the exit, so the cause is not its last line. Without one, the last `[dm] CRASH sig=` line (`is_crash_line`): the engine's handler took the signal, so the
/// shim wrote nothing in the chain log. An exit the guest logged wins over it: a fault while the process is being torn down is not how the game ended.
pub fn last_exit_cause<S: AsRef<str>>(guest_lines: &[S]) -> Option<String> {
    let last = |want: fn(&str) -> bool| {
        guest_lines
            .iter()
            .rev()
            .map(|l| l.as_ref())
            .find(|l| want(l))
    };
    last(is_exit_line)
        .or_else(|| last(is_crash_line))
        .map(|l| l.trim().to_string())
}

fn is_exit_line(l: &str) -> bool {
    l.contains("received ") && l.contains(": graceful exit")
}

/// The engine's own signal handler: `[dm] CRASH sig=11 addr=… pc=… lr=…`.
fn is_crash_line(l: &str) -> bool {
    l.contains("[dm] CRASH sig=")
}

/// [`last_exit_cause`] for the LAST boot's section of a guest log (`GUEST_RUN_BANNER` to the end; the
/// whole file when it has none), read from its end (`util::rfind_line`). The log is opened `O_APPEND`
/// and holds every boot of every game: a cause written by an EARLIER run must never classify this one
/// (a game that exited itself once, then got killed by jetsam, would read as "it exited itself" — no
/// interruption banner, no diagnosis, and `Store::reconcile` would not count the failed start).
/// The banner precedes a run's `[dm]` lines (`log::FileLog::open` writes it when the run's log opens),
/// so the scan stops there. `None` when the last section holds no cause (or the log cannot be read).
pub fn last_exit_cause_of(guest_log: &Path) -> Option<String> {
    let mut crash = None;
    let found = crate::util::rfind_line(guest_log, |l| {
        if is_exit_line(l) {
            return Some(Some(l.trim().to_string()));
        }
        if l.starts_with(crate::markers::GUEST_RUN_BANNER) {
            return Some(None); // this run starts here: nothing of it lies before the banner
        }
        if crash.is_none() && is_crash_line(l) {
            crash = Some(l.trim().to_string());
        }
        None
    });
    found.ok()?.and_then(|(line, _)| line).or(crash)
}

/// `LastRunLine`: the last line of `gameapp.chain.log` that belongs to the PREVIOUS run. The launch constructor writes its census and reservation lines into the same
/// file at the start of THIS process, so at report time they sit at the end of the file, after the line that says how the previous run ended.
pub fn last_run_line<S: AsRef<str>>(lines: &[S]) -> String {
    for line in lines.iter().rev() {
        let line = line.as_ref();
        if !is_run_line(line) {
            continue;
        }
        return line.to_string();
    }
    "(none)".to_string()
}

/// A line `last_run_line` takes: not blank, not one of this launch's own census lines, and not one of the app's own (`[app] …`, `RunJournal.app`): the app writes its
/// compatibility report there at every launch, before the previous run is judged, and a heartbeat during a run. Neither says how a run ended.
fn is_run_line(line: &str) -> bool {
    !(line.trim().is_empty()
        || line.starts_with("[gameapp] as-census ")
        || line.starts_with("[gameapp] as-reserve:")
        || line.starts_with("[app] "))
}

/// `ClassifyPreviousRun`: `stage_line` is `gameapp.stage`, `chain_last` the `last_run_line` of the chain log, `guest_last` the last line of `gameapp.guest.log`.
/// Only a run that reached the boot can have ended at its time limit, so an older run's time-limit line never excuses a run that died earlier.
pub fn classify_previous_run(
    stage_line: Option<&str>,
    chain_last: Option<&str>,
    guest_last: Option<&str>,
) -> PreviousRun {
    classify_previous_run_exit(stage_line, chain_last, guest_last, None)
}

/// The same, with the guest log's `last_exit_cause` (`exit_cause`): a run whose guest called `svcExitProcess` and that the player did not end, the time limit did not end and no fault
/// ended is `GuestExit`; one whose cause is the engine's `[dm] CRASH sig=` line is `FaultInGuest`. `guest_last` naming either counts as that cause too.
pub fn classify_previous_run_exit(
    stage_line: Option<&str>,
    chain_last: Option<&str>,
    guest_last: Option<&str>,
    exit_cause: Option<&str>,
) -> PreviousRun {
    let Some(stage) = stage_line else {
        return PreviousRun::KilledOrUnknown;
    };
    if !stage.contains("booting the guest") {
        return PreviousRun::KilledOrUnknown;
    }
    let clean = guest_last
        .map(|g| g.contains("graceful exit done"))
        .unwrap_or(false);
    if let Some(c) = chain_last {
        // The player's Quit: `ibuilder_quit_game` logs this line before it signals the process.
        if c.contains("the player ended the game") {
            return if clean {
                PreviousRun::PlayerEnd
            } else {
                PreviousRun::DesignedEndWithoutCleanExit
            };
        }
        // "boot time limit N s reached" and "the boot ran to its time limit, the designed end" are the shim's two lines; "boot time limit of N s disarmed" is the OTHER
        // case (the boot returned first, no signal was sent).
        if c.contains("time limit") && !c.contains("disarmed") {
            return if clean {
                PreviousRun::DesignedEnd
            } else {
                PreviousRun::DesignedEndWithoutCleanExit
            };
        }
        if c.contains("received SIG") {
            return PreviousRun::FaultInGuest;
        }
    }
    // `oe::RestartProgram` / `oe::RequestToRelaunchApplication` / `oe::ExecuteProgram` (hle_oe.c): the game asked to be started again, through the same graceful exit (C-2.2)
    let guest_exit = |l: &str| l.contains("received svcExitProcess") || l.contains("received oe::");
    if exit_cause.map(guest_exit).unwrap_or(false) || guest_last.map(guest_exit).unwrap_or(false) {
        return PreviousRun::GuestExit;
    }
    // the engine's handler took the signal: the chain log stops at the boot call, only the guest log says it
    if exit_cause.map(is_crash_line).unwrap_or(false)
        || guest_last.map(is_crash_line).unwrap_or(false)
    {
        return PreviousRun::FaultInGuest;
    }
    PreviousRun::KilledOrUnknown
}

// ---- small readers --------------------------------------------------------------------------------------------------------------------------

/// `LastLine`: the last non-blank line of a log, "(none)" when the file is missing or empty. Read from the end (`last_line_where`), not whole.
pub fn last_line(path: &Path) -> String {
    crate::util::last_line_where(path, |l| !l.trim().is_empty())
        .ok()
        .flatten()
        .unwrap_or_else(|| "(none)".to_string())
}

/// `LastMatching`: the last line of a log that contains `needle`, "(none)" otherwise. Read from the end (`last_line_where`), not whole.
pub fn last_matching(path: &Path, needle: &str) -> String {
    crate::util::last_line_where(path, |l| l.contains(needle))
        .ok()
        .flatten()
        .unwrap_or_else(|| "(none)".to_string())
}

/// `last_run_line` of a log file, read from the end (`last_line_where`), not whole.
pub fn last_run_line_of(path: &Path) -> String {
    crate::util::last_line_where(path, is_run_line)
        .ok()
        .flatten()
        .unwrap_or_else(|| "(none)".to_string())
}

/// `KeyOf`: the value of `key=` in a small state file's text.
pub fn key_of(text: &str, key: &str) -> String {
    for line in text.split('\n') {
        if let Some(at) = line.find('=').filter(|&i| i > 0)
            && line[..at].trim() == key
        {
            return line[at + 1..].trim().to_string();
        }
    }
    String::new()
}

/// An ISO-8601 time stamp ("2026-11-19T10:00:00.1234567Z", or with a `+hh:mm` offset) as seconds since the epoch.
pub fn parse_iso_secs(s: &str) -> Option<f64> {
    let s = s.trim();
    let (date, rest) = s.split_once('T')?;
    let mut dp = date.split('-');
    let (y, m, d): (i64, i64, i64) = (
        dp.next()?.parse().ok()?,
        dp.next()?.parse().ok()?,
        dp.next()?.parse().ok()?,
    );
    let (time, off) = if let Some(t) = rest.strip_suffix('Z') {
        (t, 0i64)
    } else if let Some(i) = rest.rfind(['+', '-']) {
        let (t, o) = rest.split_at(i);
        let sign = if o.starts_with('-') { -1 } else { 1 };
        let mut op = o[1..].split(':');
        let (oh, om): (i64, i64) = (
            op.next()?.parse().ok()?,
            op.next().unwrap_or("0").parse().ok()?,
        );
        (t, sign * (oh * 3600 + om * 60))
    } else {
        (rest, 0)
    };
    let mut tp = time.split(':');
    let (hh, mm): (i64, i64) = (tp.next()?.parse().ok()?, tp.next()?.parse().ok()?);
    let sec: f64 = tp.next().unwrap_or("0").parse().ok()?;
    // days from civil
    let (yy, mp) = if m <= 2 { (y - 1, m + 9) } else { (y, m - 3) };
    let era = yy.div_euclid(400);
    let yoe = yy.rem_euclid(400);
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some((days * 86_400 + hh * 3600 + mm * 60 - off) as f64 + sec)
}

fn mtime_f(p: &Path) -> Option<f64> {
    fs::metadata(p)
        .ok()?
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs_f64())
}

// ---- the run marker -----------------------------------------------------------------------------------------------------------------------------

/// `Documents/gameapp.running`: "<start time> pid <pid>\ngame=<file>[\nbootonly=1]". Its presence at launch means the run never finished.
pub fn write_run_marker(
    docs: &Docs,
    game: &str,
    boot_only: bool,
    pid: u32,
    now_micros: i64,
) -> std::io::Result<()> {
    let secs = now_micros.div_euclid(1_000_000);
    let frac = now_micros.rem_euclid(1_000_000);
    let started = utc_iso(secs).trim_end_matches('Z').to_string() + &format!(".{frac:06}0Z");
    // tmp + rename (`write_atomic`): the next launch reads this file to say what was interrupted, and a kill in the middle of a plain write left it with no `started` / `game` / `bootonly`
    crate::util::write_atomic(
        &docs.running(),
        format!(
            "{started} pid {pid}\ngame={game}{}",
            if boot_only { "\nbootonly=1" } else { "" }
        )
        .as_bytes(),
    )
}

/// The marker removed: the run finished (or ended by design).
pub fn clear_run_marker(docs: &Docs) {
    let _ = fs::remove_file(docs.running());
}

// ---- the one-shot request (gameapp.args) ----------------------------------------------------------------------------------------------------------

/// What a `gameapp.args` asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunRequest {
    /// `chain-only`: skip the extraction, chain on the files already in `Documents/extract`
    ChainOnly,
    /// `boot-only`: the framework is built and signed; boot it in a process that rewrote nothing
    BootOnly,
    /// the extraction argv: `<keys> <base.nsp> <update|-> <out dir> [flags]`, every path re-anchored under the CURRENT Documents (an app reinstall gives the container a new UUID)
    Extraction {
        keys: PathBuf,
        base: PathBuf,
        update: Option<PathBuf>,
        out: PathBuf,
        flag: String,
        re_resolved: bool,
    },
}

/// `ResolveUnderDocuments`: anything remembered across launches is a hint -- only the last path component is kept -- never a path to trust.
pub fn resolve_under_documents(docs: &Docs, hint: &str) -> String {
    if hint.is_empty() || hint == "-" {
        return hint.to_string();
    }
    let name = hint.trim_end_matches('/').rsplit('/').next().unwrap_or("");
    docs.join(name).to_string_lossy().into_owned()
}

/// `ConsumeArgs`: rename the one-shot request aside (kept as evidence, `gameapp.args.done`) so no relaunch can run it again; fall back to deleting it.
pub fn consume_args(docs: &Docs) {
    let (a, d) = (docs.args(), docs.args_done());
    if fs::rename(&a, &d).is_err() {
        let _ = fs::remove_file(&a);
    }
}

/// `AutoRunFromArgs`: read the request, consume it (one-shot: used once, then it cannot fire again), and parse it. `Err` carries the line for the screen's log.
pub fn read_args_request(docs: &Docs) -> Result<RunRequest, String> {
    let text = fs::read(docs.args()).map_err(|e| format!("gameapp.args: {e}"))?;
    let text = String::from_utf8_lossy(&text).into_owned();
    let lines: Vec<&str> = text.lines().filter(|l| !l.is_empty()).collect();
    consume_args(docs);
    if lines.len() == 1 && lines[0] == "chain-only" {
        return Ok(RunRequest::ChainOnly);
    }
    if lines.len() == 1 && lines[0] == "boot-only" {
        return Ok(RunRequest::BootOnly);
    }
    if lines.len() >= 5 {
        let r = |h: &str| resolve_under_documents(docs, h);
        let (keys, base, out) = (r(lines[0]), r(lines[1]), r(lines[3]));
        let update = if lines[2] == "-" {
            None
        } else {
            Some(PathBuf::from(r(lines[2])))
        };
        let re_resolved = keys != lines[0] || base != lines[1] || out != lines[3];
        return Ok(RunRequest::Extraction {
            keys: keys.into(),
            base: base.into(),
            update,
            out: out.into(),
            flag: lines[4].to_string(),
            re_resolved,
        });
    }
    Err(format!(
        "gameapp.args has {} lines; expected the extraction argv (5 lines) or 'chain-only'",
        lines.len()
    ))
}

/// What `BeginRun` does to the files before a run starts: the request is honoured whichever path wrote it (trap 19), a boot-only run makes sure the request exists
/// (an existing one is left as it is: re-arming an `attempted` one here would let a launch start it by itself if this process died before the pipeline marked it
/// again), and the interrupted-run marker is written.
pub fn begin_run(
    docs: &Docs,
    game: &str,
    boot_only: bool,
    pid: u32,
    now_micros: i64,
) -> Vec<String> {
    let mut notes = Vec::new();
    consume_args(docs);
    if boot_only
        && !docs.boot_only().exists()
        && let Err(e) = crate::util::write_atomic(
            &docs.boot_only(),
            "boot the framework that is already built and signed\n".as_bytes(),
        )
    {
        notes.push(format!(
            "could not write {}: {e}",
            docs.boot_only().display()
        ));
    }
    if let Err(e) = write_run_marker(docs, game, boot_only, pid, now_micros) {
        notes.push(format!("could not write {}: {e}", docs.running().display()));
    }
    notes
}

// ---- an interrupted run ----------------------------------------------------------------------------------------------------------------------------

/// `RecordKilledBuild`: an interrupted run that was a BUILD (not a boot): remembered for the library's Resume row and for the next run's log. `marker_text` is
/// `gameapp.running`, `stage_line` the last line of `gameapp.stage`. A stage file older than the run's start is the previous run's: the build was killed before the
/// chain wrote its first stage line, in the extraction (stage 0). Returns the note for the screen's log when a note was written.
pub fn record_killed_build(
    docs: &Docs,
    marker_text: &str,
    stage_line: &str,
    started: &str,
) -> Option<String> {
    let game = key_of(marker_text, "game");
    let killed = docs.killed();
    // `game=` is the container's FILE name; the app keeps containers in `imports/` (shared/opened files) or `games/` (the library folder), older layouts at the root.
    // A bare file name only: an absolute path would replace the root in `join`, `..` or a sub-folder would leave these folders, and a folder is no container.
    let bare = {
        let mut parts = Path::new(&game).components();
        matches!(
            (parts.next(), parts.next()),
            (Some(std::path::Component::Normal(_)), None)
        )
    };
    let present = bare
        && ["", "imports", "games"]
            .iter()
            .any(|dir| is_file(&docs.join(dir).join(&game)));
    if key_of(marker_text, "bootonly") == "1" || game.is_empty() || !present {
        let _ = fs::remove_file(&killed);
        return None;
    }
    let mut stage = stage_number(stage_line);
    let mut stage_line = stage_line.to_string();
    let at = parse_iso_secs(started.split(' ').next().unwrap_or(""));
    let fresh = match (at, mtime_f(&docs.stage_file())) {
        (Some(at), Some(m)) => m >= at,
        _ => false,
    };
    if !fresh {
        stage = 0;
        stage_line = "(the extraction: the chain had not written a stage yet)".to_string();
    }
    if stage >= 5 {
        let _ = fs::remove_file(&killed); // the boot: a game's end, not a build's
        return None;
    }
    let mem = last_matching(&docs.stages_log(), "[mem:");
    let text = format!(
        "game={game}\nstagen={stage}\nstage={stage_line}\nmem={}\nstarted={started}\n",
        mem.trim()
    );
    if crate::util::write_atomic(&killed, text.as_bytes()).is_err() {
        return None;
    }
    Some(format!(
        "  iBuilder offers to resume the build of {game} (Documents/gameapp.killed)"
    ))
}

/// What `ReportInterruptedRunIfAny` found.
#[derive(Debug)]
pub struct InterruptedReport {
    /// a real interruption: this launch must NOT start another run (one run per explicit action)
    pub interrupted: bool,
    pub kind: PreviousRun,
    /// lines for the screen's log, in order
    pub notes: Vec<String>,
}

/// `ReportInterruptedRunIfAny`: a relaunch after a run that never finished must say so, not keep claiming to be running: the app writes `gameapp.running` at the start of a run
/// and removes it at the end, so its presence at launch is "the previous run was interrupted" -- except for the one end that is by design (a boot that ran to its time limit
/// or that the player ended, whose graceful exit finished): that one is said in a single line, without the banner. The last `[mem:` line and the stage it had reached are the
/// two facts that make a real interruption diagnosable, and the append-only logs still hold them.
pub fn report_interrupted_run(docs: &Docs) -> Option<InterruptedReport> {
    let marker = docs.running();
    if !marker.exists() {
        return None;
    }
    let marker_text = read_text(&marker).unwrap_or_default();
    let started = marker_text
        .split('\n')
        .next()
        .unwrap_or("")
        .trim()
        .to_string();
    let stage_line = last_line(&docs.stage_file());
    let chain_last = last_run_line_of(&docs.chain_log());
    let guest_last = last_line(&docs.guest_log());
    let guest_opt = if guest_last == "(none)" {
        None
    } else {
        Some(guest_last.as_str())
    };
    let cause = last_exit_cause_of(&docs.guest_log());
    let kind = classify_previous_run_exit(
        Some(&stage_line),
        Some(&chain_last),
        guest_opt,
        cause.as_deref(),
    );
    // Le verdict sur la partie précédente, avec sa raison : c'est la question qu'on se pose trois
    // semaines plus tard (« pourquoi ce bandeau d'interruption ? »), et les journaux bruts n'y
    // répondent pas sans relire quatre fichiers. Borné et jamais bloquant (hc_core::decisions).
    let _ = hc_core::decisions::record(
        docs.root(),
        crate::util::now_secs(),
        "exit",
        &[
            ("run", &format!("{kind:?}")),
            ("stage", stage_line.as_str()),
            ("cause", cause.as_deref().unwrap_or("-")),
            ("started", started.as_str()),
        ],
    );
    let mut notes = vec![String::new()];
    if matches!(
        kind,
        PreviousRun::DesignedEnd | PreviousRun::PlayerEnd | PreviousRun::GuestExit
    ) {
        notes.push(match kind {
            PreviousRun::PlayerEnd => format!(
                "Previous run ended when you quit the game — the designed end, and the guest's exit completed (started {started})."
            ),
            // the guest asked to leave (`svcExitProcess`, or an `oe::` restart): an end of the game, not a kill — the
            // banner below is reserved for a run that died, and its wording would be false here
            PreviousRun::GuestExit => format!(
                "Previous run ended by the game itself (`svcExitProcess` or an `oe::` restart: the guest asked to exit, not a kill) — started {started}."
            ),
            _ => format!(
                "Previous run ended at its boot time limit — the designed end, and the guest's exit completed (started {started})."
            ),
        });
        let _ = fs::remove_file(&marker);
        return Some(InterruptedReport {
            interrupted: false,
            kind,
            notes,
        });
    }
    notes.push(format!("PREVIOUS RUN WAS INTERRUPTED — it left Documents/gameapp.running behind (started {started})."));
    notes.push(format!("  last stage reached: {stage_line}"));
    notes.push(format!(
        "  last memory line:   {}",
        last_matching(&docs.stages_log(), "[mem:")
    ));
    if let Some(n) = record_killed_build(docs, &marker_text, &stage_line, &started) {
        notes.push(n);
    }
    if stage_line.contains("booting the guest") {
        notes.push(match kind {
            PreviousRun::DesignedEndWithoutCleanExit => format!(
                "  the boot ended by the shim's own signal (its time limit, or Quit game) — \"{chain_last}\" — but the guest's last line is \"{guest_last}\", not `graceful exit done`: the exit did not finish (it hung, or the process was killed during it). That is not the clean designed end; gameapp.guest.log holds what the guest said last."
            ),
            PreviousRun::FaultInGuest if cause.as_deref().is_some_and(is_crash_line) => format!(
                "  the guest died on a signal, and the engine's handler named it — \"{}\": that is a fault INSIDE the guest, not a kill from outside.",
                cause.as_deref().unwrap_or_default()
            ),
            PreviousRun::FaultInGuest => format!(
                "  the guest died on a signal, and the shim named it before re-raising — \"{chain_last}\": that is a fault INSIDE the guest, not a kill from outside. Its backtrace is in Analytics Data (the GameApp .ips); gameapp.guest.log holds the guest's own last words."
            ),
            _ => "  the chain log stops at the boot call — no `dm_host_probe_boot returned`, no signal line: a kill while the guest runs writes nothing (jetsam and the watchdog are SIGKILL). The memory line above is what the guest had to work with; Analytics Data carries the verdict (a JetsamEvent, or the GameApp .ips).".to_string(),
        });
    }
    notes.push(
        "  the logs are kept across launches — use Export logs to get them off the device."
            .to_string(),
    );
    let _ = fs::remove_file(&marker);
    // The interrupted run already consumed its request: drop the stale argv so a later launch cannot run it (the other half of "do not start again by itself").
    let _ = fs::remove_file(docs.args());
    Some(InterruptedReport {
        interrupted: true,
        kind,
        notes,
    })
}

// ---- the launch decision ------------------------------------------------------------------------------------------------------------------------------

/// What the screen's code knows that Documents does not say.
pub struct LaunchFacts<'a> {
    /// this build of the app (`GameAppBuild.Id`)
    pub current_build: &'a str,
    /// this app's framework id (`GameAppBuild.FrameworkId`), "" for none: the build id alone decides (`framework_matches`)
    pub current_framework_id: &'a str,
    /// `GameAppUi.CannotRunHere`: a distribution certificate (no get-task-allow) cannot run code from Documents
    pub cannot_run_here: bool,
    /// the framework this build would boot: `Documents/DmGameProbe.framework/DmGameProbe`, or an exported game's
    pub framework: &'a Path,
    /// `Documents/extract/flat`, or an exported game's
    pub flat: &'a Path,
}

#[derive(Debug, PartialEq, Eq)]
pub enum LaunchAction {
    /// nothing starts by itself
    Nothing,
    /// a one-shot request: start it once
    Run(RunRequest),
    /// the last process ended on purpose before stage 3: continue that game's build (`stage` is the note's stage, default 3)
    ContinueBuild {
        game: String,
        stage: i32,
        why: String,
    },
    /// the chain's own request: boot the framework in this process, which has rewritten nothing
    BootOnly,
}

#[derive(Debug)]
pub struct LaunchPlan {
    pub action: LaunchAction,
    pub interrupted: bool,
    pub notes: Vec<String>,
}

/// The facts the launch decision is taken on, written with it (`in=` on the journal's `launch` line), so the journal of a device, read on a Mac,
/// replays the decision ([`launch_kind`], [`replay_journal`]): a launch line whose recorded action is not the replayed one is a decision this code
/// would no longer take.  A fact the decision never reached stays false (the branches are tried in order and the first one that applies decides).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LaunchInputs {
    /// the previous run was interrupted (a kill, a fault): nothing starts
    pub interrupted: bool,
    /// `gameapp.args` was there
    pub args: bool,
    /// and it was read into a request
    pub args_ok: bool,
    /// `gameapp.continue` was there
    pub cont: bool,
    /// and it names a game
    pub cont_game: bool,
    /// `gameapp.boot-only` was there
    pub boot: bool,
    /// and it was readable
    pub boot_read: bool,
    /// a distribution certificate: no code runs from Documents
    pub dist: bool,
    /// the framework on disk was built by this version of the app
    pub fw_fresh: bool,
    /// signed ad hoc for export only
    pub export_only: bool,
    /// a boot from this request was started and never came back
    pub attempted: bool,
}

impl LaunchInputs {
    fn flags(&self) -> [(&'static str, bool); 11] {
        [
            ("interrupted", self.interrupted),
            ("args", self.args),
            ("args_ok", self.args_ok),
            ("cont", self.cont),
            ("cont_game", self.cont_game),
            ("boot", self.boot),
            ("boot_read", self.boot_read),
            ("dist", self.dist),
            ("fw_fresh", self.fw_fresh),
            ("export_only", self.export_only),
            ("attempted", self.attempted),
        ]
    }

    /// The true facts joined by `+` (`-` for none): `args+args_ok`.
    pub fn encode(&self) -> String {
        let on: Vec<&str> = self
            .flags()
            .iter()
            .filter(|(_, v)| *v)
            .map(|(k, _)| *k)
            .collect();
        if on.is_empty() {
            "-".into()
        } else {
            on.join("+")
        }
    }

    /// The reverse of [`encode`](Self::encode); `None` for a name this code does not know (a journal of another version: not replayed, never guessed).
    pub fn decode(text: &str) -> Option<LaunchInputs> {
        let mut i = LaunchInputs::default();
        for name in text
            .trim()
            .split('+')
            .filter(|n| !n.is_empty() && *n != "-")
        {
            let f = match name {
                "interrupted" => &mut i.interrupted,
                "args" => &mut i.args,
                "args_ok" => &mut i.args_ok,
                "cont" => &mut i.cont,
                "cont_game" => &mut i.cont_game,
                "boot" => &mut i.boot,
                "boot_read" => &mut i.boot_read,
                "dist" => &mut i.dist,
                "fw_fresh" => &mut i.fw_fresh,
                "export_only" => &mut i.export_only,
                "attempted" => &mut i.attempted,
                _ => return None,
            };
            *f = true;
        }
        Some(i)
    }
}

/// The decision of [`decide_launch`] from its facts alone, as the name of the [`LaunchAction`] variant.  Pure: the journal's replay.
pub fn launch_kind(i: &LaunchInputs) -> &'static str {
    if i.interrupted {
        "Nothing"
    } else if i.args {
        if i.args_ok { "Run" } else { "Nothing" }
    } else if i.cont {
        if i.cont_game {
            "ContinueBuild"
        } else {
            "Nothing"
        }
    } else if i.boot && i.boot_read && !i.dist && i.fw_fresh && !i.export_only && !i.attempted {
        "BootOnly"
    } else {
        "Nothing"
    }
}

/// The app's version and the device's model, for the journal's `launch` lines (`hc_core::decisions::set_context`), and one `app` line in the
/// journal of `docs`: a journal shared from a device says which app and which device wrote the lines after it.
pub fn set_journal_context(docs: &Docs, app: &str, device: &str) {
    hc_core::decisions::set_context(app, device);
    let _ = hc_core::decisions::record(
        docs.root(),
        crate::util::now_secs(),
        "app",
        &[("version", app), ("device", device)],
    );
}

/// The name of an action's variant, as the journal writes it (`kind=`).
pub fn action_kind(a: &LaunchAction) -> &'static str {
    match a {
        LaunchAction::Nothing => "Nothing",
        LaunchAction::Run(_) => "Run",
        LaunchAction::ContinueBuild { .. } => "ContinueBuild",
        LaunchAction::BootOnly => "BootOnly",
    }
}

/// One launch line of a journal, replayed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Replayed {
    pub at: i64,
    /// what the device decided (`kind=`)
    pub recorded: String,
    /// what this code decides from the same facts; `None`: the line has no `in=` (an older journal) or a fact this code does not know
    pub replayed: Option<&'static str>,
    pub app: String,
    pub device: String,
}

impl Replayed {
    pub fn matches(&self) -> Option<bool> {
        self.replayed.map(|r| r == self.recorded)
    }
}

/// Every `launch` line of a journal's text (`gameapp.decisions.tsv`, the `.1` first when both are given one after the other), replayed.
pub fn replay_journal(text: &str) -> Vec<Replayed> {
    text.lines()
        .filter_map(hc_core::decisions::Decision::parse)
        .filter(|d| d.kind == "launch")
        .map(|d| {
            let get = |k: &str| {
                d.fields
                    .iter()
                    .find(|(key, _)| key == k)
                    .map(|(_, v)| v.clone())
            };
            Replayed {
                at: d.at,
                recorded: get("kind").unwrap_or_default(),
                replayed: get("in")
                    .and_then(|t| LaunchInputs::decode(&t))
                    .map(|i| launch_kind(&i)),
                app: get("app").unwrap_or_default(),
                device: get("device").unwrap_or_default(),
            }
        })
        .collect()
}

/// The launch path of `GameAppViewController.ViewDidLoad`, in its order: report an interrupted run first (and then start NOTHING: after a kill an auto-run on every launch
/// became a loop of ~3.5 GiB attempts, docs/MEMORY.md), else a one-shot `gameapp.args`, else a pending continuation, else the chain's own boot-only request. A reopen after
/// a CLEAN end finishes the refusing run; a reopen after a kill is not a request, so this can never become a retry loop.
pub fn decide_launch(docs: &Docs, facts: &LaunchFacts<'_>) -> LaunchPlan {
    let had_args = docs.args().exists();
    let mut notes = Vec::new();
    let report = report_interrupted_run(docs);
    let interrupted = report.as_ref().map(|r| r.interrupted).unwrap_or(false);
    if let Some(r) = report {
        notes.extend(r.notes);
    }
    let mut action = LaunchAction::Nothing;
    let mut inputs = LaunchInputs {
        interrupted,
        args: had_args,
        dist: facts.cannot_run_here,
        ..Default::default()
    };
    if interrupted {
        if had_args {
            notes.push("gameapp.args present, but the previous run was interrupted — not starting again; tap Set up and play on a game to start one".into());
        }
        // An armed boot-only request that outlived an interrupted run (killed before the boot marked it attempted) would boot at the NEXT launch: one launch in two a
        // retry. It is the interrupted boot's request: marked attempted here, so a tap boots again and a launch does not.
        if classify_boot_request(
            docs.boot_only().exists(),
            read_text(&docs.boot_only()).ok().as_deref(),
        ) == BootRequestState::Armed
        {
            let text = format!(
                "{BOOT_ONLY_ATTEMPTED} pid {}: the run that held this request was interrupted. A tap boots again; a launch does not\n",
                std::process::id()
            );
            match crate::util::write_atomic(&docs.boot_only(), text.as_bytes()) {
                Ok(()) => notes.push("gameapp.boot-only marked attempted: the previous run was interrupted — not starting it at a later launch; tap Play to boot the framework".into()),
                Err(e) => notes.push(format!("gameapp.boot-only: could not mark the request attempted after the interrupted run: {e}")),
            }
        }
    } else if docs.args().exists() {
        notes.push("gameapp.args present — starting once (one launch, one process)".into());
        match read_args_request(docs) {
            Ok(r) => {
                if let RunRequest::Extraction {
                    re_resolved: true, ..
                } = &r
                {
                    notes.push("gameapp.args: paths re-resolved under the current Documents (the stored ones were stale)".into());
                }
                inputs.args_ok = true;
                action = LaunchAction::Run(r);
            }
            Err(e) => notes.push(e),
        }
    } else if docs.continue_file().exists() {
        inputs.cont = true;
        let text = read_text(&docs.continue_file()).unwrap_or_default();
        let game = key_of(&text, "game");
        inputs.cont_game = !game.is_empty();
        if game.is_empty() {
            let _ = fs::remove_file(docs.continue_file());
        } else {
            notes.push(format!("gameapp.continue present — the last process ended on purpose to give the rewrite's memory back; this launch continues the build of {game} from stage 3"));
            let stage = key_of(&text, "stage").parse::<i32>().unwrap_or(3);
            action = LaunchAction::ContinueBuild {
                game,
                stage,
                why: "memory between the rewrite and the shaders".into(),
            };
        }
    } else if docs.boot_only().exists() {
        inputs.boot = true;
        let content = read_text(&docs.boot_only());
        inputs.boot_read = content.is_ok();
        if let Err(e) = &content {
            notes.push(format!("gameapp.boot-only is unreadable: {e} — not starting; tap Play to boot the framework"));
        }
        let request = content.ok();
        if let Some(req) = request {
            let on_disk = is_file(facts.framework) && facts.flat.is_dir();
            let stamp = if on_disk {
                read_text(&docs.framework_stamp()).ok()
            } else {
                None
            };
            let fw = classify_framework_id(
                on_disk,
                stamp.as_deref(),
                facts.current_build,
                facts.current_framework_id,
            );
            inputs.fw_fresh = fw == FrameworkState::Fresh;
            inputs.export_only =
                parse_framework_stamp(stamp.as_deref()).is_some_and(|s| s.export_only);
            inputs.attempted =
                classify_boot_request(true, Some(&req)) == BootRequestState::Attempted;
            if facts.cannot_run_here {
                // A distribution certificate: the boot would be refused at the dlopen ("file system sandbox blocked mmap()"), and starting it at every launch was the "iBuilder starts again" loop (2026-11-18).
                let _ = fs::remove_file(docs.boot_only());
                notes.push("gameapp.boot-only withdrawn: this install's certificate (distribution, no get-task-allow) cannot run a game from Documents — use Export as .ipa and install the game as its own app".into());
            } else if fw != FrameworkState::Fresh {
                // The request points at a framework THIS version of the app did not build (an older build's, or none): booting it would run an older host and rewrite.
                let _ = fs::remove_file(docs.boot_only());
                notes.push("gameapp.boot-only present, but the framework on disk was not built by this version of the app — withdrawn, nothing is booted; tap Set up and play on a game to rebuild".into());
            } else if parse_framework_stamp(stamp.as_deref()).is_some_and(|s| s.export_only) {
                // Signed ad hoc for export only (no .p12 at the build): iOS would refuse to map it from Documents, so it is not booted at launch either.
                let _ = fs::remove_file(docs.boot_only());
                notes.push("gameapp.boot-only withdrawn: the framework on disk was signed ad hoc for export only (no .p12 at the build) — Export it as its own app, or import your .p12 and sign it again to play here".into());
            } else if classify_boot_request(true, Some(&req)) == BootRequestState::Attempted {
                notes.push("gameapp.boot-only present, but a boot from it was started and never came back — not starting again; tap Play to boot the framework once more (nothing is rebuilt)".into());
            } else {
                notes.push("gameapp.boot-only present — the framework is built and signed; this launch boots it (~3.3 GiB free, nothing is rebuilt)".into());
                action = LaunchAction::BootOnly;
            }
        }
    }
    // the facts and the pure rule agree: a branch added above without its fact would make every replay of it wrong
    debug_assert_eq!(launch_kind(&inputs), action_kind(&action), "{inputs:?}");
    // Ce que l'écran décide, et pourquoi : une ligne, pas une explication reconstruite plus tard. Les faits (`in=`) la rendent rejouable
    // (`replay_journal`), l'app et l'appareil (`hc_core::decisions::context`) disent d'où vient la ligne.
    let (app, device) = hc_core::decisions::context().unwrap_or_default();
    let _ = hc_core::decisions::record(
        docs.root(),
        crate::util::now_secs(),
        "launch",
        &[
            ("kind", action_kind(&action)),
            ("in", inputs.encode().as_str()),
            ("interrupted", if interrupted { "yes" } else { "no" }),
            ("app", app.as_str()),
            ("device", device.as_str()),
            ("action", &format!("{action:?}")),
            ("notes", notes.join(" | ").as_str()),
        ],
    );
    LaunchPlan {
        action,
        interrupted,
        notes,
    }
}

// ---- resume / continue --------------------------------------------------------------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq)]
pub enum ResumePlan {
    /// killed in the extraction: all of it again (a normal "Set up and play")
    Whole,
    /// the same game's chain again on the files already extracted
    Continue { stage: i32 },
}

/// `ResumeKilledBuild`: an NSP/XCI game was extracted before its chain wrote a stage, so the extraction is not repeated; a .nup is read by the chain itself, which skips
/// that when the killed run had got past it (stage 2 and later).
pub fn resume_plan(game: &str, stage: i32) -> ResumePlan {
    let is_nup = game.to_lowercase().ends_with(".nup");
    if (!is_nup && stage < 1) || (is_nup && stage < 2) {
        ResumePlan::Whole
    } else {
        ResumePlan::Continue { stage }
    }
}

/// `StartContinuedBuild`'s file work: the chain reads `gameapp.continue.run` (`take_continue`) and the request is used once; a pending boot request would make the chain only boot.
pub fn prepare_continued_build(
    docs: &Docs,
    game: &str,
    stage: i32,
    why: &str,
) -> std::io::Result<()> {
    crate::util::write_atomic(
        &docs.continue_run(),
        format!("game={game}\nstage={stage}\nwhy={why}\n").as_bytes(),
    )?;
    let _ = fs::remove_file(docs.continue_file());
    let _ = fs::remove_file(docs.boot_only());
    Ok(())
}

/// `RestartForStage3`: the chain ended with its restart result and left `gameapp.continue`: the run ends BY DESIGN (an end, not a kill): the marker goes. Returns the
/// game to continue when the result and the file say this is that end.
pub fn restart_end_by_design(docs: &Docs, rc: i32, chain_error: bool) -> Option<String> {
    if rc != RESTART_RC || chain_error || !docs.continue_file().exists() {
        return None;
    }
    let game = key_of(
        &read_text(&docs.continue_file()).unwrap_or_default(),
        "game",
    );
    clear_run_marker(docs);
    Some(game)
}

/// A whole `read_kv` of the killed note, for the library's banner.
pub fn read_killed_note(docs: &Docs) -> std::collections::BTreeMap<String, String> {
    read_kv(&docs.killed())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{TempDir, write};

    #[test]
    fn boot_request_states() {
        use BootRequestState::{Armed, Attempted};
        assert_eq!(classify_boot_request(false, None), BootRequestState::None);
        assert_eq!(
            classify_boot_request(false, Some("attempted pid 1")),
            BootRequestState::None,
            "no file wins over any content"
        );
        assert_eq!(
            classify_boot_request(
                true,
                Some("boot the framework that is already built and signed\n")
            ),
            Armed
        );
        assert_eq!(
            classify_boot_request(
                true,
                Some(
                    "boot /x in a fresh process (in-process boot refused: 1095 MiB available < 2500 MiB)\n"
                )
            ),
            Armed
        );
        assert_eq!(
            classify_boot_request(
                true,
                Some(
                    "attempted pid 6888: a boot started from this request and has not returned. A tap boots again; a launch does not\n"
                )
            ),
            Attempted
        );
        assert_eq!(
            classify_boot_request(true, None),
            Attempted,
            "an unreadable request is the safe reading"
        );
        assert_eq!(
            classify_boot_request(true, Some("")),
            Armed,
            "an empty file is armed"
        );
        assert_eq!(
            classify_boot_request(true, Some("not attempted")),
            Armed,
            "the word is matched at the start only"
        );
    }

    #[test]
    fn framework_stamp_and_state() {
        let stamp = "app_build=20261117-173055-c842913\ngame=Grizzy.nsp\ncontent=u:a|d:b\n";
        let p = parse_framework_stamp(Some(stamp)).unwrap();
        assert_eq!(
            (p.app_build.as_str(), p.game.as_str(), p.content.as_deref()),
            ("20261117-173055-c842913", "Grizzy.nsp", Some("u:a|d:b"))
        );
        assert_eq!(
            parse_framework_stamp(Some("x=1\r\napp_build=B1\r\n\r\ngame=G\r\n"))
                .unwrap()
                .app_build,
            "B1",
            "CRLF and blank lines"
        );
        assert_eq!(parse_framework_stamp(None), None);
        assert_eq!(
            parse_framework_stamp(Some("game=Grizzy.nsp\n")),
            None,
            "a stamp that names no build is no stamp"
        );
        assert_eq!(parse_framework_stamp(Some("app_build=\n")), None);
        assert_eq!(
            parse_framework_stamp(Some("app_build=B1\n")).unwrap().game,
            ""
        );
        let b = "20261117-173055-c842913";
        assert_eq!(
            classify_framework(false, Some(stamp), b),
            FrameworkState::None
        );
        assert_eq!(
            classify_framework(true, Some(stamp), b),
            FrameworkState::Fresh
        );
        assert_eq!(
            classify_framework(true, Some(stamp), "20261118-090000-aaaaaaa"),
            FrameworkState::Stale
        );
        assert_eq!(classify_framework(true, None, b), FrameworkState::Stale);
        assert_eq!(
            classify_framework(true, Some("garbage"), b),
            FrameworkState::Stale
        );
        assert_eq!(
            classify_framework(true, Some(stamp), ""),
            FrameworkState::Stale
        );
        assert_eq!(
            classify_framework(true, Some(stamp), &b.to_uppercase()),
            FrameworkState::Stale,
            "the comparison is ordinal"
        );
    }

    #[test]
    fn the_framework_id_decides_when_both_sides_have_one() {
        use FrameworkState::{Fresh, Stale};
        // the stamp the chain writes now: app_build AND framework_id
        let stamp = "app_build=20261120-100000-rustaaaa\nframework_id=f00d\ngame=G.nsp\nbuilt=t\ncontent=\n";
        let p = parse_framework_stamp(Some(stamp)).unwrap();
        assert_eq!(p.framework_id.as_deref(), Some("f00d"));
        assert_eq!(
            parse_framework_stamp(Some("app_build=B\nframework_id=\n"))
                .unwrap()
                .framework_id,
            None,
            "an empty framework_id is none"
        );
        assert_eq!(
            classify_framework_id(true, Some(stamp), "20261122-090000-rustbbbb", "f00d"),
            Fresh,
            "an app update with the same framework id: the built game boots, no rebuild"
        );
        assert_eq!(
            classify_framework_id(true, Some(stamp), "20261120-100000-rustaaaa", "beef"),
            Stale,
            "another framework id is a rebuild, even with the same build id (the host or a stage crate changed)"
        );
        assert_eq!(
            classify_framework_id(true, Some(stamp), "20261122-090000-rustbbbb", ""),
            Stale,
            "a caller with no framework id compares the build ids, as before"
        );
        assert_eq!(
            classify_framework_id(true, Some(stamp), "20261120-100000-rustaaaa", ""),
            Fresh
        );
        assert_eq!(
            classify_framework_id(false, Some(stamp), "x", "f00d"),
            FrameworkState::None
        );
        assert_eq!(classify_framework_id(true, None, "x", "f00d"), Stale);
        assert_eq!(
            classify_framework_id(true, Some("framework_id=f00d\n"), "x", "f00d"),
            Stale,
            "a stamp that names no build is no stamp"
        );
        // an older stamp (no framework_id): the build id decides, so the first update to an app with framework ids rebuilds once
        let old = "app_build=B1\ngame=G.nsp\n";
        assert_eq!(classify_framework_id(true, Some(old), "B1", "f00d"), Fresh);
        assert_eq!(classify_framework_id(true, Some(old), "B2", "f00d"), Stale);
        assert_eq!(
            classify_framework_id(true, Some(stamp), "x", "F00D"),
            Stale,
            "the comparison is ordinal"
        );
        assert_eq!(
            classify_framework(true, Some(stamp), "20261122-090000-rustbbbb"),
            Stale,
            "classify_framework (no framework id) keeps its old answer"
        );
        assert!(framework_matches("B", "f", "C", "f"));
        assert!(!framework_matches("B", "f", "B", "g"));
        assert!(framework_matches("B", "", "B", "g"));
        assert!(!framework_matches("", "", "", ""));
    }

    #[test]
    fn a_boot_request_survives_an_app_update_with_the_same_framework_id() {
        let d = TempDir::new("launch-fwid");
        let docs = Docs::new(d.path());
        let (fw, flat) = (
            docs.join("DmGameProbe.framework/DmGameProbe"),
            docs.join("extract/flat"),
        );
        write(&fw, "x");
        std::fs::create_dir_all(&flat).unwrap();
        write(
            docs.framework_stamp(),
            "app_build=B1\nframework_id=F1\ngame=G\n",
        );
        let armed = "boot the framework that is already built and signed\n";
        write(docs.boot_only(), armed);
        let mut f = facts(&fw, &flat, "B2");
        f.current_framework_id = "F1";
        assert_eq!(decide_launch(&docs, &f).action, LaunchAction::BootOnly);
        f.current_framework_id = "F2";
        assert_eq!(decide_launch(&docs, &f).action, LaunchAction::Nothing);
        assert!(
            !docs.boot_only().exists(),
            "another framework id: the request is withdrawn"
        );
    }

    #[test]
    fn previous_run_classification() {
        use PreviousRun::*;
        let booting = "stage 5/5: booting the guest (dlopen + dm_host_probe_boot -> nnMain; quit from the gear menu)";
        let limit = "[gameapp] boot time limit 30 s reached: sending SIGTERM to self (the CAUSE of this exit, not a crash)";
        let consumed = "[gameapp] Documents/gameapp.boot-only consumed: the boot ran to its time limit, the designed end";
        let clean = "[dm] graceful exit done";
        assert_eq!(
            classify_previous_run(Some(booting), Some(limit), Some(clean)),
            DesignedEnd
        );
        assert_eq!(
            classify_previous_run(Some(booting), Some(consumed), Some(clean)),
            DesignedEnd
        );
        assert_eq!(
            classify_previous_run(
                Some(booting),
                Some(limit),
                Some("[dm] audio suspended (background / interruption)")
            ),
            DesignedEndWithoutCleanExit
        );
        assert_eq!(
            classify_previous_run(Some(booting), Some(limit), None),
            DesignedEndWithoutCleanExit
        );
        assert_eq!(
            classify_previous_run(
                Some(booting),
                Some(
                    "[gameapp] received SIGSEGV: the process is terminating here (this line is the cause the log carries)"
                ),
                Some("[dm] CRASH sig=11")
            ),
            FaultInGuest
        );
        assert_eq!(
            classify_previous_run(
                Some(booting),
                Some("[gameapp] dlopen OK"),
                Some("[dm] >>> nnMain")
            ),
            KilledOrUnknown
        );
        assert_eq!(
            classify_previous_run(
                Some(booting),
                Some(
                    "[gameapp] boot time limit of 30 s disarmed at 3 s: the boot returned first, no SIGTERM is sent"
                ),
                Some(clean)
            ),
            KilledOrUnknown
        );
        assert_eq!(
            classify_previous_run(
                Some("stage 2/5: rewriting the modules (1/3: main)"),
                Some(limit),
                Some(clean)
            ),
            KilledOrUnknown,
            "an older run's time-limit line never excuses a run that died earlier"
        );
        assert_eq!(
            classify_previous_run(None, Some(limit), Some(clean)),
            KilledOrUnknown
        );
        let quit = "[gameapp] the player ended the game: sending SIGTERM to self (the CAUSE of this exit, not a crash)";
        assert_eq!(
            classify_previous_run(Some(booting), Some(quit), Some(clean)),
            PlayerEnd
        );
        assert_eq!(
            classify_previous_run(Some(booting), Some(quit), Some("[dm] audio suspended")),
            DesignedEndWithoutCleanExit
        );
        assert_eq!(
            classify_previous_run(Some("stage 3/5: shaders"), Some(quit), Some(clean)),
            KilledOrUnknown
        );
    }

    #[test]
    fn a_game_that_called_svc_exit_process_is_a_guest_exit_not_a_quit_a_crash_or_a_kill() {
        use PreviousRun::*;
        let booting = "stage 5/5: booting the guest (dlopen + dm_host_probe_boot -> nnMain; quit from the gear menu)";
        let boot_call =
            "[gameapp] dm_host_probe_boot(patched=\"x\" modules=\"main\", profile=\"p\")";
        // the guest log of a game that ended itself: the cause, then the host's own output after it
        let guest = [
            "[dm] >>> nnMain",
            "[dm] ngc: ProfanityFilter host vtable of 9 slots",
            "[dm] svcExitProcess",
            "[dm] received svcExitProcess: graceful exit",
            "[dm] audio suspended (background / interruption)",
            "[dm] graceful exit done (0.000 s)",
            "",
            "==== guest output, pid 10757 (what the host and the game wrote to fd 1/2) ====",
            "[dm] [nvn] null device: 743 names",
        ];
        let cause = last_exit_cause(&guest);
        assert_eq!(
            cause.as_deref(),
            Some("[dm] received svcExitProcess: graceful exit")
        );
        assert_eq!(
            classify_previous_run_exit(
                Some(booting),
                Some(boot_call),
                Some(guest[8]),
                cause.as_deref()
            ),
            GuestExit
        );
        // the old three-argument call sees it when its guest line is the cause
        assert_eq!(
            classify_previous_run(Some(booting), Some(boot_call), Some(guest[3])),
            GuestExit
        );
        // the player's Quit stays the player's (the shim's line), even with an exit line in the guest log
        let quit = "[gameapp] the player ended the game: sending SIGTERM to self (the CAUSE of this exit, not a crash)";
        assert_eq!(
            classify_previous_run_exit(
                Some(booting),
                Some(quit),
                Some("[dm] graceful exit done"),
                Some("[dm] received SIGTERM: graceful exit")
            ),
            PlayerEnd
        );
        assert_eq!(
            classify_previous_run_exit(
                Some(booting),
                Some(quit),
                Some("[dm] graceful exit done"),
                cause.as_deref()
            ),
            PlayerEnd
        );
        // a fault, the time limit and a kill keep their own words
        assert_eq!(
            classify_previous_run_exit(
                Some(booting),
                Some("[gameapp] received SIGSEGV: the process is terminating here"),
                None,
                cause.as_deref()
            ),
            FaultInGuest
        );
        assert_eq!(
            classify_previous_run_exit(
                Some(booting),
                Some("[gameapp] boot time limit 30 s reached: sending SIGTERM to self"),
                Some("[dm] graceful exit done"),
                Some("[dm] received SIGTERM: graceful exit")
            ),
            DesignedEnd
        );
        assert_eq!(
            classify_previous_run_exit(
                Some(booting),
                Some(boot_call),
                Some("[dm] >>> nnMain"),
                None
            ),
            KilledOrUnknown
        );
        assert_eq!(
            classify_previous_run_exit(
                Some(booting),
                Some(boot_call),
                Some("[dm] graceful exit done"),
                Some("[dm] received SIGTERM: graceful exit")
            ),
            KilledOrUnknown,
            "a SIGTERM the log does not explain is not the game's own exit"
        );
        // a run that never booted is never a guest exit, whatever an older guest log says
        assert_eq!(
            classify_previous_run_exit(
                Some("stage 3/5: shaders"),
                Some(boot_call),
                None,
                cause.as_deref()
            ),
            KilledOrUnknown
        );
        assert_eq!(last_exit_cause(&["[dm] >>> nnMain"]), None);
        // C-2.2: a game that starts itself again (DELTARUNE's chapters, a change of language) leaves through the same exit
        for call in [
            "oe::RestartProgram",
            "oe::RequestToRelaunchApplication",
            "oe::ExecuteProgram",
        ] {
            let line = format!("[dm] received {call}: graceful exit");
            let cause = last_exit_cause(&[line.as_str(), "[dm] graceful exit done (0.000 s)"]);
            assert_eq!(
                classify_previous_run_exit(
                    Some(booting),
                    Some(boot_call),
                    Some("[dm] graceful exit done (0.000 s)"),
                    cause.as_deref()
                ),
                GuestExit,
                "{call}"
            );
        }
    }

    /// The engine's handler takes the signal: the chain log stops at the boot call and only the guest log says the game crashed (Horizon Chase 2, 2026-12-21: read as a kill by iOS).
    #[test]
    fn a_crash_only_the_guest_log_names_is_a_fault_not_a_kill() {
        let booting = "stage 5/5: booting the guest (dlopen + dm_host_probe_boot -> nnMain)";
        let boot_call =
            "[gameapp] dm_host_probe_boot(patched=\"x\" modules=\"main\", profile=\"p\")";
        let crash = "[dm] CRASH sig=11 addr=0 pc=main+0x21ddb20 lr=main+0x21dda04";
        let exit = "[dm] received svcExitProcess: graceful exit";
        let verdict = |stage, chain, cause: Option<&str>| {
            classify_previous_run_exit(Some(stage), Some(chain), Some("[dm]   #3 main+0x10"), cause)
        };
        assert_eq!(
            verdict(booting, boot_call, Some(crash)),
            PreviousRun::FaultInGuest
        );
        assert_eq!(
            classify_previous_run(Some(booting), Some(boot_call), Some(crash)),
            PreviousRun::FaultInGuest
        );
        // a fault during the teardown of an exit the game asked for is still that exit
        for lines in [[exit, crash], [crash, exit]] {
            assert_eq!(last_exit_cause(&lines).as_deref(), Some(exit));
        }
        // the player's Quit and a run that never booted keep their verdicts
        let quit = "[gameapp] the player ended the game: sending SIGTERM to self";
        assert_eq!(
            verdict(booting, quit, Some(crash)),
            PreviousRun::DesignedEndWithoutCleanExit
        );
        assert_eq!(
            verdict("stage 3/5: shaders", boot_call, Some(crash)),
            PreviousRun::KilledOrUnknown
        );
    }

    #[test]
    fn the_crash_of_the_last_boot_only_classifies_it() {
        let d = TempDir::new("crash-cause");
        let docs = Docs::new(d.path());
        let run1 = "==== guest output, pid 1 (run 1) ====\n[dm] >>> nnMain\n[dm] CRASH sig=6 addr=0 pc=a\n[dm] CRASH sig=11 addr=0 pc=b\n[dm]   #0 main+0x1\n";
        write(docs.guest_log(), run1);
        assert_eq!(
            last_exit_cause_of(&docs.guest_log()).as_deref(),
            Some("[dm] CRASH sig=11 addr=0 pc=b")
        );
        write(
            docs.guest_log(),
            format!("{run1}\n==== guest output, pid 2 (run 2) ====\n[dm] >>> nnMain\n"),
        );
        assert_eq!(last_exit_cause_of(&docs.guest_log()), None);
        // a log with no banner at all is one run
        write(docs.guest_log(), "[dm] CRASH sig=11 addr=0 pc=b\nafter\n");
        assert!(last_exit_cause_of(&docs.guest_log()).is_some());
    }

    #[test]
    fn the_apps_launch_lines_do_not_hide_a_players_quit() {
        let d = TempDir::new("quit-app-lines");
        let chain = d.join("gameapp.chain.log");
        let quit = "[gameapp] the player ended the game: sending SIGTERM to self (the CAUSE of this exit, not a crash)";
        write(
            &chain,
            format!(
                "[app] vivant 2026-12-21T00:00:00Z\n{quit}\n[app] compatibilité — iOS 26\n[app] compatibilité — verdict : les jeux peuvent tourner\n"
            ),
        );
        let last = last_run_line_of(&chain);
        assert_eq!(last, quit);
        assert_eq!(
            classify_previous_run(
                Some("5/5 booting the guest"),
                Some(&last),
                Some("[dm] graceful exit done")
            ),
            PreviousRun::PlayerEnd
        );
    }

    #[test]
    fn last_run_line_skips_this_launchs_own_lines() {
        let limit = "[gameapp] boot time limit 30 s reached: sending SIGTERM to self";
        let after = [
            "[gameapp] as-census at launch, before the .NET runtime: x",
            limit,
            "",
            "[gameapp] as-census at launch, nothing reserved: y",
            "[gameapp] as-reserve: skipped -- z",
        ];
        assert_eq!(last_run_line(&after), limit);
        assert_eq!(
            last_run_line(&[
                "[gameapp] dlopen OK",
                "[gameapp] as-census after the reservation: x"
            ]),
            "[gameapp] dlopen OK"
        );
        let empty: [&str; 0] = [];
        assert_eq!(last_run_line(&empty), "(none)");
        assert_eq!(
            last_run_line(&["", "[gameapp] as-census a", " ", "[gameapp] as-reserve: b"]),
            "(none)"
        );
    }

    #[test]
    fn iso_round_trips() {
        let t = parse_iso_secs("2026-11-19T10:00:00.5000000Z").unwrap();
        assert_eq!(t, 1_795_082_400.5);
        assert_eq!(parse_iso_secs("1970-01-01T01:00:00+01:00").unwrap(), 0.0);
        assert_eq!(parse_iso_secs("garbage"), None);
    }

    #[test]
    fn args_are_one_shot_and_reanchored() {
        let d = TempDir::new("args");
        let docs = Docs::new(d.path());
        write(
            docs.args(),
            "/old/container/Documents/prod.keys\n/old/container/Documents/Grizzy.nsp\n-\n/old/container/Documents/extract\n--romfs-image\n",
        );
        let r = read_args_request(&docs).unwrap();
        match r {
            RunRequest::Extraction {
                keys,
                base,
                update,
                out,
                flag,
                re_resolved,
            } => {
                assert_eq!(keys, docs.join("prod.keys"));
                assert_eq!(base, docs.join("Grizzy.nsp"));
                assert_eq!(update, None);
                assert_eq!(out, docs.join("extract"));
                assert_eq!(flag, "--romfs-image");
                assert!(re_resolved);
            }
            other => panic!("{other:?}"),
        }
        assert!(
            !docs.args().exists() && docs.args_done().exists(),
            "consumed where it is used: renamed aside, kept as evidence"
        );
        write(docs.args(), "chain-only\n");
        assert_eq!(read_args_request(&docs).unwrap(), RunRequest::ChainOnly);
        write(docs.args(), "boot-only\n");
        assert_eq!(read_args_request(&docs).unwrap(), RunRequest::BootOnly);
        write(docs.args(), "a\nb\n");
        assert!(read_args_request(&docs).unwrap_err().contains("2 lines"));
        assert!(
            !docs.args().exists(),
            "a malformed request is consumed too: it cannot fire again"
        );
    }

    fn facts<'a>(fw: &'a Path, flat: &'a Path, build: &'a str) -> LaunchFacts<'a> {
        LaunchFacts {
            current_build: build,
            current_framework_id: "",
            cannot_run_here: false,
            framework: fw,
            flat,
        }
    }

    #[test]
    fn launch_after_a_kill_starts_nothing_and_drops_the_stale_args() {
        let d = TempDir::new("launch-kill");
        let docs = Docs::new(d.path());
        write(
            docs.running(),
            "2026-11-19T10:00:00.0000000Z pid 5\ngame=Grizzy.nsp",
        );
        write(
            docs.stage_file(),
            "stage 2/5: rewriting the modules (1/3: main)\n",
        );
        write(docs.args(), "chain-only\n");
        write(docs.join("Grizzy.nsp"), "x");
        write(
            docs.stages_log(),
            "  [mem:before-rewrite] resident 300 MiB\n",
        );
        let (fw, flat) = (docs.join("fw"), docs.join("flat"));
        let plan = decide_launch(&docs, &facts(&fw, &flat, "B"));
        assert!(plan.interrupted);
        assert_eq!(
            plan.action,
            LaunchAction::Nothing,
            "a launch never starts a run by itself after a kill (trap 18)"
        );
        assert!(!docs.running().exists(), "the marker is reported once");
        assert!(
            !docs.args().exists(),
            "the stale argv goes: a later launch cannot run it"
        );
        assert!(
            plan.notes
                .iter()
                .any(|n| n.contains("PREVIOUS RUN WAS INTERRUPTED"))
        );
        assert!(plan.notes.iter().any(|n| n.contains("not starting again")));
        // a stage file older than the run's start: it was killed in the extraction
        let note = read_killed_note(&docs);
        assert_eq!(
            note.get("game").map(String::as_str),
            Some("Grizzy.nsp"),
            "{note:?}"
        );
    }

    #[test]
    fn a_kill_after_a_fresh_stage_line_keeps_the_stage_for_resume() {
        let d = TempDir::new("launch-kill2");
        let docs = Docs::new(d.path());
        write(docs.join("Grizzy.nsp"), "x");
        write(
            docs.running(),
            "2026-01-01T00:00:00.0000000Z pid 5\ngame=Grizzy.nsp",
        );
        write(
            docs.stage_file(),
            "stage 3/5: shaders: translating for this iPhone (938/21990 shaders)\n",
        );
        write(
            docs.stages_log(),
            "  [mem:shaders 938/21990] resident 2926 MiB\n",
        );
        let r = report_interrupted_run(&docs).unwrap();
        assert!(r.interrupted);
        let note = read_killed_note(&docs);
        assert_eq!(note.get("stagen").map(String::as_str), Some("3"));
        assert!(note["mem"].contains("[mem:shaders 938/21990]"));
        assert_eq!(
            resume_plan("Grizzy.nsp", 3),
            ResumePlan::Continue { stage: 3 }
        );
        assert_eq!(
            resume_plan("Grizzy.nsp", 0),
            ResumePlan::Whole,
            "killed in the extraction: all of it again"
        );
        assert_eq!(
            resume_plan("Game.nup", 1),
            ResumePlan::Whole,
            "a .nup is read by the chain: skipped only past stage 1"
        );
        assert_eq!(
            resume_plan("Game.NUP", 2),
            ResumePlan::Continue { stage: 2 }
        );
    }

    /// P22: the app keeps its containers in `imports/` or `games/`, not at the root of Documents: a killed build of such a game is still offered for resume.
    #[test]
    fn a_kill_of_a_game_in_imports_or_games_is_offered_for_resume() {
        for dir in ["imports", "games"] {
            let d = TempDir::new(&format!("launch-kill-{dir}"));
            let docs = Docs::new(d.path());
            write(docs.join(dir).join("Grizzy.nsp"), "x");
            write(
                docs.running(),
                "2026-01-01T00:00:00.0000000Z pid 5\ngame=Grizzy.nsp",
            );
            let r = report_interrupted_run(&docs).unwrap();
            assert!(r.interrupted);
            let note = read_killed_note(&docs);
            assert_eq!(
                note.get("game").map(String::as_str),
                Some("Grizzy.nsp"),
                "{dir}"
            );
        }
        let d = TempDir::new("launch-kill-gone");
        let docs = Docs::new(d.path());
        write(
            docs.running(),
            "2026-01-01T00:00:00.0000000Z pid 5\ngame=Gone.nsp",
        );
        report_interrupted_run(&docs).unwrap();
        assert!(
            !docs.killed().exists(),
            "a game that is nowhere: no resume offer"
        );
    }

    #[test]
    fn a_kill_in_the_boot_is_a_games_end_not_a_builds() {
        let d = TempDir::new("launch-boot-kill");
        let docs = Docs::new(d.path());
        write(docs.join("Grizzy.nsp"), "x");
        write(
            docs.running(),
            "2026-01-01T00:00:00.0000000Z pid 5\ngame=Grizzy.nsp",
        );
        write(docs.killed(), "stale");
        write(
            docs.stage_file(),
            "stage 5/5: booting the guest (dlopen + dm_host_probe_boot -> nnMain; quit from the gear menu)\n",
        );
        let r = report_interrupted_run(&docs).unwrap();
        assert!(r.interrupted);
        assert!(
            !docs.killed().exists(),
            "no resume offer for a kill inside the boot"
        );
        assert!(
            r.notes
                .iter()
                .any(|n| n.contains("the chain log stops at the boot call"))
        );
    }

    #[test]
    fn the_designed_end_is_one_quiet_line() {
        let d = TempDir::new("launch-designed");
        let docs = Docs::new(d.path());
        write(docs.running(), "2026-01-01T00:00:00.0000000Z pid 5\ngame=x");
        write(docs.stage_file(), "stage 5/5: booting the guest (x)\n");
        write(
            docs.chain_log(),
            "[gameapp] the player ended the game: sending SIGTERM to self\n[gameapp] as-census at launch, before the .NET runtime: a\n",
        );
        write(docs.guest_log(), "[dm] graceful exit done\n");
        let r = report_interrupted_run(&docs).unwrap();
        assert!(!r.interrupted && r.kind == PreviousRun::PlayerEnd);
        assert!(r.notes.iter().any(|n| n.contains("quit the game")));
        assert!(!docs.running().exists());
    }

    /// An armed boot-only request found with an interrupted run is marked attempted: the launch after does not boot it again.
    #[test]
    fn an_interrupted_run_disarms_the_boot_only_request() {
        let d = TempDir::new("launch-kill-bootonly");
        let docs = Docs::new(d.path());
        let (fw, flat) = (
            docs.join("DmGameProbe.framework/DmGameProbe"),
            docs.join("extract/flat"),
        );
        write(&fw, "x");
        std::fs::create_dir_all(&flat).unwrap();
        write(docs.framework_stamp(), "app_build=B1\ngame=G\n");
        write(
            docs.boot_only(),
            "boot the framework that is already built and signed\n",
        );
        write(
            docs.running(),
            "2026-11-19T10:00:00.0000000Z pid 5\ngame=G\nbootonly=1",
        );
        let plan = decide_launch(&docs, &facts(&fw, &flat, "B1"));
        assert!(plan.interrupted);
        assert_eq!(plan.action, LaunchAction::Nothing);
        let req = std::fs::read_to_string(docs.boot_only()).unwrap();
        assert!(req.starts_with(BOOT_ONLY_ATTEMPTED), "{req}");
        let plan = decide_launch(&docs, &facts(&fw, &flat, "B1"));
        assert_eq!(
            plan.action,
            LaunchAction::Nothing,
            "the launch after the interrupted one does not boot it again"
        );
    }

    #[test]
    fn boot_only_request_on_launch() {
        let d = TempDir::new("launch-boot");
        let docs = Docs::new(d.path());
        let (fw, flat) = (
            docs.join("DmGameProbe.framework/DmGameProbe"),
            docs.join("extract/flat"),
        );
        write(&fw, "x");
        std::fs::create_dir_all(&flat).unwrap();
        write(docs.framework_stamp(), "app_build=B1\ngame=G\n");
        write(
            docs.boot_only(),
            "boot the framework that is already built and signed\n",
        );
        let plan = decide_launch(&docs, &facts(&fw, &flat, "B1"));
        assert_eq!(
            plan.action,
            LaunchAction::BootOnly,
            "an armed request is started by the launch (a reopen after a CLEAN end)"
        );
        write(
            docs.boot_only(),
            "attempted pid 6888: a boot started from this request and has not returned.\n",
        );
        let plan = decide_launch(&docs, &facts(&fw, &flat, "B1"));
        assert_eq!(
            plan.action,
            LaunchAction::Nothing,
            "an attempted request is never started on sight (no retry loop)"
        );
        assert!(
            docs.boot_only().exists(),
            "but it stays: a tap boots again for the price of a dlopen"
        );
        let plan = decide_launch(&docs, &facts(&fw, &flat, "B2"));
        assert_eq!(plan.action, LaunchAction::Nothing);
        assert!(
            !docs.boot_only().exists(),
            "a framework another build made is never booted: the request is withdrawn"
        );
        write(
            docs.boot_only(),
            "boot the framework that is already built and signed\n",
        );
        let mut f = facts(&fw, &flat, "B1");
        f.cannot_run_here = true;
        let plan = decide_launch(&docs, &f);
        assert_eq!(plan.action, LaunchAction::Nothing);
        assert!(
            !docs.boot_only().exists(),
            "a distribution certificate withdraws it (the 'starts again' loop)"
        );
        // a framework signed ad hoc for export only (no .p12 at the build): never booted at launch, the request is withdrawn
        write(
            docs.framework_stamp(),
            "app_build=B1\ngame=G\nbuilt=t\ncontent=\nsignature=adhoc-export\n",
        );
        write(
            docs.boot_only(),
            "boot the framework that is already built and signed\n",
        );
        let plan = decide_launch(&docs, &facts(&fw, &flat, "B1"));
        assert_eq!(plan.action, LaunchAction::Nothing);
        assert!(!docs.boot_only().exists());
        assert!(
            plan.notes.iter().any(|n| n.contains("export only")),
            "{:?}",
            plan.notes
        );
    }

    #[test]
    fn an_export_only_stamp_is_read_as_such() {
        let p = parse_framework_stamp(Some(
            "app_build=B\ngame=G.nsp\nbuilt=t\ncontent=\nsignature=adhoc-export\n",
        ))
        .unwrap();
        assert!(p.export_only);
        assert_eq!(
            classify_framework(true, Some("app_build=B\nsignature=adhoc-export\n"), "B"),
            FrameworkState::Fresh,
            "an export-only build is still this build's (Export IPA needs it)"
        );
        assert!(
            !parse_framework_stamp(Some("app_build=B\ngame=G\n"))
                .unwrap()
                .export_only
        );
        assert!(
            !parse_framework_stamp(Some("app_build=B\nsignature=device\n"))
                .unwrap()
                .export_only
        );
    }

    #[test]
    fn continue_at_launch_and_the_restart_end() {
        let d = TempDir::new("launch-continue");
        let docs = Docs::new(d.path());
        let (fw, flat) = (docs.join("fw"), docs.join("flat"));
        write(
            docs.continue_file(),
            "game=Grizzy.nsp\nstage=3\nwhy=memory\n",
        );
        let plan = decide_launch(&docs, &facts(&fw, &flat, "B"));
        assert_eq!(
            plan.action,
            LaunchAction::ContinueBuild {
                game: "Grizzy.nsp".into(),
                stage: 3,
                why: "memory between the rewrite and the shaders".into()
            }
        );
        write(docs.join("Grizzy.nsp"), "x");
        write(docs.boot_only(), "boot");
        prepare_continued_build(&docs, "Grizzy.nsp", 3, "killed").unwrap();
        assert_eq!(
            std::fs::read_to_string(docs.continue_run()).unwrap(),
            "game=Grizzy.nsp\nstage=3\nwhy=killed\n"
        );
        assert!(
            !docs.continue_file().exists() && !docs.boot_only().exists(),
            "a pending boot request would make the chain only boot"
        );
        // the chain ended on purpose: the marker goes, it is an end by design
        write(docs.continue_file(), "game=Grizzy.nsp\nstage=3\n");
        write(docs.running(), "x");
        assert_eq!(restart_end_by_design(&docs, 1, false), None);
        assert_eq!(restart_end_by_design(&docs, RESTART_RC, true), None);
        assert_eq!(
            restart_end_by_design(&docs, RESTART_RC, false).as_deref(),
            Some("Grizzy.nsp")
        );
        assert!(!docs.running().exists());
        // an empty continue request is dropped
        write(docs.continue_file(), "stage=3\n");
        let plan = decide_launch(&docs, &facts(&fw, &flat, "B"));
        assert_eq!(plan.action, LaunchAction::Nothing);
        assert!(!docs.continue_file().exists());
    }

    #[test]
    fn begin_run_writes_the_marker_and_consumes_args() {
        let d = TempDir::new("beginrun");
        let docs = Docs::new(d.path());
        write(docs.args(), "chain-only\n");
        let notes = begin_run(
            &docs,
            "boot-only (the framework is built and signed)",
            true,
            4242,
            1_795_082_400_000_000,
        );
        assert!(notes.is_empty());
        let m = std::fs::read_to_string(docs.running()).unwrap();
        assert!(
            m.starts_with("2026-11-19T10:00:00.0000000Z pid 4242\ngame=boot-only"),
            "{m}"
        );
        assert!(m.contains("\nbootonly=1"));
        assert!(docs.boot_only().exists());
        assert!(
            !docs.args().exists(),
            "a request is consumed where it is used, whichever path wrote it (trap 19)"
        );
        // an existing request (even attempted) is left as it is
        write(docs.boot_only(), "attempted pid 1");
        begin_run(&docs, "x", true, 1, 0);
        assert_eq!(
            std::fs::read_to_string(docs.boot_only()).unwrap(),
            "attempted pid 1"
        );
        // a marker that cannot be written is a note (the FFI's E_IO), not silence
        std::fs::remove_file(docs.running()).ok();
        std::fs::create_dir_all(docs.running().join("x")).unwrap();
        let notes = begin_run(&docs, "x", false, 1, 0);
        assert!(
            notes.iter().any(|n| n.contains("gameapp.running")),
            "{notes:?}"
        );
    }

    /// A game that calls `svcExitProcess` ends itself, then the host goes on writing into the guest
    /// log: the last line is not the exit line, so the classification used to read "killed or
    /// unknown" and every launch showed the interruption banner after a normal game exit.
    #[test]
    fn a_game_that_ended_itself_is_not_an_interruption() {
        let d = TempDir::new("launch-guest-exit");
        let docs = Docs::new(d.path());
        write(docs.join("Grizzy.nsp"), "x");
        write(
            docs.running(),
            "2026-01-01T00:00:00.0000000Z pid 5\ngame=Grizzy.nsp",
        );
        write(
            docs.stage_file(),
            "stage 5/5: booting the guest (dlopen + dm_host_probe_boot -> nnMain)\n",
        );
        write(
            docs.chain_log(),
            "[gameapp] dm_host_probe_boot(patched=\"x\" modules=\"main\", profile=\"p\")\n",
        );
        // the banner is written when a run's log opens (`log::FileLog::open`), before the guest's own
        // lines: the order the real journal has, and what lets the scan stop at a run's start
        write(
            docs.guest_log(),
            "==== guest output, pid 10757 (what the host and the game wrote to fd 1/2) ====\n\
             [dm] >>> nnMain\n\
             [dm] svcExitProcess\n\
             [dm] received svcExitProcess: graceful exit\n\
             [dm] graceful exit done (0.000 s)\n\
             [dm] [nvn] null device: 743 names\n",
        );
        assert_eq!(
            last_exit_cause_of(&docs.guest_log()).as_deref(),
            Some("[dm] received svcExitProcess: graceful exit")
        );
        let r = report_interrupted_run(&docs).unwrap();
        assert!(!r.interrupted, "{:?}", r.notes);
        assert_eq!(r.kind, PreviousRun::GuestExit);
        assert!(!docs.running().exists(), "the marker is consumed once");
        assert!(
            r.notes.iter().any(|n| n.contains("by the game itself")),
            "{:?}",
            r.notes
        );
    }

    /// The journal is append-only across launches: a clean exit of an EARLIER launch must not classify
    /// the launch that follows it, which was killed by jetsam (banner, no signal line, nothing after).
    /// Reading the whole file made that run read as "the game ended itself": no interruption banner,
    /// no diagnosis, and `Store::reconcile` did not count the failed start of an OTA host on trial.
    #[test]
    fn an_exit_cause_of_an_earlier_launch_does_not_classify_this_one() {
        let d = TempDir::new("launch-stale-cause");
        let docs = Docs::new(d.path());
        write(docs.join("Grizzy.nsp"), "x");
        write(
            docs.running(),
            "2026-01-01T00:00:00.0000000Z pid 5\ngame=Grizzy.nsp",
        );
        write(
            docs.stage_file(),
            "stage 5/5: booting the guest (dlopen + dm_host_probe_boot -> nnMain)\n",
        );
        write(
            docs.chain_log(),
            "[gameapp] dm_host_probe_boot(patched=\"x\" modules=\"main\", profile=\"p\")\n",
        );
        write(
            docs.guest_log(),
            "==== guest output, pid 100 (run 1: the game ended itself) ====\n\
             [dm] >>> nnMain\n\
             [dm] received svcExitProcess: graceful exit\n\
             [dm] graceful exit done (0.000 s)\n\
             \n\
             ==== guest output, pid 200 (run 2: killed, nothing written after the banner) ====\n",
        );
        assert_eq!(
            last_exit_cause_of(&docs.guest_log()),
            None,
            "run 1's cause is not run 2's"
        );
        let r = report_interrupted_run(&docs).unwrap();
        assert!(r.interrupted, "{:?}", r.notes);
        assert_eq!(r.kind, PreviousRun::KilledOrUnknown);
    }
}

/// Le journal de décisions borné (amélioration 9) : après coup, sur l'iPhone, la question est
/// « pourquoi ce bandeau / pourquoi ce lancement ? ». Une ligne par décision, avec sa raison.
#[cfg(test)]
mod decision_journal_tests {
    use super::*;
    use crate::testutil::{TempDir, write};

    #[test]
    fn a_killed_run_and_the_launch_after_it_both_leave_a_line() {
        let d = TempDir::new("decisions");
        let docs = Docs::new(d.path());
        // A previous run left its marker and no clean end anywhere: the kill verdict.
        write(docs.running(), "started 2026-01-01\n");
        write(docs.stage_file(), "[dm] build: stage 3\n");
        write(docs.chain_log(), "[dm] build: stage 3\n");
        let fw = d.join("DmGameProbe.framework/DmGameProbe");
        let flat = d.join("extract/flat");
        let plan = decide_launch(
            &docs,
            &LaunchFacts {
                current_build: "1.0",
                current_framework_id: "",
                cannot_run_here: false,
                framework: &fw,
                flat: &flat,
            },
        );
        assert!(plan.interrupted, "{:?}", plan.notes);
        let lines = hc_core::decisions::read(docs.root());
        assert!(lines.iter().any(|l| l.kind == "exit"), "{lines:?}");
        assert!(lines.iter().any(|l| l.kind == "launch"), "{lines:?}");
        assert!(
            lines.iter().all(|l| !l.fields.is_empty()),
            "every decision carries its reason: {lines:?}"
        );
    }

    #[test]
    fn a_killed_build_counts_only_a_container_file_named_in_the_known_folders() {
        let d = TempDir::new("killed-game");
        let docs = Docs::new(d.path());
        write(d.join("imports/game.nsp"), "x");
        std::fs::create_dir_all(d.join("games/folder.nsp")).unwrap();
        write(d.join("outside.nsp"), "x");
        let abs = d.join("imports/game.nsp").display().to_string();
        for (game, kept) in [
            ("game.nsp", true),
            ("folder.nsp", false),
            ("../imports/game.nsp", false),
            ("imports/game.nsp", false),
            (abs.as_str(), false),
        ] {
            let marker = format!("started 2026-01-01\ngame={game}\n");
            let got = record_killed_build(&docs, &marker, "[dm] build: stage 2", "2026-01-01");
            assert_eq!(got.is_some(), kept, "{game}");
        }
    }

    #[test]
    fn the_inputs_survive_the_journal_and_replay_to_the_same_decision() {
        for i in [
            LaunchInputs::default(),
            LaunchInputs {
                args: true,
                args_ok: true,
                ..Default::default()
            },
            LaunchInputs {
                interrupted: true,
                args: true,
                ..Default::default()
            },
            LaunchInputs {
                boot: true,
                boot_read: true,
                fw_fresh: true,
                ..Default::default()
            },
            LaunchInputs {
                boot: true,
                boot_read: true,
                fw_fresh: true,
                attempted: true,
                dist: true,
                ..Default::default()
            },
            LaunchInputs {
                cont: true,
                cont_game: true,
                ..Default::default()
            },
        ] {
            assert_eq!(
                LaunchInputs::decode(&i.encode()),
                Some(i.clone()),
                "{}",
                i.encode()
            );
        }
        assert_eq!(
            LaunchInputs::decode("args+from_the_future"),
            None,
            "an unknown fact is not guessed"
        );
        assert_eq!(
            launch_kind(&LaunchInputs {
                boot: true,
                boot_read: true,
                fw_fresh: true,
                ..Default::default()
            }),
            "BootOnly"
        );
        assert_eq!(
            launch_kind(&LaunchInputs {
                boot: true,
                boot_read: true,
                fw_fresh: true,
                export_only: true,
                ..Default::default()
            }),
            "Nothing"
        );
        assert_eq!(
            launch_kind(&LaunchInputs {
                interrupted: true,
                args: true,
                args_ok: true,
                ..Default::default()
            }),
            "Nothing"
        );
    }

    #[test]
    fn a_device_journal_replays_on_the_mac() {
        let d = TempDir::new("decisions-replay");
        let docs = Docs::new(d.path());
        let fw = d.join("DmGameProbe.framework/DmGameProbe");
        let flat = d.join("extract/flat");
        let f = LaunchFacts {
            current_build: "B",
            current_framework_id: "",
            cannot_run_here: false,
            framework: &fw,
            flat: &flat,
        };
        // a launch with nothing to do, then one after a kill, then one with an unreadable request
        decide_launch(&docs, &f);
        write(docs.running(), "started 2026-01-01\n");
        write(docs.stage_file(), "[dm] build: stage 3\n");
        decide_launch(&docs, &f);
        write(docs.continue_file(), "stage=3\n");
        decide_launch(&docs, &f);
        let mut text = fs::read_to_string(hc_core::decisions::path_in(docs.root())).unwrap();
        // a line of an older journal (no `in=`) and one whose recorded action this code would not take
        text.push_str("5\tlaunch\tkind=Nothing\taction=Nothing\n");
        text.push_str("6\tlaunch\tkind=BootOnly\tin=-\n");
        let r = replay_journal(&text);
        assert_eq!(r.len(), 5, "{r:?}");
        assert!(r[..3].iter().all(|x| x.matches() == Some(true)), "{r:?}");
        assert_eq!(r[3].matches(), None);
        assert_eq!(r[4].matches(), Some(false));
    }
}
