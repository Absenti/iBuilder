//! The player's Quit while the game is still starting: a cancel asked for around the dlopen ends the launch before the engine is used (`sys::boot::launch_cancelled`), leaves nothing the next
//! launch would judge or retry, and the same process still boots the game afterwards. So does the refusal of an engine from before the compressed shader libraries. The host is built by
//! clang here, as in `boot_spec.rs`; one test function, for the same reason. Skipped when clang is not installed.

mod common;

use common::library_image;
use ibuilder_pipeline::boot::boot_only;
use ibuilder_pipeline::ctx::Ctx;
use ibuilder_pipeline::env::ProcessEnv;
use ibuilder_pipeline::log::{Log, MemLog};
use ibuilder_pipeline::mock::{MockShaders, mock_tools};
use ibuilder_pipeline::stop;
use ibuilder_pipeline::sys::boot::{
    DlopenBoot, STAGE_CANCELLED, boot_refused_reload, game_in_process, host_handle, host_spent,
};
use ibuilder_pipeline::testutil::{TempDir, write};
use std::process::Command;
use std::sync::{Arc, Mutex};

const HOST_C: &str = r#"
#include <stdio.h>
int dm_host_probe_boot(const char *patched, const char *modules, const char *profile) {
    printf("[dm] >>> nnMain\n");
    fflush(stdout);
    return 0;
}
"#;

/// The chain log, raising `stop` when a line contains `on`: the player's tap at that moment.
struct TapLog {
    lines: Arc<MemLog>,
    tap: Mutex<Option<(&'static str, u8)>>,
}

impl Log for TapLog {
    fn line(&self, s: &str) {
        self.lines.line(s);
        let mut tap = self.tap.lock().unwrap();
        if let Some((on, kind)) = *tap
            && s.contains(on)
        {
            *tap = None;
            stop::request(kind);
        }
    }
}

#[test]
fn a_launch_cancelled_around_the_dlopen_runs_no_game_and_leaves_the_process_able_to_boot() {
    if Command::new("clang").arg("--version").output().is_err() {
        ibuilder_testkit::skip("clang is not installed");
        return;
    }
    let d = TempDir::new("boot-cancel");
    let docs = d.path().to_path_buf();
    write(docs.join("fakehost.c"), HOST_C);
    let host = docs.join("fakehost.dylib");
    let cc = Command::new("clang")
        .args(["-dynamiclib", "-o"])
        .arg(&host)
        .arg(docs.join("fakehost.c"))
        .output()
        .unwrap();
    assert!(
        cc.status.success(),
        "{}",
        String::from_utf8_lossy(&cc.stderr)
    );
    let tid = "0100DFA027504000";
    write(docs.join("profile.tsv"), format!("title_id\t{tid}\n"));
    write(
        docs.join(format!("profile-derived/{tid}/game.tsv")),
        format!("title_id\t{tid}\nmodules\tmain\n"),
    );
    write(
        docs.join(format!("shaders/{tid}/shader_map.tsv")),
        "package\tindex\tstage\tdm_ctl_sha16\tsource\nmain\t0\tvs\tabcdef0123456789\tx\n",
    );
    write(
        docs.join(format!("shaders/{tid}/b-cc0f2129e1de.img")),
        "LIBRARY",
    );
    std::fs::create_dir_all(docs.join("extract/flat")).unwrap();

    let chain_log = MemLog::new();
    let tap = Arc::new(TapLog {
        lines: chain_log.clone(),
        tap: Mutex::new(None),
    });
    let log = MemLog::new();
    let mut ctx: Ctx = Ctx::builder(&docs)
        .env(Arc::new(ProcessEnv::new()))
        .log(log.clone())
        .chain_log(tap.clone())
        .build();
    ctx.adapters.boot = Some(Arc::new(DlopenBoot::new(ctx.live.clone())));
    ctx.adapters.shaders = Some(Arc::new(MockShaders {
        shaders: 1,
        ..Default::default()
    }));
    ctx.adapters.tools = Some(mock_tools());
    ctx.cfg = ibuilder_pipeline::config::Config::parse(&format!(
        "extract_out={0}/extract\nframework_out={1}\nprofile={0}/profile.tsv\nromfs={0}/extract/RomFS.img\nmodules=main\nshader_chain=cc0f2129e1de\nboot_seconds=0\n",
        docs.display(),
        host.display()
    ));
    let mut launch = |on: Option<(&'static str, u8)>| {
        stop::clear(); // what `run_chain` does when a run starts
        write(docs.join("gameapp.boot-only"), "boot the framework\n");
        write(docs.join("gameapp.running"), "marker\nbootonly=1\n");
        *tap.tap.lock().unwrap() = on;
        let rc = boot_only(&mut ctx);
        assert!(
            tap.tap.lock().unwrap().is_none(),
            "the tap was never reached: {:?}",
            chain_log.lines()
        );
        rc
    };

    for (tap_at, where_) in [
        ("stage 5 boot: dlopen", "CANCELLED before the dlopen"),
        ("dlopen OK", "CANCELLED right after the dlopen"),
    ] {
        assert_ne!(launch(Some((tap_at, stop::CANCEL))), 0, "{tap_at}");
        let c = chain_log.lines().join("\n");
        assert!(c.contains(where_), "{c}");
        assert!(
            log.contains(&format!("stage 5 boot-only returned {STAGE_CANCELLED}, ")),
            "{:?}",
            log.lines()
        );
        assert!(!c.contains("dm_host_probe_boot(patched="), "{c}");
        // nothing for the next launch to retry or to call a kill, and no verdict on the engine host
        for f in [
            "gameapp.boot-only",
            "gameapp.running",
            "engine/boot.marker",
            "gameapp.load-blocked",
        ] {
            assert!(!docs.join(f).exists(), "{tap_at}: {f} is left");
        }
        assert!(host_handle().is_null() && !game_in_process() && !host_spent());
        assert!(!boot_refused_reload());
        assert!(std::env::var_os("PROBE_MODE").is_none());
    }

    // an engine from before the compressed libraries (no `dm_lib_pack_version`) is refused: no game runs in this process, so the app still lets the player go back to the built-in
    // engine (the OTA store) and prepare shaders, which both wait for a game that is over
    let library = docs.join(format!("shaders/{tid}/b-cc0f2129e1de.img"));
    std::fs::write(&library, library_image(true)).unwrap();
    assert_ne!(launch(None), 0);
    let c = chain_log.lines().join("\n");
    assert!(
        c.contains("stage 5 boot REFUSED: les shaders de ce jeu sont compress"),
        "{c}"
    );
    assert!(!c.contains("dm_host_probe_boot(patched="), "{c}");
    assert!(
        host_handle().is_null() && !game_in_process() && !host_spent(),
        "the refused engine reads as a game running in this process"
    );
    assert!(!docs.join("engine/boot.marker").exists());
    assert!(std::env::var_os("PROBE_MODE").is_none());
    std::fs::write(&library, "LIBRARY").unwrap();

    // a pause (iOS taking the background time back) is not the player's Quit, and the image mapped by the cancelled launch boots as a new one
    assert_eq!(
        launch(Some(("stage 5 boot: dlopen", stop::PAUSE))),
        0,
        "{:?}",
        chain_log.lines()
    );
    stop::clear();
    let guest = std::fs::read_to_string(docs.join("gameapp.guest.log")).unwrap();
    assert_eq!(guest.matches("[dm] >>> nnMain").count(), 1, "{guest}");
    assert!(host_spent());
}
