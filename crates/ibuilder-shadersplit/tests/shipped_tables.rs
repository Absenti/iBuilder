//! Every game table the app ships is a profile the split takes, and a game without NVN shaders ends its split with none, which is what sends the build to the GL / Vulkan layer
//! (`ibuilder_pipeline::layers::try_layers`). 11 of the engine's games had no `shader_note` and could not be built: LIMBO, The Talos Principle, Return to Monkey Island...

use ibuilder_shadersplit::game::{Game, Profile};
use ibuilder_shadersplit::{NoGate, Ruzstd, SplitOptions, split};
use std::path::{Path, PathBuf};

fn tables(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|e| Some(e.ok()?.path()))
        .filter(|p| p.join("game.tsv").is_file())
        .collect();
    v.sort();
    v
}

/// an uncompressed NSO of 4 KiB of text: a main with nothing in it
fn empty_main() -> Vec<u8> {
    let mut h = vec![0u8; 0x1100];
    h[..4].copy_from_slice(b"NSO0");
    for (at, v) in [
        (0x10, 0x100u32),
        (0x18, 0x1000),
        (0x20, 0x1100),
        (0x24, 0x1000),
        (0x30, 0x1100),
        (0x34, 0x1000),
    ] {
        h[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }
    h
}

/// Each table read as the split reads it; the ones without a note then split on an empty RomFS. (tables, those without a note)
fn check(dir: &Path, name: &str) -> (usize, usize) {
    let work = ibuilder_testkit::temp_dir().join(name);
    let (romfs, main) = (work.join("RomFS"), work.join("main"));
    std::fs::create_dir_all(&romfs).unwrap();
    std::fs::write(&main, empty_main()).unwrap();
    let (mut bad, mut unnoted) = (Vec::new(), 0);
    let all = tables(dir);
    for t in &all {
        let id = t.file_name().unwrap().to_string_lossy().into_owned();
        let game = Game::load(dir, &id).unwrap();
        let noted = game.get("shader_note").is_some();
        if let Err(e) = Profile::from_game(game) {
            bad.push(e);
        } else if !noted {
            unnoted += 1;
            let (pkg, out) = (work.join("pkg"), work.join("tables"));
            let o = SplitOptions::single(&romfs, &main, &pkg, &out, dir, &id);
            match split(&o, &Ruzstd, &NoGate, &|_| {}) {
                Ok(s) if s.shaders == 0 => {}
                Ok(s) => bad.push(format!("{id}: {} shaders in nothing", s.shaders)),
                Err(e) => bad.push(format!("{id}: {e}")),
            }
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
    (all.len(), unnoted)
}

#[test]
fn every_table_of_the_repository_is_taken_by_the_split() {
    let dir = ibuilder_testkit::repo_root().join("app/game-tables");
    let (n, unnoted) = check(&dir, "tables-app");
    assert!(
        n > 100 && unnoted > 0,
        "{n} tables, {unnoted} without a note"
    );
}

/// The other games' tables come with the engine, which is not in the repository
#[test]
fn every_table_of_the_engine_is_taken_by_the_split() {
    let target = ibuilder_testkit::repo_root().join("target");
    let Some(dir) = ibuilder_testkit::local_env("IBUILDER_ENGINE_DM")
        .map(PathBuf::from)
        .into_iter()
        .chain(["host-work-next/engine/dm", "deps/engine/dm"].map(|d| target.join(d)))
        .map(|dm| dm.join("games"))
        .find(|d| !tables(d).is_empty())
    else {
        ibuilder_testkit::skip(
            "no engine tree (target/host-work-next/engine, target/deps/engine, or IBUILDER_ENGINE_DM=<engine>/dm): its game tables were not read",
        );
        return;
    };
    let (n, unnoted) = check(&dir, "tables-engine");
    eprintln!("{}: {n} tables, {unnoted} without a note", dir.display());
}
