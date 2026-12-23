//! Upstream profiles bundled with the app: the `game.tsv` (and the small tables beside it) of every game upstream (`seedds/nxnative`
//! `dm/games/<title ID>/`) profiles and the engine tree the app is built from does not register, imported into `app/game-tables/<id>/`,
//! which `scripts/bundle-data.sh` already bundles as `dm/games/<id>/` (its third loop: a folder with a `game.tsv` the engine does not
//! register is copied whole, `*.tsv`). On the phone such a game is then a registered one: no network, no guess.
//!
//! Each folder passes the check the online path makes ([`crate::upstream::validate_dir`]: title ID, keys within the engine's schema plus
//! the keys of the engine's own tables ([`crate::upstream::known_keys`]), rendered, the pipeline list's rows read) before it is copied.
//! An imported folder carries [`MARKER`] (not a `.tsv`, so it is not bundled): the commit it came from and each file's git blob SHA-1. A
//! folder without it is hand-curated and never touched. An import run removes the imported folders it no longer imports (the game is
//! now registered by the engine, refused, or gone upstream), so an engine that starts registering a game is not overridden by an old copy.
//!
//! Where a game's profile comes from on the phone (`derive::derive`), first to last:
//! 1. this device's own corrections: a copy in `Documents/profile-derived/<id>/` with heap check notes, laid over 2 or 3 (and the
//!    per-game `env.txt` switches at boot, over everything);
//! 2. the bundled table, `dm/games/<id>/game.tsv`: the engine's, the hand-curated overrides of `app/game-tables`, and the upstream tables
//!    imported here;
//! 3. upstream asked online (`Documents/profiles-cache/<id>/`), only for a game none of 2 knows;
//! 4. the guessed (provisional) profile derived from the extraction.
use crate::upstream::{CONSUMED, SEED_LISTS, git_blob_sha1_file, is_title_id, validate_dir};
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

/// The record an imported folder carries (not a `.tsv`: `bundle-data.sh` copies `*.tsv` only, so it stays out of the app).
pub const MARKER: &str = "upstream.txt";

/// The files an import copies: what the online path takes ([`CONSUMED`]) but the pipeline lists. Those are large (up to 12 MiB), not
/// `*.tsv` when compressed (so not bundled), and the app's refresh and the shader pack's top-up bring them for a registered game.
pub fn imported_files() -> impl Iterator<Item = &'static str> {
    CONSUMED.into_iter().filter(|n| !SEED_LISTS.contains(n))
}

/// What one import run did.
#[derive(Debug, Default)]
pub struct Outcome {
    /// upstream folders with a `game.tsv`
    pub profiles: usize,
    /// upstream folders without one (a pipeline list only: left to the online path)
    pub without_profile: usize,
    /// registered by the engine tree: its table is bundled already
    pub registered: Vec<String>,
    /// a hand-curated folder of the destination has this id: kept as it is
    pub curated: Vec<String>,
    pub imported: Vec<String>,
    /// refused by the check, with the reason
    pub rejected: Vec<(String, String)>,
    /// imported before, not now: removed
    pub removed: Vec<String>,
}

fn ids_in(dir: &Path, with: impl Fn(&Path) -> bool) -> BTreeSet<String> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let id = e.file_name().to_string_lossy().into_owned();
            (is_title_id(&id) && e.path().is_dir() && with(&e.path())).then_some(id)
        })
        .collect()
}

