//! The files in `Documents` that say what a run is doing and how the previous one ended: their writers, their readers and their verdicts, as functions of the
//! files alone. What a launch does with them is the app's (`RunJournal.swift`, `ResumeBuild.swift`).
//!
//! | file | written by | meaning |
//! |---|---|---|
//! | `gameapp.running` | `begin_run` | a run began and has not finished; present at launch = the previous run was interrupted |
//! | `gameapp.boot-only` | the chain / `begin_run` | "boot the framework that is already built": armed, or marked `attempted` (a boot began from it and never came back) |
//! | `gameapp.stage` | the chain | the one-line current step |
//! | `gameapp.killed` | the app (`ResumeBuild.record`) | iOS ended a BUILD (memory): the library offers Resume |
//! | `gameapp.continue` / `.run` | the chain / the app | the chain ended on purpose before stage 3 (result 75); the next launch continues it |
//! | `gameapp.framework` | the chain, after signing | which build of the app (and which framework id) built the framework on disk, for which game |

use crate::layout::Docs;
use crate::util::utc_iso;
use std::fs;
use std::path::Path;

pub const BOOT_ONLY_ATTEMPTED: &str = "attempted";
/// The pipeline's result when it ends the chain on purpose to be restarted (`RESTART_RC`, EX_TEMPFAIL).
pub const RESTART_RC: i32 = 75;

// ---- classification (GameAppUi) -----------------------------------------------------------------------------------------------------------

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
    /// `shader_lib_pack=1`: the engine inside reads a library whose text is compressed (engine-patches-next/0790). A stamp without the line: it does not
    pub reads_packed_library: bool,
}

