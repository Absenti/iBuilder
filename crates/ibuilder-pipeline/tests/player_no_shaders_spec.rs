//! An exported game « sans les shaders » (`crates/ibuilder-export`, manifest `shaders absent`): its player has NO library, cannot make one
//! (no `extract/ExeFS/main` in the IPA), and gets the library from a `<id>.shaders.tar` the main app made. What the pipeline owes it:
//! * its libraries are in the player's own writable `Documents/shaders/<cache profile>` (never taken for the read-only bundle folder);
//! * a boot with no library is REFUSED (`RC_NO_SHADER_LIBRARY`), with a line that says what to do: it never runs blind (a black screen);
//! * a tar in Documents is unpacked there at the boot, topped up with the game's small tables, and the game boots on it.

mod common;

use common::*;
use ibuilder_pipeline::boot::boot_only;
use ibuilder_pipeline::chain::RC_NO_SHADER_LIBRARY;
use ibuilder_pipeline::mock::{MockShaders, mock_tools};
use ibuilder_pipeline::shaderpack::{
    LibraryState, install_shader_packs, library_state, packs_are_the_apps, use_config_paths,
};
use ibuilder_pipeline::testutil::write;
use std::fs;
use std::sync::Arc;

const TID: &str = "0100DFA027504000";
const CHAIN: &str = "19d183a2b462";

/// A player: its framework and its rewritten modules in the bundle, its profile in Documents, a boot host, and the config the app writes for it
/// (`shader_packs=` is the cache profile folder under Documents/shaders; no `shader_build=0`).
fn player() -> (Fx, Arc<FakeBoot>) {
    let mut fx = Fx::new();
    fx.ctx.bundle = fx.p("bundle");
    fx.profile(&format!("title_id\t{TID}\n"));
    let fw = fx.p("bundle/Frameworks/DmGameProbe.framework/DmGameProbe");
    write(&fw, "x");
    write(
        fx.p("bundle/ExportedGame/extract/flat/main.patched.bin"),
        "x",
    );
    write(
        fx.p(&format!("profile-derived/{TID}/game.tsv")),
        "name\tz\n",
    );
    write(fx.p("gameapp.boot-only"), "boot\n");
    write(fx.p("gameapp.running"), "marker");
    let flat_parent = fx.p("bundle/ExportedGame/extract");
    let cfg = [
        ("framework_out", fw.to_string_lossy().into_owned()),
        ("extract_out", flat_parent.to_string_lossy().into_owned()),
        (
            "exe_dir",
            flat_parent.join("ExeFS").to_string_lossy().into_owned(),
        ),
        (
            "romfs",
            flat_parent.join("RomFS.img").to_string_lossy().into_owned(),
        ),
        ("modules", "main".into()),
        ("shader_chain", CHAIN.into()),
        (
            "shader_packs",
            fx.p("shaders/classic_v1").to_string_lossy().into_owned(),
        ),
    ];
    for (k, v) in cfg {
        fx.set_cfg(k, &v);
    }
    let boot = FakeBoot::new(fx.p("gameapp.boot-only"), "ok");
    fx.ctx.adapters.boot = Some(boot.clone());
    fx.ctx.adapters.shaders = Some(Arc::new(MockShaders {
        shaders: 1,
        ..Default::default()
    }));
    fx.ctx.adapters.tools = Some(mock_tools());
    use_config_paths(&mut fx.ctx);
    (fx, boot)
}

#[test]
fn the_players_documents_shaders_is_its_own_writable_folder_not_the_bundles() {
    let (fx, _) = player();
    assert_eq!(fx.ctx.shader_packs, fx.p("shaders/classic_v1"));
    assert!(packs_are_the_apps(&fx.ctx));
    assert!(
        !fx.log.any(|l| l.contains("an exported game")),
        "{:?}",
        fx.log.lines()
    );
    // ... while the legacy read-only library in the bundle is still told apart
    let mut other = Fx::new();
    other.set_cfg(
        "shader_packs",
        &other.p("bundle/ExportedGame/shaders").to_string_lossy(),
    );
    use_config_paths(&mut other.ctx);
    assert!(!packs_are_the_apps(&other.ctx));
}

#[test]
fn a_player_with_no_library_is_not_booted_and_says_what_to_do() {
    let (mut fx, boot) = player();
    assert_eq!(library_state(&fx.ctx, TID), LibraryState::Missing);
    let rc = boot_only(&mut fx.ctx);
    assert_eq!(rc, RC_NO_SHADER_LIBRARY, "{:?}", fx.log.lines());
    assert_eq!(
        boot.calls(),
        0,
        "the guest was never started: no black screen"
    );
    assert!(
        fx.log.any(|l| l.contains("REFUSED")),
        "{:?}",
        fx.log.lines()
    );
    assert!(
        fx.log.any(|l| l.contains(&format!("{TID}.shaders.tar"))
            && l.contains("does not translate its shaders")),
        "the log names the file the person must bring: {:?}",
        fx.log.lines()
    );
    // nothing was built in the bundle, nothing was made up in Documents
    assert!(
        !fx.p(&format!("shaders/classic_v1/{TID}/b-{CHAIN}.img"))
            .exists()
    );
    assert!(!fx.p("bundle/ExportedGame/shaders").exists());
}