/// Import every profile of `upstream_games` (a checkout of upstream's `dm/games`) the engine's `engine_games` does not register into
/// `dest` (`app/game-tables`). `source`: what the marker names as the origin (`seedds/nxnative@<commit>`; never a local path).
pub fn import(
    upstream_games: &Path,
    engine_games: &Path,
    dest: &Path,
    source: &str,
) -> std::io::Result<Outcome> {
    let mut out = Outcome::default();
    let known = crate::upstream::known_keys(engine_games);
    let registered = ids_in(engine_games, |p| p.join("game.tsv").is_file());
    if registered.is_empty() {
        // a wrong --bundle would import every upstream profile over the engine's own tables
        return Err(std::io::Error::other(format!(
            "{} registers no game: not an engine tree's dm/games",
            engine_games.display()
        )));
    }
    let curated = ids_in(dest, |p| !p.join(MARKER).exists());
    let before = ids_in(dest, |p| p.join(MARKER).is_file());
    for id in ids_in(upstream_games, |_| true) {
        let src = upstream_games.join(&id);
        if !src.join("game.tsv").is_file() {
            out.without_profile += 1;
            continue;
        }
        out.profiles += 1;
        if registered.contains(&id) {
            out.registered.push(id);
            continue;
        }
        if curated.contains(&id) {
            out.curated.push(id);
            continue;
        }
        if let Err(why) = validate_dir(&src, &id, &known) {
            out.rejected.push((id, why));
            continue;
        }
        let to = dest.join(&id);
        if to.exists() {
            fs::remove_dir_all(&to)?;
        }
        fs::create_dir_all(&to)?;
        let mut marker = format!(
            "# Imported from the engine's repository by `ibuilder-profile upstream-import` (crates/ibuilder-profile/src/bundled.rs): the run\n\
             # removes or replaces this folder. Delete this file to keep the folder as a hand-curated one.\nsource\t{source}\n"
        );
        for name in imported_files() {
            let f = src.join(name);
            if !f.is_file() {
                continue;
            }
            fs::copy(&f, to.join(name))?;
            let (len, sha) = git_blob_sha1_file(&f)?;
            marker.push_str(&format!("file\t{name}\t{len}\t{sha}\n"));
        }
        fs::write(to.join(MARKER), marker)?;
        out.imported.push(id);
    }
    for id in before {
        if !out.imported.contains(&id) {
            fs::remove_dir_all(dest.join(&id))?;
            out.removed.push(id);
        }
    }
    Ok(out)
}

