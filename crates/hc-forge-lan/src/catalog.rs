//! A games folder, read once and then served by title id.
//!
//! Layout served:
//!
//! ```text
//! <root>/<TitleID>/game.tsv     key<TAB>value rows, `#` comments (the engine's own profile table)
//! <root>/<TitleID>/framework    the payload bytes (any single file; `payload=` can name another)
//! ```
//!
//! `game.tsv` keys read here: `title_id` (must match the folder), `name`, `version`, `payload`
//! (a relative file inside the game folder; defaults to `framework`, else `game.nsp`, `game.nup`,
//! `payload.bin`, else the only non-`game.tsv` regular file), and `sha256` (64 hex chars; when
//! absent the server hashes the payload once at scan time and caches it in the [`Catalog`]).
//!
//! A payload path is canonicalized and must stay inside the game folder: `..`, absolute paths and
//! symlinks that escape it are refused with [`Error::UnsafePath`].

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::error::{Error, Result};
use crate::proto::GameEntry;

/// Default payload names, tried in this order when `game.tsv` has no `payload` row.
pub const DEFAULT_PAYLOADS: [&str; 5] = [
    "framework",
    "game.nsp",
    "game.nup",
    "payload.bin",
    "game.bin",
];

#[derive(Debug)]
pub struct Catalog {
    root: PathBuf,
    canonical_root: PathBuf,
    games: Vec<GameEntry>,
    /// Title id (uppercase) -> the folder it actually lives in, preserving the on-disk case.
    dirs: BTreeMap<String, PathBuf>,
    /// Title id (uppercase) -> relative payload path inside `dirs[id]` (supports subdirectories).
    payloads: BTreeMap<String, PathBuf>,
}

