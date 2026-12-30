//! The seed lists the app downloads. The IPA only holds their index, `dm/games/pso_lists.tsv` (scripts/seed-lists.py), and the app fetches the one a game needs
//! into `Documents/seed-lists/<title ID>/pso_manifest.tsv.gz`, checked against the index's SHA-256 (`Engine/SeedLists.swift`). Nothing here asks the network.
//!
//! [`crate::tsv::game_table_sources`] names the folder right after the bundle, so the pack's top-up puts the list beside the shader map and stage 3 orders its
//! work by it ([`for_the_build`]). Without the list both go on. The mesh pairs (`G` rows) are in the index itself: the shader BUILD reads them, and a library
//! made without them would lack its mesh libraries for good.
use crate::ctx::Ctx;
use crate::seedlist::{SEED_GZ, count_rows, seed_in};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// `Documents/seed-lists`
pub const SEED_LISTS: &str = "seed-lists";
/// `dm/games/pso_lists.tsv` in the bundle
pub const INDEX: &str = "pso_lists.tsv";

/// `Documents/seed-lists` beside a `profile-derived` folder (both are in Documents).
pub fn seed_lists_beside(derived_root: &Path) -> PathBuf {
    derived_root
        .parent()
        .unwrap_or(Path::new(""))
        .join(SEED_LISTS)
}

/// What the index says of one game's list: enough to speak of it without holding it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// its data lines, as the engine counts them
    pub rows: u64,
    /// its git blob SHA-1 in the engine's repository
    pub blob: String,
}

/// The app's index. Empty for an app that still carries its lists (and for the Mac's `--bundle <engine tree>`): the folder of the game has them.
#[derive(Clone, Debug, Default)]
pub struct Index {
    entries: BTreeMap<String, Entry>,
    mesh: BTreeMap<String, String>,
}

impl Index {
    /// `games`: the bundle's `dm/games`
    pub fn read(games: &Path) -> Index {
        Index::parse(&fs::read_to_string(games.join(INDEX)).unwrap_or_default())
    }

    /// A line of another shape is not a row of this version: skipped, the rest is read (`scripts/seed-lists.py check` refuses an app that has one).
    pub fn parse(text: &str) -> Index {
        let mut x = Index::default();
        for line in text.lines().filter(|l| !l.starts_with('#')) {
            let c: Vec<&str> = line.split('\t').collect();
            if c[0] == "G" && c.len() == 4 {
                let rows = x.mesh.entry(c[1].to_string()).or_default();
                rows.push_str(&format!("G\t{}\t{}\n", c[2], c[3]));
            } else if c.len() >= 6
                && c[0].len() == 16
                && let Ok(rows) = c[4].parse()
            {
                x.entries.insert(
                    c[0].to_string(),
                    Entry {
                        rows,
                        blob: c[5].to_string(),
                    },
                );
            }
        }
        x
    }

    pub fn get(&self, tid: &str) -> Option<&Entry> {
        self.entries.get(tid)
    }

    /// The `G` rows of the game's list, as the list holds them.
    pub fn mesh_rows(&self, tid: &str) -> Option<&str> {
        self.mesh.get(tid).map(String::as_str)
    }
}

/// What stage 3 reads as the game's pipeline record when the app does not carry it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BuildList {
    /// the downloaded list
    Whole(PathBuf),
    /// no list on this device: its `G` rows alone, from the index
    MeshRows(String),
}

/// The pipeline record of a build whose table folder (`table`) lacks it: the downloaded list, else its mesh pairs. A table this device made or corrected
/// (`profile::apply_heap_check` copies `game.tsv` alone into `profile-derived`) takes the first list the game's other folders have. `None` for a folder that
/// holds a list of its own, for the upstream cache's, and for a game that has none.
pub fn for_the_build(ctx: &Ctx, tid: &str, table: &Path) -> Option<BuildList> {
    let games = ctx.bundle.join("dm").join("games");
    let own = games.join(tid);
    let corrected = table == ctx.docs.derived_dir(tid);
    if (table != own && !corrected) || crate::seedlist::has_seed(table) {
        return None;
    }
    let lists = seed_lists_beside(&ctx.docs.profile_derived()).join(tid);
    let from = if corrected {
        crate::tsv::game_table_sources(&ctx.docs.profile_derived(), &ctx.bundle, tid)
    } else {
        vec![lists]
    };
    if let Some(list) = from
        .iter()
        .map(|d| seed_in(d))
        .find(|p| count_rows(p).is_ok_and(|r| r.data > 0))
    {
        return Some(BuildList::Whole(list));
    }
    Index::read(&games)
        .mesh_rows(tid)
        .map(|rows| BuildList::MeshRows(rows.to_string()))
}