/// Whether `dir` is an imported folder (it carries [`MARKER`]).
pub fn is_imported(dir: &Path) -> bool {
    dir.join(MARKER).is_file()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::upstream::{INERT_KEYS, SCHEMA_KEYS, git_blob_sha1};

    const TABLE: &str = "title_id\t{ID}\nprogram_id\t{ID}\nname\tGame {ID}\nromfs_marker\tData/a\nmodules\tmain sdk\nmem_reserve\t0x40000000\nmem_alias\t0x10000000\nmem_stack\t0x10000000\napp_pool\t0xCD500000\nbuild\tv0\t1.0\tmain=beef\n";

    fn table(id: &str) -> String {
        TABLE.replace("{ID}", id)
    }

    fn folder(root: &Path, id: &str, files: &[(&str, &str)]) {
        fs::create_dir_all(root.join(id)).unwrap();
        for (n, t) in files {
            fs::write(root.join(id).join(n), t).unwrap();
        }
    }

    /// The upstream profiles imported into `app/game-tables`: each one passes the online path's check against this host's schema (a key
    /// newer than the engine is only one the host does not read, as online), holds only the files an import takes, matches the record of
    /// where it came from, and names no local path.
    #[test]
    fn the_bundled_upstream_profiles_validate_and_match_their_record() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../app/game-tables");
        let known: BTreeSet<String> = SCHEMA_KEYS.iter().map(|s| s.to_string()).collect();
        let allowed: BTreeSet<&str> = imported_files().chain([MARKER]).collect();
        let mut checked = 0usize;
        for e in fs::read_dir(&root).unwrap().flatten() {
            let dir = e.path();
            let id = e.file_name().to_string_lossy().into_owned();
            if !is_imported(&dir) {
                continue;
            }
            let notes = validate_dir(&dir, &id, &known)
                .unwrap_or_else(|why| panic!("app/game-tables/{id}: {why}"));
            for n in &notes {
                assert!(
                    n.starts_with("game.tsv key(s) newer than this app's engine")
                        && INERT_KEYS.iter().any(|k| n.contains(k)),
                    "app/game-tables/{id}: {n}"
                );
            }
            let record = fs::read_to_string(dir.join(MARKER)).unwrap();
            assert!(
                record
                    .lines()
                    .any(|l| l.starts_with("source\tseedds/nxnative@")),
                "{id}: {record}"
            );
            let mut listed = BTreeSet::new();
            for l in record.lines().filter(|l| l.starts_with("file\t")) {
                let c: Vec<&str> = l.split('\t').collect();
                let data = fs::read(dir.join(c[1])).unwrap();
                assert_eq!(
                    (c[2], c[3]),
                    (
                        data.len().to_string().as_str(),
                        git_blob_sha1(&data).as_str()
                    ),
                    "{id}/{}",
                    c[1]
                );
                listed.insert(c[1].to_string());
            }
            for f in fs::read_dir(&dir).unwrap().flatten() {
                let n = f.file_name().to_string_lossy().into_owned();
                assert!(
                    allowed.contains(n.as_str()),
                    "{id}/{n}: not a file an import takes"
                );
                assert!(
                    n == MARKER || listed.contains(&n),
                    "{id}/{n}: not in {MARKER}"
                );
                let text = fs::read_to_string(f.path()).unwrap();
                assert!(
                    !text.contains("/Users/") && !text.contains("/home/"),
                    "{id}/{n} names a local path"
                );
            }
            assert!(listed.contains("game.tsv"), "{id}");
            checked += 1;
        }
        assert!(checked >= 100, "only {checked} imported upstream profiles");
    }

    #[test]
    fn an_import_takes_the_unregistered_profiles_that_pass_and_keeps_hand_curated_folders() {
        let d =
            std::env::temp_dir().join(format!("ibuilder-bundled-import-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        let (up, engine, dest) = (d.join("up"), d.join("engine"), d.join("dest"));
        let (reg, new, curated, bad, newer, lists) = (
            "0100000000001000",
            "0100000000002000",
            "0100000000003000",
            "0100000000004000",
            "0100000000005000",
            "0100000000006000",
        );
        folder(&engine, reg, &[("game.tsv", &table(reg))]);
        assert!(import(&up, &d.join("nothing"), &dest, "x").is_err()); // a wrong engine tree imports nothing
        folder(&up, reg, &[("game.tsv", &table(reg))]);
        folder(
            &up,
            new,
            &[
                ("game.tsv", &table(new)),
                ("gl_capture.tsv", "# gl\n"),
                ("README.md", "notes"),
                ("patches.py", "x = 1"),
            ],
        );
        folder(&up, curated, &[("game.tsv", &table(curated))]);
        folder(&up, bad, &[("game.tsv", &table(bad).replace(bad, reg))]);
        folder(
            &up,
            newer,
            &[("game.tsv", &(table(newer) + "future_unknown_key\t1\n"))],
        );
        folder(&up, lists, &[("pso_manifest.tsv", "")]);
        folder(&dest, curated, &[("game.tsv", "mine\n")]);
        let r = import(&up, &engine, &dest, "seedds/nxnative@abc").unwrap();
        assert_eq!((r.profiles, r.without_profile), (5, 1));
        assert_eq!(r.registered, [reg]);
        assert_eq!(r.curated, [curated]);
        assert_eq!(r.imported, [new]);
        let why: Vec<&str> = r.rejected.iter().map(|(_, w)| w.as_str()).collect();
        assert!(
            why[0].contains("says title_id") && why[1].contains("future_unknown_key"),
            "{why:?}"
        );
        let mut files: Vec<String> = fs::read_dir(dest.join(new))
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        files.sort();
        assert_eq!(files, ["game.tsv", "gl_capture.tsv", MARKER]);
        assert_eq!(
            fs::read_to_string(dest.join(curated).join("game.tsv")).unwrap(),
            "mine\n"
        );
        assert!(!dest.join(reg).exists());
        // the engine registers the game since: the imported copy goes (it would override the engine's table)
        folder(&engine, new, &[("game.tsv", &table(new))]);
        let r = import(&up, &engine, &dest, "seedds/nxnative@def").unwrap();
        assert_eq!(
            (r.imported.len(), r.removed.clone()),
            (0, vec![new.to_string()])
        );
        assert!(!dest.join(new).exists() && dest.join(curated).is_dir());
        let _ = fs::remove_dir_all(&d);
    }
}