impl Catalog {
    /// Scans `root` (one sub-folder per game). A sub-folder without `game.tsv` is ignored; a
    /// sub-folder with an unreadable or unsafe `game.tsv` is an error, not a silent omission.
    pub fn load(root: impl AsRef<Path>) -> Result<Catalog> {
        let root = root.as_ref();
        let canonical_root = fs::canonicalize(root).map_err(|e| {
            Error::Io(std::io::Error::new(
                e.kind(),
                format!("{}: {e}", root.display()),
            ))
        })?;
        let mut dirs: Vec<PathBuf> = fs::read_dir(&canonical_root)?
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.is_dir() && p.join("game.tsv").is_file())
            .collect();
        dirs.sort();
        let mut games = Vec::with_capacity(dirs.len());
        let mut by_id = BTreeMap::new();
        let mut payloads = BTreeMap::new();
        for dir in dirs {
            let (entry, dir_canonical, rel_payload) = load_game(&canonical_root, &dir)?;
            if by_id.contains_key(&entry.title_id) {
                return Err(Error::Protocol(format!(
                    "{}: title id {} appears twice in {}",
                    dir.display(),
                    entry.title_id,
                    canonical_root.display()
                )));
            }
            by_id.insert(entry.title_id.clone(), dir_canonical);
            payloads.insert(entry.title_id.clone(), rel_payload);
            games.push(entry);
        }
        games.sort_by(|a, b| a.title_id.cmp(&b.title_id));
        Ok(Catalog {
            root: canonical_root.clone(),
            canonical_root,
            games,
            dirs: by_id,
            payloads,
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn games(&self) -> &[GameEntry] {
        &self.games
    }

    pub fn get(&self, title_id: &str) -> Option<&GameEntry> {
        let want = title_id.to_ascii_uppercase();
        self.games.iter().find(|g| g.title_id == want)
    }

    /// Opens the payload of a game, re-checking that it is still inside the game's own folder
    /// (a payload or game folder replaced by a symlink after the scan must not escape it).
    pub fn open_payload(&self, title_id: &str) -> Result<(File, GameEntry)> {
        let entry = self
            .get(title_id)
            .cloned()
            .ok_or_else(|| Error::NotFound(format!("game {title_id}")))?;
        let dir = self
            .dirs
            .get(&entry.title_id)
            .ok_or_else(|| Error::NotFound(format!("folder of game {title_id}")))?
            .clone();
        let rel = self
            .payloads
            .get(&entry.title_id)
            .map(PathBuf::as_path)
            .unwrap_or_else(|| Path::new(&entry.payload_name));
        let path = dir.join(rel);
        let canonical = fs::canonicalize(&path)
            .map_err(|e| Error::NotFound(format!("{}: {e}", path.display())))?;
        if !canonical.starts_with(&dir) || !canonical.starts_with(&self.canonical_root) {
            return Err(Error::UnsafePath(format!(
                "{} escapes {}",
                canonical.display(),
                dir.display()
            )));
        }
        let file = File::open(&canonical)?;
        Ok((file, entry))
    }
}

fn load_game(root: &Path, dir: &Path) -> Result<(GameEntry, PathBuf, PathBuf)> {
    let dir_name = dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or_else(|| Error::Protocol(format!("{}: no folder name", dir.display())))?;
    let title_id = dir_name.to_ascii_uppercase();
    if !is_title_id(&title_id) {
        return Err(Error::Protocol(format!(
            "{}: folder name is not a 16-hex-digit title id",
            dir.display()
        )));
    }
    let tsv_path = dir.join("game.tsv");
    let text = fs::read_to_string(&tsv_path).map_err(|e| {
        Error::Io(std::io::Error::new(
            e.kind(),
            format!("{}: {e}", tsv_path.display()),
        ))
    })?;
    let rows = parse_tsv(&text);

    if let Some(v) = rows.get("title_id").and_then(|v| v.first()) {
        let declared = v.to_ascii_uppercase();
        if declared != title_id {
            return Err(Error::Protocol(format!(
                "{}: game.tsv declares title_id {declared}, folder is {title_id}",
                dir.display()
            )));
        }
    }

    let name = rows
        .get("name")
        .and_then(|v| v.first())
        .filter(|s| !s.is_empty())
        .cloned()
        .unwrap_or_else(|| title_id.clone());
    let version = rows
        .get("version")
        .and_then(|v| v.first())
        .filter(|s| !s.is_empty())
        .cloned()
        .or_else(|| {
            rows.get("build")
                .and_then(|v| v.first())
                .filter(|s| !s.is_empty())
                .cloned()
        })
        .unwrap_or_else(|| "0.0.0".to_string());

    let dir_canonical = fs::canonicalize(dir).map_err(|e| {
        Error::Io(std::io::Error::new(
            e.kind(),
            format!("{}: {e}", dir.display()),
        ))
    })?;
    if !dir_canonical.starts_with(root) {
        return Err(Error::UnsafePath(format!(
            "{} escapes {}",
            dir_canonical.display(),
            root.display()
        )));
    }

    let payload_path = match rows.get("payload").and_then(|v| v.first()) {
        Some(rel) => resolve_relative(&dir_canonical, rel)?,
        None => pick_default_payload(&dir_canonical)?,
    };
    let canonical = fs::canonicalize(&payload_path)
        .map_err(|e| Error::NotFound(format!("{}: {e}", payload_path.display())))?;
    if !canonical.starts_with(&dir_canonical) {
        return Err(Error::UnsafePath(format!(
            "{} escapes {}",
            canonical.display(),
            dir_canonical.display()
        )));
    }
    let meta = fs::metadata(&canonical)?;
    if !meta.is_file() {
        return Err(Error::Protocol(format!(
            "{}: payload is not a regular file",
            canonical.display()
        )));
    }

    let declared_sha = rows
        .get("sha256")
        .and_then(|v| v.first())
        .map(|s| parse_sha(s))
        .transpose()?;
    let sha256 = match declared_sha {
        Some(h) => Some(h),
        None => Some(sha256_file(&canonical)?),
    };
    let payload_name = canonical
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or_else(|| {
            Error::Protocol(format!("{}: payload has no file name", canonical.display()))
        })?;
    let rel_payload = canonical
        .strip_prefix(&dir_canonical)
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|_| PathBuf::from(&payload_name));

    Ok((
        GameEntry {
            title_id,
            name,
            version,
            size: meta.len(),
            sha256,
            payload_name,
        },
        dir_canonical,
        rel_payload,
    ))
}

fn resolve_relative(dir: &Path, rel: &str) -> Result<PathBuf> {
    let rel = rel.trim();
    if rel.is_empty() {
        return Err(Error::UnsafePath("empty payload row".into()));
    }
    let p = Path::new(rel);
    if p.is_absolute() {
        return Err(Error::UnsafePath(format!("payload {rel:?} is absolute")));
    }
    for c in p.components() {
        match c {
            Component::Normal(_) | Component::CurDir => {}
            _ => {
                return Err(Error::UnsafePath(format!(
                    "payload {rel:?} contains a parent/root component"
                )));
            }
        }
    }
    Ok(dir.join(p))
}

fn pick_default_payload(dir: &Path) -> Result<PathBuf> {
    for name in DEFAULT_PAYLOADS {
        let p = dir.join(name);
        if p.is_file() {
            return Ok(p);
        }
    }
    let mut others: Vec<PathBuf> = fs::read_dir(dir)?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_file())
        .filter(|p| p.file_name().map(|n| n != "game.tsv").unwrap_or(false))
        .collect();
    others.sort();
    match others.len() {
        1 => Ok(others.remove(0)),
        0 => Err(Error::NotFound(format!(
            "{}: no payload file",
            dir.display()
        ))),
        _ => Err(Error::Protocol(format!(
            "{}: several candidate payloads; add a `payload` row to game.tsv",
            dir.display()
        ))),
    }
}