/// The downloaded list of `tid` that a work folder made by an app that carried it was signed with: the name it had there, and the file.
pub fn once_bundled(ctx: &Ctx, tid: &str, table: &Path) -> Option<(String, PathBuf)> {
    if table == ctx.docs.derived_dir(tid) {
        return None; // that folder never held it
    }
    match for_the_build(ctx, tid, table) {
        Some(BuildList::Whole(p)) if p.ends_with(SEED_GZ) => Some((SEED_GZ.to_string(), p)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{TempDir, write};

    pub const TID: &str = "0100416004C00000";
    pub const INDEX_TEXT: &str = "# c\nfile\tpso-lists-aa.bin\t10\taa\nurl\thttps://x/y.bin\n0100416004C00000\t0\t10\tbb\t17\tcc\t-\t-\nG\t0100416004C00000\tv1\tg1\nG\t0100416004C00000\tv2\tg2\nnonsense\n";

    #[test]
    fn the_index_says_the_rows_the_blob_and_the_mesh_pairs() {
        let x = Index::parse(INDEX_TEXT);
        assert_eq!(
            x.get(TID),
            Some(&Entry {
                rows: 17,
                blob: "cc".into()
            })
        );
        assert_eq!(x.mesh_rows(TID), Some("G\tv1\tg1\nG\tv2\tg2\n"));
        assert!(x.get("0100000000000000").is_none() && x.mesh_rows("url").is_none());
        assert!(Index::read(Path::new("/nowhere")).get(TID).is_none());
    }

    /// The build takes the downloaded list, the mesh pairs of the index without it (or when it is damaged), and nothing when the table is not the app's or carries its list.
    #[test]
    fn a_build_reads_the_downloaded_list_else_the_mesh_pairs() {
        let t = TempDir::new("seedstore");
        let ctx = Ctx::builder(t.join("Documents"))
            .bundle(t.join("app"))
            .build();
        let games = t.join("app/dm/games");
        let table = games.join(TID);
        write(table.join("game.tsv"), "name\tx\n");
        assert_eq!(
            for_the_build(&ctx, TID, &table),
            None,
            "no index, no list: as before"
        );
        write(games.join(INDEX), INDEX_TEXT);
        let mesh = BuildList::MeshRows("G\tv1\tg1\nG\tv2\tg2\n".into());
        assert_eq!(for_the_build(&ctx, TID, &table), Some(mesh.clone()));
        let list = t.join("Documents/seed-lists").join(TID).join(SEED_GZ);
        write(&list, [0x1f, 0x8b, 8, 0, 1, 2]);
        assert_eq!(
            for_the_build(&ctx, TID, &table),
            Some(mesh),
            "a damaged list is no list"
        );
        write(&list, "S\taa_b\t0\n");
        assert_eq!(
            for_the_build(&ctx, TID, &table),
            Some(BuildList::Whole(list.clone()))
        );
        assert_eq!(
            once_bundled(&ctx, TID, &table),
            Some((SEED_GZ.to_string(), list.clone()))
        );
        let derived = t.join("Documents/profile-derived").join(TID);
        assert_eq!(
            for_the_build(&ctx, TID, &derived),
            Some(BuildList::Whole(list)),
            "a table corrected on this device: its folder holds game.tsv alone"
        );
        assert_eq!(once_bundled(&ctx, TID, &derived), None);
        write(derived.join(crate::seedlist::SEED_TSV), "S\tcc_b\t0\n");
        assert_eq!(
            for_the_build(&ctx, TID, &derived),
            None,
            "this device's own table keeps what it holds"
        );
        write(table.join(SEED_GZ), "S\tbb_b\t0\n");
        assert_eq!(
            for_the_build(&ctx, TID, &table),
            None,
            "the bundle's own list wins"
        );
    }
}
