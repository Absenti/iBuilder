//! The record of an upstream refresh of a game's start-time tables (`Documents/profiles-refresh/<title ID>/`, docs/UPSTREAM-PROFILES.md
//! "Newer tables for a bundled game").
//!
//! The refresh itself (the requests, the comparison, the downloads) is `ibuilder_profile::refresh`; this module is the part the two crates share: what
//! a refreshed folder holds and how `refresh.txt` says where it came from, so `shaderpack::top_up_pack` (which puts a refreshed table beside the
//! shader map) reads exactly what the profile crate wrote.
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// `Documents/profiles-refresh`: one folder per title ID, beside `profiles-cache`
pub const PROFILES_REFRESH: &str = "profiles-refresh";
/// The record of one folder.
pub const RECORD: &str = "refresh.txt";
/// The tables a refresh may replace, because only the HOST reads them, at a start: the pipeline prewarm seed list (`pso_manifest.tsv.gz` / `pso_manifest.tsv`; its `G` rows
/// are the exception, see `shaderpack::refresh_pack_tables`), the shaders the Mac playtests asked for (`shader_seen.tsv`) and `bench.tsv`. The
/// tables that change the shader BUILD (`bf_want`, `dual_want`, `geo_mesh`, `shader_facts_manual`) and `game.tsv` (rendered into the build's inputs)
/// are never refreshed: a library built from one set must not meet another.
pub const REFRESHABLE: [&str; 4] = [
    "pso_manifest.tsv.gz",
    "pso_manifest.tsv",
    "shader_seen.tsv",
    "bench.tsv",
];

/// `Documents/profiles-refresh` beside a `profile-derived` folder (both are in Documents).
pub fn profiles_refresh_beside(derived_root: &Path) -> PathBuf {
    derived_root
        .parent()
        .unwrap_or(Path::new(""))
        .join(PROFILES_REFRESH)
}

/// One file of a refreshed folder: its name, size and git blob SHA-1 (the listing's, checked on arrival).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileRec {
    pub name: String,
    pub size: u64,
    pub blob: String,
}

/// `refresh.txt`. A record with no files is a game checked and found no newer than the bundle (its `tree` says which folder was compared).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Record {
    pub id: String,
    /// the upstream commit the folder was read at
    pub commit: String,
    /// the git tree SHA of `dm/games/<id>` at that commit: the same tree later means nothing in the folder changed
    pub tree: String,
    /// the last time this folder was compared with upstream
    pub checked_unix: u64,
    /// the last time a file of it was replaced
    pub changed_unix: u64,
    pub files: Vec<FileRec>,
    /// things the player may want to know (rows the host will skip, `game.tsv` keys that differ, ...), one line each
    pub notes: Vec<String>,
}

fn is_hex40(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

impl Record {
    pub fn to_text(&self) -> String {
        let mut s = String::from(
            "# Newer start-time tables from the engine's repository (docs/UPSTREAM-PROFILES.md): fetched by the app, checked, not edited by hand\n",
        );
        s.push_str(&format!("id\t{}\n", self.id));
        s.push_str(&format!("commit\t{}\n", self.commit));
        s.push_str(&format!("tree\t{}\n", self.tree));
        s.push_str(&format!("checked_unix\t{}\n", self.checked_unix));
        s.push_str(&format!("changed_unix\t{}\n", self.changed_unix));
        for f in &self.files {
            s.push_str(&format!("file\t{}\t{}\t{}\n", f.name, f.size, f.blob));
        }
        for n in &self.notes {
            s.push_str(&format!("note\t{}\n", n.replace(['\t', '\n', '\r'], " ")));
        }
        s
    }

    pub fn parse(text: &str) -> Option<Record> {
        let mut r = Record::default();
        for line in text.lines() {
            if line.starts_with('#') || line.trim().is_empty() {
                continue;
            }
            let c: Vec<&str> = line.split('\t').collect();
            match (c[0], c.len()) {
                ("id", 2) => r.id = c[1].into(),
                ("commit", 2) => r.commit = c[1].into(),
                ("tree", 2) => r.tree = c[1].into(),
                ("checked_unix", 2) => r.checked_unix = c[1].parse().ok()?,
                ("changed_unix", 2) => r.changed_unix = c[1].parse().ok()?,
                ("file", 4) => r.files.push(FileRec {
                    name: c[1].into(),
                    size: c[2].parse().ok()?,
                    blob: c[3].into(),
                }),
                ("note", 2) => r.notes.push(c[1].into()),
                _ => return None,
            }
        }
        let ok = r.id.len() == 16
            && is_hex40(&r.commit)
            && is_hex40(&r.tree)
            && r.files
                .iter()
                .all(|f| REFRESHABLE.contains(&f.name.as_str()) && is_hex40(&f.blob));
        ok.then_some(r)
    }

    pub fn read(dir: &Path) -> Option<Record> {
        Record::parse(&fs::read_to_string(dir.join(RECORD)).ok()?)
    }

    pub fn file(&self, name: &str) -> Option<&FileRec> {
        self.files.iter().find(|f| f.name == name)
    }

    /// Written beside and renamed: the record is whole or it is the old one.
    pub fn write(&self, dir: &Path) -> io::Result<()> {
        fs::create_dir_all(dir)?;
        let tmp = dir.join(format!(".{RECORD}.part"));
        fs::write(&tmp, self.to_text())?;
        fs::rename(&tmp, dir.join(RECORD))
    }
}

/// The refreshed copy of table `name` of game `tid` that top-up may use: the record says the file, and the file is there with the size the record names.
/// `(path, record of the file, commit)`.
pub fn refreshed_table(
    refresh_root: &Path,
    tid: &str,
    name: &str,
) -> Option<(PathBuf, FileRec, String)> {
    let dir = refresh_root.join(tid);
    let rec = Record::read(&dir)?;
    if rec.id != tid {
        return None;
    }
    let f = rec.file(name)?.clone();
    let p = dir.join(name);
    let m = fs::symlink_metadata(&p).ok()?;
    (m.is_file() && m.len() == f.size).then(|| (p, f, rec.commit.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const C: &str = "2caac44f409feff3d70c1db50dec7bb6921a5903";
    const T: &str = "ce013625030ba8dba906f756967f9e9ca394464a";

    #[test]
    fn a_record_round_trips_and_one_naming_another_file_is_refused() {
        let r = Record {
            id: "0100F2C0115B6000".into(),
            commit: C.into(),
            tree: T.into(),
            checked_unix: 7,
            changed_unix: 5,
            files: vec![FileRec {
                name: "pso_manifest.tsv".into(),
                size: 12,
                blob: T.into(),
            }],
            notes: vec!["2 rows".into()],
        };
        assert_eq!(Record::parse(&r.to_text()), Some(r.clone()));
        let bad = r
            .to_text()
            .replace("file\tpso_manifest.tsv", "file\tgame.tsv");
        assert_eq!(Record::parse(&bad), None, "game.tsv is never refreshed");
        assert_eq!(Record::parse(&r.to_text().replace(C, "abc")), None);
    }
}