/// `key<TAB>values...` rows, `#` comments; the first row of a key wins (profile semantics).
fn parse_tsv(text: &str) -> BTreeMap<String, Vec<String>> {
    let mut rows: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        let mut cells = line.split('\t').map(|c| c.trim().to_string());
        let key = cells.next().unwrap_or_default();
        if key.is_empty() {
            continue;
        }
        let values: Vec<String> = cells.collect();
        rows.entry(key).or_insert(values);
    }
    rows
}

fn is_title_id(s: &str) -> bool {
    s.len() == 16 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn parse_sha(s: &str) -> Result<[u8; 32]> {
    let s = s.trim();
    if s.len() != 64 || !s.is_ascii() {
        return Err(Error::Protocol(format!(
            "sha256 row must be 64 hex chars, got {s:?}"
        )));
    }
    let mut out = [0u8; 32];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16)
            .map_err(|_| Error::Protocol(format!("sha256 row is not hex: {s}")))?;
    }
    Ok(out)
}

/// SHA-256 of a whole file, streamed (1 MiB buffer) — never loads a 20 GB payload in memory.
pub fn sha256_file(path: &Path) -> Result<[u8; 32]> {
    sha256_file_with_cancel(path, &std::sync::atomic::AtomicBool::new(false))
}

/// [`sha256_file`] that looks at `cancel` before each 1 MiB block and stops with [`Error::Cancelled`] once it is set: hashing a game of several GB takes seconds,
/// and a cancel must not wait for it. The file is only read.
pub fn sha256_file_with_cancel(
    path: &Path,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<[u8; 32]> {
    let mut f = File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(tag: &str) -> PathBuf {
        let p =
            std::env::temp_dir().join(format!("hc-forge-lan-catalog-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
    }

    fn game(root: &Path, id: &str, tsv: &str, payload: &[u8]) -> PathBuf {
        let d = root.join(id);
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("game.tsv"), tsv).unwrap();
        fs::write(d.join("framework"), payload).unwrap();
        d
    }

    #[test]
    fn scans_two_games_and_hashes_them() {
        let root = temp_root("scan");
        game(
            &root,
            "0100AAAAAAAAAAAA",
            "name\tGame A\nversion\t1.0.0\n",
            b"aaaa",
        );
        game(&root, "0100bbbbbbbbbbbb", "name\tGame B\n", b"bbbbbb");
        let c = Catalog::load(&root).unwrap();
        assert_eq!(c.games().len(), 2);
        assert_eq!(c.games()[0].title_id, "0100AAAAAAAAAAAA");
        assert_eq!(c.games()[0].name, "Game A");
        assert_eq!(c.games()[0].size, 4);
        assert_eq!(
            c.games()[0].sha256.unwrap(),
            <[u8; 32]>::try_from(Sha256::digest(b"aaaa").as_slice()).unwrap()
        );
        assert_eq!(c.games()[1].title_id, "0100BBBBBBBBBBBB");
        assert_eq!(c.games()[1].version, "0.0.0");
        assert!(
            c.get("0100aaaaaaaaaaaa").is_some(),
            "title id lookup is case-insensitive"
        );
        // The folder is lowercase on disk; GET must still find it.
        let (mut f, entry) = c.open_payload("0100bbbbbbbbbbbb").unwrap();
        let mut payload = Vec::new();
        f.read_to_end(&mut payload).unwrap();
        assert_eq!(payload, b"bbbbbb");
        assert_eq!(entry.payload_name, "framework");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn payload_row_may_name_another_file() {
        let root = temp_root("payload-row");
        let d = game(
            &root,
            "0100AAAAAAAAAAAA",
            "payload\tdata/game.nsp\n",
            b"ignored",
        );
        fs::create_dir_all(d.join("data")).unwrap();
        fs::write(d.join("data/game.nsp"), b"payload bytes").unwrap();
        let c = Catalog::load(&root).unwrap();
        assert_eq!(c.games()[0].payload_name, "game.nsp");
        assert_eq!(c.games()[0].size, 13);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn declared_sha256_is_used_without_hashing() {
        let root = temp_root("declared-sha");
        let sha = crate::hex(Sha256::digest(b"x").as_slice());
        game(&root, "0100AAAAAAAAAAAA", &format!("sha256\t{sha}\n"), b"x");
        let c = Catalog::load(&root).unwrap();
        assert_eq!(
            c.games()[0].sha256.unwrap(),
            <[u8; 32]>::try_from(Sha256::digest(b"x").as_slice()).unwrap()
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn escaping_payload_is_refused() {
        let root = temp_root("escape");
        let d = game(&root, "0100AAAAAAAAAAAA", "payload\t../outside.bin\n", b"x");
        fs::write(root.join("outside.bin"), b"secret").unwrap();
        let e = Catalog::load(&root).unwrap_err();
        assert!(matches!(e, Error::UnsafePath(_)), "{e:?}");
        fs::remove_dir_all(&root).unwrap();
        let _ = d;
    }

    #[test]
    fn several_candidate_payloads_without_a_row_is_an_error() {
        let root = temp_root("ambiguous");
        let d = root.join("0100AAAAAAAAAAAA");
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("game.tsv"), "").unwrap();
        fs::write(d.join("one.bin"), b"1").unwrap();
        fs::write(d.join("two.bin"), b"2").unwrap();
        let e = Catalog::load(&root).unwrap_err();
        assert!(matches!(e, Error::Protocol(_)), "{e:?}");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn opening_a_payload_refuses_a_swapped_symlink() {
        #[cfg(unix)]
        {
            let root = temp_root("swap");
            let outside = temp_root("swap-outside");
            fs::write(outside.join("secret.bin"), b"secret").unwrap();
            let d = game(&root, "0100AAAAAAAAAAAA", "", b"x");
            let c = Catalog::load(&root).unwrap();
            fs::remove_file(d.join("framework")).unwrap();
            std::os::unix::fs::symlink(outside.join("secret.bin"), d.join("framework")).unwrap();
            let e = c.open_payload("0100AAAAAAAAAAAA").unwrap_err();
            assert!(matches!(e, Error::UnsafePath(_)), "{e:?}");
            fs::remove_dir_all(&root).unwrap();
            fs::remove_dir_all(&outside).unwrap();
        }
    }

    #[test]
    fn symlink_to_sibling_game_is_refused_at_load() {
        #[cfg(unix)]
        {
            let root = temp_root("sibling-load");
            let a = game(&root, "0100AAAAAAAAAAAA", "", b"a");
            let b = game(&root, "0100BBBBBBBBBBBB", "", b"secret-b");
            fs::remove_file(a.join("framework")).unwrap();
            std::os::unix::fs::symlink(b.join("framework"), a.join("framework")).unwrap();
            let e = Catalog::load(&root).unwrap_err();
            assert!(matches!(e, Error::UnsafePath(_)), "{e:?}");
            fs::remove_dir_all(&root).unwrap();
        }
    }

    #[test]
    fn opening_a_payload_refuses_a_swapped_symlink_to_sibling_game() {
        #[cfg(unix)]
        {
            let root = temp_root("sibling-swap");
            let a = game(&root, "0100AAAAAAAAAAAA", "", b"a");
            let b = game(&root, "0100BBBBBBBBBBBB", "", b"secret-b");
            let c = Catalog::load(&root).unwrap();
            fs::remove_file(a.join("framework")).unwrap();
            std::os::unix::fs::symlink(b.join("framework"), a.join("framework")).unwrap();
            let e = c.open_payload("0100AAAAAAAAAAAA").unwrap_err();
            assert!(matches!(e, Error::UnsafePath(_)), "{e:?}");
            fs::remove_dir_all(&root).unwrap();
        }
    }
}