#[test]
fn a_shaders_tar_in_the_players_documents_is_installed_there_topped_up_and_booted() {
    let (mut fx, boot) = player();
    // the game's small tables ride in the player's bundle (registered game) and never overwrite what the pack has
    write(
        fx.p(&format!("bundle/dm/games/{TID}/pso_manifest.tsv")),
        "C\tba079f68ae288dba_b\n",
    );
    write(
        fx.p(&format!("bundle/dm/games/{TID}/shader_seen.tsv")),
        "from-the-bundle\n",
    );
    let mut files = default_pack_files();
    files.push(("shader_seen.tsv", "from-the-pack\n"));
    files.push(("pack.txt", "game\t0100DFA027504000\nchain\t19d183a2b462\n"));
    make_pack(&fx.p(&format!("{TID}.shaders.tar")), TID, &files);
    assert_eq!(library_state(&fx.ctx, TID), LibraryState::TarWaiting);

    let rc = boot_only(&mut fx.ctx);
    assert_eq!(rc, 0, "{:?}", fx.log.lines());
    assert_eq!(boot.calls(), 1);

    let pack = fx.p(&format!("shaders/classic_v1/{TID}"));
    assert!(pack.join(format!("b-{CHAIN}.img")).is_file());
    assert!(
        !fx.p(&format!("{TID}.shaders.tar")).exists(),
        "the tar is the pack now"
    );
    assert_eq!(library_state(&fx.ctx, TID), LibraryState::Ready);
    // the host was pointed at the player's own writable pack
    let seen = boot.seen();
    assert_eq!(
        seen.msl.as_deref(),
        Some(pack.to_string_lossy().as_ref()),
        "{seen:?}"
    );
    // topped up where it lacked a table, never over one the pack had
    assert_eq!(
        fs::read_to_string(pack.join("pso_manifest.tsv")).unwrap(),
        "C\tba079f68ae288dba_b\n"
    );
    assert_eq!(
        fs::read_to_string(pack.join("shader_seen.tsv")).unwrap(),
        "from-the-pack\n"
    );
}

#[test]
fn a_shaders_tar_of_another_chain_is_not_ready_and_a_refused_one_stays_in_place() {
    let (mut fx, boot) = player();
    // a library of ANOTHER chain: the host would refuse it, so it is not « Ready »
    let pack = fx.p(&format!("shaders/classic_v1/{TID}"));
    write(pack.join("shader_map.tsv"), rows(2));
    write(pack.join("b-aaaaaaaaaaaa.img"), "OLD");
    assert_ne!(library_state(&fx.ctx, TID), LibraryState::Ready);
    // a tar whose members leave its folder is refused whole and stays where it is, the library is still missing
    let mut files = default_pack_files();
    files.push(("../../escape.txt", "x"));
    make_pack(&fx.p(&format!("{TID}.shaders.tar")), TID, &files);
    assert!(install_shader_packs(&fx.ctx).is_empty());
    assert!(fx.p(&format!("{TID}.shaders.tar")).exists());
    assert!(!fx.p("escape.txt").exists());
    let rc = boot_only(&mut fx.ctx);
    assert_eq!(rc, RC_NO_SHADER_LIBRARY, "{:?}", fx.log.lines());
    assert_eq!(boot.calls(), 0);
}

/// A pack made by another version of the app, opened by hand while the library is good: installed, it left the game without shaders.
#[test]
fn a_tar_of_another_chain_does_not_take_the_place_of_the_right_library() {
    let (fx, _boot) = player();
    let chain = fx.ctx.cfg.get_or("shader_chain", "").to_string();
    assert!(!chain.is_empty());
    let pack = fx.p(&format!("shaders/classic_v1/{TID}"));
    write(pack.join("shader_map.tsv"), rows(2));
    write(pack.join(format!("b-{chain}.img")), "OURS");
    let tar = fx.p(&format!("{TID}.shaders.tar"));
    make_pack(
        &tar,
        TID,
        &[("shader_map.tsv", "x\n"), ("b-aaaaaaaaaaaa.img", "OTHER")],
    );
    // the import asks the same question, to say it at once
    let refused = |c: &str| ibuilder_pipeline::shaderpack::replaces_library_of(c, &tar, &pack);
    assert!(refused(&chain).is_some_and(|w| w.contains("b-aaaaaaaaaaaa.img")));
    assert!(refused("aaaaaaaaaaaa").is_none());
    assert!(install_shader_packs(&fx.ctx).is_empty());
    assert_eq!(
        fs::read_to_string(pack.join(format!("b-{chain}.img"))).unwrap(),
        "OURS"
    );
    assert!(!tar.exists(), "it does not wait for the next start");
    assert!(fx.p(&format!("{TID}.shaders.tar.bad")).exists());
    assert_eq!(library_state(&fx.ctx, TID), LibraryState::Ready);
    // one of this app's chain still replaces it
    let ours = format!("b-{chain}.img");
    make_pack(&tar, TID, &[("shader_map.tsv", "x\n"), (&ours, "NEW")]);
    assert_eq!(install_shader_packs(&fx.ctx), vec![TID.to_string()]);
    assert_eq!(fs::read_to_string(pack.join(&ours)).unwrap(), "NEW");
}