/// `ParseFrameworkStamp`: `key=value` lines (app_build, framework_id, game, content). `None` when there is no stamp or it names no build.
pub fn parse_framework_stamp(content: Option<&str>) -> Option<FrameworkStamp> {
    let content = content?;
    let (mut build, mut game, mut built, mut export_only) = (None, None, None, false);
    let mut framework_id = None;
    let (mut shader_chain, mut hyper_abi) = (None, None);
    let mut reads_packed_library = false;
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
            "shader_lib_pack" => reads_packed_library = value == "1",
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
            reads_packed_library,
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

/// Whether a framework stamped `stamp_build` / `stamp_framework_id` is THIS app's to boot without a rebuild:
/// - both sides name a framework id: they must be equal, and the app's own build id does not matter (an update that changed nothing a framework depends on
///   keeps every game playable);
/// - else (a stamp from before framework ids) the app build ids must be equal. An empty id on this side never matches.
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

/// `ClassifyFramework`: `on_disk`: the framework and the extraction it boots from are both there. FRESH when `framework_matches` says it is this app's (its framework id, or for
/// an older stamp its build id). A framework with no usable stamp is STALE: the safe reading of "I cannot tell who built this" is "not this build".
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

fn is_exit_line(l: &str) -> bool {
    l.contains("received ") && l.contains(": graceful exit")
}

/// The engine's own signal handler: `[dm] CRASH sig=11 addr=… pc=… lr=…`.
fn is_crash_line(l: &str) -> bool {
    l.contains("[dm] CRASH sig=")
}

/// The guest log's last exit-cause line (`[dm] received <cause>: graceful exit`, or `[dm] CRASH sig=`
/// if no exit line exists) in the LAST boot's section (`GUEST_RUN_BANNER` to the end; the whole file
/// when it has none). The log holds every boot of every game: a cause written by an EARLIER run must
/// never classify this one. `None` when the section holds no cause (or the log cannot be read).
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

/// A line `last_run_line_of` takes: not blank, not one of this launch's own census lines, and not one of the app's own (`[app] …`, `RunJournal.app`): the app writes its
/// compatibility report there at every launch, before the previous run is judged, and a heartbeat during a run. Neither says how a run ended.
fn is_run_line(line: &str) -> bool {
    !(line.trim().is_empty()
        || line.starts_with("[gameapp] as-census ")
        || line.starts_with("[gameapp] as-reserve:")
        || line.starts_with("[app] "))
}

/// `stage_line` is `gameapp.stage`, `chain_last` the `last_run_line_of` of the chain log, `guest_last` the last line of `gameapp.guest.log`, `exit_cause` the
/// guest log's `last_exit_cause_of`. Only a run that reached the boot can have ended at its time limit. A run whose guest called `svcExitProcess` and that
/// neither the player, the time limit nor a fault ended is `GuestExit`; one whose cause is the engine's `[dm] CRASH sig=` line is `FaultInGuest`. `guest_last`
/// naming either counts too.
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

/// The last line of `gameapp.chain.log` belonging to the previous run, read from the end (`last_line_where`), not whole.
pub fn last_run_line_of(path: &Path) -> String {
    crate::util::last_line_where(path, is_run_line)
        .ok()
        .flatten()
        .unwrap_or_else(|| "(none)".to_string())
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

/// What `BeginRun` does to the files before a run starts: a boot-only run makes sure the request exists (one marked `attempted` is left as it is), and the interrupted-run marker is
/// written.
pub fn begin_run(
    docs: &Docs,
    game: &str,
    boot_only: bool,
    pid: u32,
    now_micros: i64,
) -> Vec<String> {
    let mut notes = Vec::new();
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

/// One `app` line in the journal of `docs`, with the app's version and the device's model: a journal shared from a device says which app and which device wrote the lines after it.
pub fn set_journal_context(docs: &Docs, app: &str, device: &str) {
    let _ = hc_core::decisions::record(
        docs.root(),
        crate::util::now_secs(),
        "app",
        &[("version", app), ("device", device)],
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{TempDir, write};

    /// The verdict when the guest log names no exit cause.
    fn classify_previous_run(
        stage_line: Option<&str>,
        chain_last: Option<&str>,
        guest_last: Option<&str>,
    ) -> PreviousRun {
        classify_previous_run_exit(stage_line, chain_last, guest_last, None)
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
        // a caller with no framework id: the build ids decide, by their exact text
        let state = |stamp, build| classify_framework_id(true, stamp, build, "");
        let b = "20261117-173055-c842913";
        assert_eq!(state(Some(stamp), b), FrameworkState::Fresh);
        assert_eq!(state(Some("garbage"), b), FrameworkState::Stale);
        assert_eq!(state(Some(stamp), ""), FrameworkState::Stale);
        assert_eq!(state(Some(stamp), &b.to_uppercase()), FrameworkState::Stale);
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
        assert!(framework_matches("B", "f", "C", "f"));
        assert!(!framework_matches("B", "f", "B", "g"));
        assert!(framework_matches("B", "", "B", "g"));
        assert!(!framework_matches("", "", "", ""));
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
        let d = TempDir::new("guest-exit-cause");
        let guest_log = d.join("gameapp.guest.log");
        write(&guest_log, format!("{}\n", guest[..7].join("\n")));
        let cause = last_exit_cause_of(&guest_log);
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
        write(&guest_log, "[dm] >>> nnMain\n");
        assert_eq!(last_exit_cause_of(&guest_log), None);
        // C-2.2: a game that starts itself again (DELTARUNE's chapters, a change of language) leaves through the same exit
        for call in [
            "oe::RestartProgram",
            "oe::RequestToRelaunchApplication",
            "oe::ExecuteProgram",
        ] {
            let line = format!("[dm] received {call}: graceful exit");
            write(
                &guest_log,
                format!("{line}\n[dm] graceful exit done (0.000 s)\n"),
            );
            let cause = last_exit_cause_of(&guest_log);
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
        let d = TempDir::new("exit-wins-over-crash");
        let log = d.join("guest.log");
        for lines in [[exit, crash], [crash, exit]] {
            write(&log, format!("{}\n{}\n", lines[0], lines[1]));
            assert_eq!(last_exit_cause_of(&log).as_deref(), Some(exit));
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
    fn last_run_line_of_skips_this_launchs_own_lines() {
        let d = TempDir::new("last-run-line-of");
        let chain = d.join("gameapp.chain.log");
        let limit = "[gameapp] boot time limit 30 s reached: sending SIGTERM to self";
        let after = [
            "[gameapp] as-census at launch, before the .NET runtime: x",
            limit,
            "",
            "[gameapp] as-census at launch, nothing reserved: y",
            "[gameapp] as-reserve: skipped -- z",
        ];
        write(&chain, after.join("\n"));
        assert_eq!(last_run_line_of(&chain), limit);
        write(
            &chain,
            "[gameapp] dlopen OK\n[gameapp] as-census after the reservation: x\n",
        );
        assert_eq!(last_run_line_of(&chain), "[gameapp] dlopen OK");
        write(&chain, "");
        assert_eq!(last_run_line_of(&chain), "(none)");
        write(
            &chain,
            "\n[gameapp] as-census a\n \n[gameapp] as-reserve: b\n",
        );
        assert_eq!(last_run_line_of(&chain), "(none)");
    }

    #[test]
    fn an_export_only_stamp_is_read_as_such() {
        let p = parse_framework_stamp(Some(
            "app_build=B\ngame=G.nsp\nbuilt=t\ncontent=\nsignature=adhoc-export\n",
        ))
        .unwrap();
        assert!(p.export_only);
        assert_eq!(
            classify_framework_id(true, Some("app_build=B\nsignature=adhoc-export\n"), "B", ""),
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
    fn begin_run_writes_the_marker_and_keeps_an_existing_request() {
        let d = TempDir::new("beginrun");
        let docs = Docs::new(d.path());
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

    /// The guest log is append-only across launches, and the host goes on writing into it after the game's own exit: the cause is the last boot's (its banner
    /// is written by `log::FileLog::open`), wherever it stands in that section. An earlier boot's would make a run killed by jetsam read as "the game ended
    /// itself".
    #[test]
    fn the_exit_cause_is_the_last_boots_never_an_earlier_ones() {
        let d = TempDir::new("exit-cause");
        let log = d.join("gameapp.guest.log");
        let run1 = "==== guest output, pid 100 (run 1: the game ended itself) ====\n\
                    [dm] >>> nnMain\n\
                    [dm] svcExitProcess\n\
                    [dm] received svcExitProcess: graceful exit\n\
                    [dm] graceful exit done (0.000 s)\n\
                    [dm] [nvn] null device: 743 names\n";
        write(&log, run1);
        assert_eq!(
            last_exit_cause_of(&log).as_deref(),
            Some("[dm] received svcExitProcess: graceful exit")
        );
        write(
            &log,
            format!("{run1}\n==== guest output, pid 200 (run 2: killed, nothing written) ====\n"),
        );
        assert_eq!(
            last_exit_cause_of(&log),
            None,
            "run 1's cause is not run 2's"
        );
    }
}
