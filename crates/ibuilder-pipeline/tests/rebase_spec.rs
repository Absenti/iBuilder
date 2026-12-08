//! The app is reinstalled: its data container gets a new UUID and iOS moves the contents, but `Documents/gameapp.config` still names the old container with ABSOLUTE paths.
//! A boot-only launch (« Jouer ») must boot from the CURRENT container (device log 2026-11-30: « boot-only: no built framework at '.../CA06A73C-.../Documents/DmGameProbe.framework/... »).
//! The current container is a real folder shaped like iOS's (`.../Containers/Data/Application/<UUID>/Documents`), so the framework check is a real file check; the stale one is
//! written in the `/var/...` and the `/private/var/...` forms the OS reports (the unit tests of `rebase` cover the four combinations of both sides).

use ibuilder_pipeline::boot::boot_only;
use ibuilder_pipeline::chain::load_config;
use ibuilder_pipeline::ctx::Ctx;
use ibuilder_pipeline::log::MemLog;
use ibuilder_pipeline::mock::{MockBoot, MockShaders, mock_tools};
use ibuilder_pipeline::testutil::{TempDir, write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const A: &str = "CA06A73C-1111-4222-8333-444455556666";
const B: &str = "484391C8-AAAA-4BBB-8CCC-DDDDEEEEFFFF";
const TID: &str = "0100DFA027504000";
const CHAIN: &str = "cc0f2129e1de";

/// The config the app wrote under container `root` (a string: `/var/...` or `/private/var/...` as the OS reported it).
fn config_text(root: &str) -> String {
    let d = format!("{root}/Documents");
    format!(
        "extract_out={d}/extract\nexe_dir={d}/extract/ExeFS\nmodules=main\npatched_dir={d}/extract/rewrite\nframework_out={d}/DmGameProbe.framework/DmGameProbe\n\
         profile={d}/profile.tsv\nromfs={d}/extract/RomFS.img\nshader_manifest={d}/shader_manifest\nshader_packs={d}/shaders\nshader_chain={CHAIN}\nboot_seconds=1\n"
    )
}

/// A built game in `docs` (container B): framework, flat/, profile, library. Returns the framework path.
fn built_game(docs: &Path) -> PathBuf {
    let fw = docs.join("DmGameProbe.framework/DmGameProbe");
    write(&fw, "x");
    std::fs::create_dir_all(docs.join("extract/flat")).unwrap();
    write(docs.join("profile.tsv"), format!("title_id\t{TID}\n"));
    write(
        docs.join(format!("profile-derived/{TID}/game.tsv")),
        format!("title_id\t{TID}\nmodules\tmain\n"),
    );
    write(
        docs.join(format!("shaders/{TID}/shader_map.tsv")),
        "package\tindex\tstage\tdm_ctl_sha16\tsource\nmain\t0\tvs\tabcdef0123456789\tx\n",
    );
    write(docs.join(format!("shaders/{TID}/b-{CHAIN}.img")), "LIBRARY");
    write(docs.join("gameapp.boot-only"), "boot\n");
    fw
}

fn ctx_in(docs: &Path, bundle: &Path) -> (Ctx, Arc<MockBoot>, Arc<MemLog>) {
    let log = MemLog::new();
    let mut ctx = Ctx::builder(docs).bundle(bundle).log(log.clone()).build();
    let boot = Arc::new(MockBoot::default());
    ctx.adapters.boot = Some(boot.clone());
    ctx.adapters.shaders = Some(Arc::new(MockShaders {
        shaders: 1,
        ..Default::default()
    }));
    ctx.adapters.tools = Some(mock_tools());
    (ctx, boot, log)
}

fn run(stale_prefix: &str) {
    let tmp = TempDir::new("rebase");
    let base = tmp.path().to_string_lossy().into_owned();
    // container B is real; container A (the one the config names) does not exist any more
    let docs = Path::new(&base).join(format!("Containers/Data/Application/{B}/Documents"));
    let fw = built_game(&docs);
    let bundle = tmp
        .path()
        .join(format!("Containers/Bundle/Application/{B}/iBuilderNX.app"));
    std::fs::create_dir_all(&bundle).unwrap();
    write(
        docs.join("gameapp.config"),
        config_text(&format!("{stale_prefix}/Containers/Data/Application/{A}")),
    );
    let (mut ctx, boot, log) = ctx_in(&docs, &bundle);
    load_config(&mut ctx, Some(&docs.join("gameapp.config")));
    let said = log
        .lines()
        .iter()
        .filter(|l| l.contains("rebased onto the current container"))
        .count();
    assert_eq!(said, 1, "one line says it was rebased: {:?}", log.lines());
    assert_eq!(ctx.cfg.get("framework_out"), Some(&*fw.to_string_lossy()));
    let rc = boot_only(&mut ctx);
    assert_eq!(rc, 0, "{:?}", log.lines());
    let seen = boot.requests.lock().unwrap().clone();
    assert_eq!(seen.len(), 1, "{:?}", log.lines());
    assert!(
        seen[0].starts_with(&format!("{}|", fw.display())),
        "booted from container B: {}",
        seen[0]
    );
    assert!(!seen[0].contains(A), "{}", seen[0]);
    assert!(!log.contains("no built framework"), "{:?}", log.lines());
}

#[test]
fn a_config_of_container_a_boots_from_container_b_var() {
    run("/var/mobile");
}

#[test]
fn a_config_of_container_a_boots_from_container_b_private_var() {
    run("/private/var/mobile");
}

/// The control: the config as it was before the fix (no rebase) fails exactly like the device log.
#[test]
fn without_the_rebase_the_old_config_has_nothing_to_boot() {
    let tmp = TempDir::new("rebase-control");
    let base = tmp.path().to_string_lossy().into_owned();
    let docs = Path::new(&base).join(format!("Containers/Data/Application/{B}/Documents"));
    built_game(&docs);
    let (mut ctx, boot, log) = ctx_in(&docs, tmp.path());
    ctx.cfg = ibuilder_pipeline::config::Config::parse(&config_text(&format!(
        "/var/mobile/Containers/Data/Application/{A}"
    )));
    assert_eq!(boot_only(&mut ctx), 3);
    assert!(boot.requests.lock().unwrap().is_empty());
    assert!(log.contains("no built framework"));
}
