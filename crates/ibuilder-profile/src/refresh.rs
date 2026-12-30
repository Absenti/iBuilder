//! Newer start-time tables for a game the app already knows (docs/UPSTREAM-PROFILES.md "Newer tables for a bundled game"), and the list of the
//! games the engine knows.
//!
//! The engine's repository adds seed rows and seen shaders to games the app bundles every few hours. This module compares such a folder with the
//! bundle's by content hash and keeps the newer start-time tables in `Documents/profiles-refresh/<id>/`, the only folder it writes
//! (`shaderpack::top_up_pack` puts them beside the shader map).
//!
//! The freshness rule, from the cheapest question to the dearest (every step that finds nothing new stops there):
//!  1. at most one pass a day (`REFRESH_INTERVAL_SECS`, per game and for the index; a manual pass may ask again);
//!  2. ONE request for the commit `main` is at: the last pass's = nothing changed anywhere;
//!  3. ONE request for `dm/games` at that commit: a game whose git TREE SHA is the one its record holds is skipped;
//!  4. for the others: the listing, and each refreshable file's git BLOB SHA: only a file that differs from the bundle's and from the one
//!     already refreshed is downloaded;
//!  5. every download is checked against the listing's size and blob SHA-1 before it is kept.
//!
//! Every request goes through the caller's [`Fetcher`], and the caller decides when it is allowed to ask.
use crate::upstream::{
    Fetcher, MAX_FILE_BYTES, MAX_LISTING_BYTES, MAX_SHA_BYTES, MAX_TOTAL_BYTES, Miss, Part, REPO,
    Upstream, git_blob_sha1_file, http_miss, install_whole, is_commit, is_safe_ref, is_title_id,
    now_unix, sweep_parts, table_keys, temp_tag,
};
use ibuilder_pipeline::refresh::{FileRec, PROFILES_REFRESH, REFRESHABLE, Record};
use ibuilder_pipeline::seedstore::Index as Lists;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

/// A game is compared with upstream at most this often (a day: new rows land upstream every few hours, and a start never needs them sooner).
pub const REFRESH_INTERVAL_SECS: u64 = 24 * 3600;
/// One refreshed table at most (see [`MAX_FILE_BYTES`] for the figure behind it).
pub const MAX_REFRESH_FILE_BYTES: u64 = MAX_FILE_BYTES;
/// One refreshed folder at most.
pub const MAX_REFRESH_GAME_BYTES: u64 = MAX_TOTAL_BYTES;
/// The listing of `dm/games` (1,895 folders on 2026-12-22, about 500 KB of JSON): 4 MiB leaves room for eight times that.
const MAX_INDEX_LISTING_BYTES: u64 = 4 << 20;
const MAX_CHAIN_HEADER_BYTES: u64 = 64 << 10;
const MAX_GAME_TSV_BYTES: u64 = 1 << 20;
/// Where the engine's shader chain id is defined (`#define DMSH_CHAIN "<12 hex>"`).
pub const CHAIN_HEADER_PATH: &str = "dm/gfx/nvn/dmsh_chain.h";
/// `Documents/profiles-refresh/index.tsv`: the last `dm/games` listing.
pub const INDEX: &str = "index.tsv";
/// `Documents/profiles-refresh/titles.tsv`: the names of games the app has no table for (display only, never read by a stage).
pub const TITLES: &str = "titles.tsv";
/// Its name for a game whose `game.tsv` is there and says none (an empty one: there is no `game.tsv`)
const NAMELESS: &str = "-";
/// Games one pass looks at the network for (each is one listing request; the unauthenticated API allows 60 an hour).
pub const DEFAULT_MAX_GAMES: usize = 24;

/// `Documents/profiles-refresh`, beside the cache.
pub fn refresh_root(up: &Upstream) -> PathBuf {
    up.cache_root
        .parent()
        .unwrap_or(Path::new(""))
        .join(PROFILES_REFRESH)
}

// ---- the index ------------------------------------------------------------------------------------------------------------------------

/// The last listing of `dm/games`: every game folder upstream has, with its git tree SHA, at one commit.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Index {
    pub git_ref: String,
    pub commit: String,
    /// when the listing was last confirmed current (a day's rule counts from here)
    pub fetched_unix: u64,
    /// the engine's shader chain at that commit (`DMSH_CHAIN`), empty when it could not be read
    pub chain: String,
    pub games: BTreeMap<String, String>,
}

impl Index {
    pub fn to_text(&self) -> String {
        let mut s = String::from(
            "# The engine repository's dm/games at one commit (docs/UPSTREAM-PROFILES.md): fetched by the app, not edited by hand\n",
        );
        s.push_str(&format!("repo\t{REPO}\nref\t{}\n", self.git_ref));
        s.push_str(&format!("commit\t{}\n", self.commit));
        s.push_str(&format!("fetched_unix\t{}\n", self.fetched_unix));
        s.push_str(&format!("chain\t{}\n", self.chain));
        for (id, tree) in &self.games {
            s.push_str(&format!("game\t{id}\t{tree}\n"));
        }
        s
    }

    pub fn parse(text: &str) -> Option<Index> {
        let mut i = Index::default();
        for line in text.lines() {
            if line.starts_with('#') || line.trim().is_empty() {
                continue;
            }
            let c: Vec<&str> = line.split('\t').collect();
            match (c[0], c.len()) {
                ("repo", 2) if c[1] == REPO => {}
                ("ref", 2) => i.git_ref = c[1].into(),
                ("commit", 2) => i.commit = c[1].into(),
                ("fetched_unix", 2) => i.fetched_unix = c[1].parse().ok()?,
                ("chain", 2) => i.chain = c[1].into(),
                ("chain", 1) => {}
                ("game", 3) if is_title_id(c[1]) && is_commit(c[2]) => {
                    i.games.insert(c[1].into(), c[2].into());
                }
                _ => return None,
            }
        }
        is_commit(&i.commit).then_some(i)
    }

    pub fn read(root: &Path) -> Option<Index> {
        Index::parse(&fs::read_to_string(root.join(INDEX)).ok()?)
    }

    fn write(&self, root: &Path) -> std::io::Result<()> {
        fs::create_dir_all(root)?;
        hc_core::util::write_atomic(&root.join(INDEX), self.to_text().as_bytes())
            .map_err(|e| std::io::Error::other(e.to_string()))
    }
}

/// `#define DMSH_CHAIN "19d183a2b462"` -> `19d183a2b462`.
pub fn parse_chain(header: &str) -> Option<String> {
    header.lines().find_map(|l| {
        let l = l.trim();
        let rest = l.strip_prefix("#define")?.trim_start();
        let rest = rest.strip_prefix("DMSH_CHAIN")?.trim_start();
        let rest = rest.strip_prefix('"')?;
        let v = &rest[..rest.find('"')?];
        (!v.is_empty() && v.bytes().all(|b| b.is_ascii_hexdigit())).then(|| v.to_ascii_lowercase())
    })
}

// ---- requests -------------------------------------------------------------------------------------------------------------------------

/// A request that did not give what was asked. `rate_limited` stops a whole pass; anything else stops one game.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefreshErr {
    pub msg: String,
    pub rate_limited: bool,
}

impl RefreshErr {
    fn plain(msg: impl Into<String>) -> RefreshErr {
        RefreshErr {
            msg: msg.into(),
            rate_limited: false,
        }
    }
}

struct Net<'a> {
    f: &'a dyn Fetcher,
    scratch: PathBuf,
    calls: usize,
}

impl Net<'_> {
    fn get(&mut self, url: &str, accept: &str, max: u64) -> Result<u16, RefreshErr> {
        self.calls += 1;
        self.f
            .get(url, accept, max, &self.scratch)
            .map_err(|e| RefreshErr::plain(format!("{url}: {e}")))
    }

    fn err(&self, url: &str, status: u16) -> RefreshErr {
        let m = http_miss(url, status, &self.scratch);
        RefreshErr {
            rate_limited: matches!(&m, Miss::Failed(t) if t.contains("rate limit")),
            msg: m.to_string(),
        }
    }

    /// A GET that must answer 200; the body is in the scratch file.
    fn ok(&mut self, url: &str, accept: &str, max: u64) -> Result<(), RefreshErr> {
        match self.get(url, accept, max)? {
            200 => Ok(()),
            s => Err(self.err(url, s)),
        }
    }

    fn body(&self) -> Vec<u8> {
        fs::read(&self.scratch).unwrap_or_default()
    }
}

/// The index: the one in `Documents/profiles-refresh` when it is under a day old (and no `force`), else ask for the commit, and only when the commit is not the
/// index's, for the listing and the chain header. `(index, whether a request was made)`.
///
/// The listing is the git trees API's, walked down to `dm/games`: the contents API gives the first 1,000 entries of a folder and says nothing of the rest. An
/// index of exactly that many games was cut so, and is asked again.
fn ensure_index(
    up: &Upstream,
    net: &mut Net,
    root: &Path,
    force: bool,
    now: u64,
    log: &mut dyn FnMut(&str),
) -> Result<(Index, bool), RefreshErr> {
    const CONTENTS_API_LIMIT: usize = 1000;
    let cur = Index::read(root)
        .filter(|i| i.git_ref == up.git_ref && i.games.len() != CONTENTS_API_LIMIT);
    if let Some(c) = &cur
        && !force
        && now.saturating_sub(c.fetched_unix) < REFRESH_INTERVAL_SECS
    {
        return Ok((c.clone(), false));
    }
    let head = if is_commit(&up.git_ref) {
        up.git_ref.to_ascii_lowercase()
    } else {
        let url = format!("{}/repos/{REPO}/commits/{}", up.api_base, up.git_ref);
        net.ok(&url, "application/vnd.github.sha", MAX_SHA_BYTES)?;
        let s = String::from_utf8_lossy(&net.body()).trim().to_string();
        if !is_commit(&s) {
            return Err(RefreshErr::plain(format!(
                "{url}: the answer is not a commit"
            )));
        }
        s.to_ascii_lowercase()
    };
    if let Some(c) = &cur
        && c.commit == head
    {
        let mut c = c.clone();
        c.fetched_unix = now;
        let _ = c.write(root);
        log(&format!(
            "refresh: {REPO}@{} is still {} : nothing changed upstream, no listing asked",
            up.git_ref,
            &head[..12]
        ));
        return Ok((c, true));
    }
    let mut tree = head.clone();
    for name in ["dm", "games"] {
        tree = tree_folders(up, net, &tree)?.remove(name).ok_or_else(|| {
            RefreshErr::plain(format!("{REPO}@{}: no {name} folder", &head[..12]))
        })?;
    }
    let mut games = tree_folders(up, net, &tree)?;
    games.retain(|name, _| is_title_id(name));
    if games.is_empty() {
        return Err(RefreshErr::plain(format!(
            "{REPO}@{}: no game folder in dm/games",
            &head[..12]
        )));
    }
    // the shader chain of that commit: a note, never a reason to refuse (a table of another chain still names mostly the same shaders)
    let curl = format!("{}/{REPO}/{head}/{CHAIN_HEADER_PATH}", up.raw_base);
    let chain = match net.get(&curl, "*/*", MAX_CHAIN_HEADER_BYTES) {
        Ok(200) => parse_chain(&String::from_utf8_lossy(&net.body())).unwrap_or_default(),
        _ => String::new(),
    };
    let idx = Index {
        git_ref: up.git_ref.clone(),
        commit: head,
        fetched_unix: now,
        chain,
        games,
    };
    idx.write(root)
        .map_err(|e| RefreshErr::plain(format!("{}: {e}", root.join(INDEX).display())))?;
    log(&format!(
        "refresh: {REPO}@{} lists {} games (shader chain {})",
        &idx.commit[..12],
        idx.games.len(),
        if idx.chain.is_empty() {
            "unknown"
        } else {
            &idx.chain
        }
    ));
    Ok((idx, true))
}

/// The folders of one git tree (a commit's SHA names its root), by name with their own tree SHA. An answer the server cut short (`truncated`) is refused: a game missing from it would
/// pass for one with nothing new.
fn tree_folders(
    up: &Upstream,
    net: &mut Net,
    tree: &str,
) -> Result<BTreeMap<String, String>, RefreshErr> {
    let url = format!("{}/repos/{REPO}/git/trees/{tree}", up.api_base);
    net.ok(&url, "application/vnd.github+json", MAX_INDEX_LISTING_BYTES)?;
    let v: serde_json::Value = serde_json::from_slice(&net.body()).unwrap_or_default();
    let Some(entries) = v["tree"].as_array() else {
        return Err(RefreshErr::plain(format!(
            "{url}: the listing is not a folder"
        )));
    };
    if v["truncated"].as_bool() != Some(false) {
        return Err(RefreshErr::plain(format!(
            "{url}: the listing is cut short"
        )));
    }
    Ok(entries
        .iter()
        .filter(|e| e["type"].as_str() == Some("tree"))
        .filter_map(|e| {
            let sha = e["sha"].as_str()?.to_ascii_lowercase();
            is_commit(&sha).then(|| Some((e["path"].as_str()?.to_string(), sha)))?
        })
        .collect())
}

// ---- reading a table ------------------------------------------------------------------------------------------------------------------

/// What a streamed read of a table found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TableStats {
    /// data lines (not blank, not `#`)
    pub rows: u64,
    /// `R` / `M` rows of a seed list (a pipeline key)
    pub keyed: u64,
    /// of those, rows whose key layout the shipped host does not read
    pub unread: u64,
    /// rows of a kind the host does not know
    pub other: u64,
    /// `G` rows (mesh pairs: stage 3's input, not the host's)
    pub g_rows: u64,
}

/// A table read line by line (nothing grows with the file): UTF-8 text (inflated when `.gz`), and for `pso_manifest.tsv[.gz]` the same row census `upstream::validate_dir` takes.
pub fn table_stats(path: &Path, name: &str) -> Result<TableStats, String> {
    let stream: Box<dyn std::io::Read> = if name == ibuilder_pipeline::seedlist::SEED_GZ {
        ibuilder_pipeline::seedlist::open_list(path).map_err(|e| format!("{name}: {e}"))?
    } else {
        Box::new(fs::File::open(path).map_err(|e| format!("{name}: {e}"))?)
    };
    let mut r = BufReader::with_capacity(64 << 10, stream);
    let mut st = TableStats::default();
    let mut line = String::new();
    let is_seed = matches!(
        name,
        ibuilder_pipeline::seedlist::SEED_TSV | ibuilder_pipeline::seedlist::SEED_GZ
    );
    loop {
        line.clear();
        match r.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(e) => {
                if name == ibuilder_pipeline::seedlist::SEED_GZ {
                    return Err(format!("{name} is not readable UTF-8 text: {e}"));
                }
                return Err(format!("{name} is not UTF-8 text"));
            }
        }
        let l = line.trim_end_matches(['\n', '\r']);
        if l.trim().is_empty() || l.starts_with('#') {
            continue;
        }
        st.rows += 1;
        if is_seed {
            let mut c = l.split('\t');
            match c.next().unwrap_or("") {
                "R" | "M" => {
                    st.keyed += 1;
                    let hex = c.next_back().unwrap_or("");
                    if !crate::upstream::PSO_KEY_HEX_LENGTHS.contains(&hex.len()) {
                        st.unread += 1;
                    }
                }
                "G" => st.g_rows += 1,
                "S" | "C" => {}
                _ => st.other += 1,
            }
        }
    }
    Ok(st)
}

/// The data lines of a table (`0` for a file that is not there).  A file is read once per process as long as its size and date stay the same: the games list
/// asks for every start list of the bundle (over 1 GB inflated), and the app calls it twice, once for the length and once for the text.
pub fn count_rows(path: &Path) -> u64 {
    type Key = (PathBuf, u64, std::time::SystemTime);
    static SEEN: std::sync::Mutex<BTreeMap<Key, u64>> = std::sync::Mutex::new(BTreeMap::new());
    let key: Option<Key> = fs::metadata(path)
        .ok()
        .and_then(|m| Some((path.to_path_buf(), m.len(), m.modified().ok()?)));
    let Some(key) = key else {
        return count_rows_read(path);
    };
    if let Ok(seen) = SEEN.lock()
        && let Some(n) = seen.get(&key)
    {
        return *n;
    }
    let n = count_rows_read(path);
    if let Ok(mut seen) = SEEN.lock() {
        seen.insert(key, n);
    }
    n
}

/// Counts the start lists on a few threads, so that `count_rows` answers at once afterwards.
fn count_lists_ahead(lists: Vec<PathBuf>) {
    let threads = std::thread::available_parallelism()
        .map_or(2, |n| n.get())
        .min(4);
    let next = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                while let Some(p) =
                    lists.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
                {
                    count_rows(p);
                }
            });
        }
    });
}

fn count_rows_read(path: &Path) -> u64 {
    // a gzipped list (`pso_manifest.tsv.gz`, NX2Apple v1.5.3) is counted inflated, as the host reads it
    let Ok(f) = ibuilder_pipeline::seedlist::open_list(path) else {
        return 0;
    };
    let mut r = BufReader::with_capacity(64 << 10, f);
    let (mut n, mut buf) = (0u64, Vec::new());
    loop {
        buf.clear();
        match r.read_until(b'\n', &mut buf) {
            Ok(0) | Err(_) => return n,
            Ok(_) => {
                let t: &[u8] = buf.trim_ascii();
                if !t.is_empty() && t[0] != b'#' {
                    n += 1;
                }
            }
        }
    }
}

/// The rows of a `game.tsv`: key -> the rest of each row with that key (`build` repeats).
fn game_rows(text: &str) -> BTreeMap<String, Vec<String>> {
    let mut m: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for line in text.lines() {
        let l = line.trim_end_matches('\r');
        if l.trim().is_empty() || l.trim_start().starts_with('#') {
            continue;
        }
        let (k, rest) = l.split_once('\t').unwrap_or((l, ""));
        m.entry(k.trim().to_string())
            .or_default()
            .push(rest.trim().to_string());
    }
    m
}

/// The keys whose rows differ between two `game.tsv`.
pub fn changed_keys(old: &str, new: &str) -> Vec<String> {
    let (a, b) = (game_rows(old), game_rows(new));
    a.keys()
        .chain(b.keys())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .filter(|k| a.get(*k) != b.get(*k))
        .cloned()
        .collect()
}

// ---- one game -------------------------------------------------------------------------------------------------------------------------

/// What a pass did for one game.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// compared less than a day ago
    NotDue,
    /// nothing newer than the bundle (or than what was refreshed already); the reason
    Unchanged(String),
    /// these tables were replaced by newer ones
    Updated(Vec<String>),
    /// upstream has no folder for it
    NotUpstream,
    /// left for the next pass (this pass reached its number of games)
    Deferred,
    Failed(String),
}

impl Outcome {
    pub fn label(&self) -> &'static str {
        match self {
            Outcome::NotDue => "not-due",
            Outcome::Unchanged(_) => "unchanged",
            Outcome::Updated(_) => "updated",
            Outcome::NotUpstream => "not-upstream",
            Outcome::Deferred => "deferred",
            Outcome::Failed(_) => "failed",
        }
    }
}

/// The git blob SHA-1 of the app's own copy of `name`: the bundle's; for a seed list the app does not carry, what its index says of the one it downloads (the same list
/// upstream is nothing newer, on this device or not); else the upstream cache's.
fn baseline_blob(
    bundle_games: &Path,
    cache_root: &Path,
    lists: &Lists,
    id: &str,
    name: &str,
) -> Option<String> {
    let of = |p: PathBuf| git_blob_sha1_file(&p).ok().map(|(_, h)| h);
    let is_list = name == ibuilder_pipeline::seedlist::SEED_GZ;
    if is_list
        && !bundle_games.join(id).join(name).is_file()
        && let Some(e) = lists.get(id)
    {
        return Some(e.blob.clone());
    }
    baseline_path(bundle_games, cache_root, id, name).and_then(of)
}

/// Where the app's own copy of `name` is: the bundle's, else the upstream cache's (the folders a refresh is compared with).
fn baseline_path(bundle_games: &Path, cache_root: &Path, id: &str, name: &str) -> Option<PathBuf> {
    [bundle_games.join(id), cache_root.join(id)]
        .into_iter()
        .map(|d| d.join(name))
        .find(|p| {
            fs::symlink_metadata(p)
                .map(|m| m.is_file())
                .unwrap_or(false)
        })
}

fn link_or_copy(from: &Path, to: &Path) -> std::io::Result<()> {
    if fs::hard_link(from, to).is_ok() {
        return Ok(());
    }
    fs::copy(from, to).map(|_| ())
}

#[allow(clippy::too_many_arguments)]
fn refresh_game(
    up: &Upstream,
    net: &mut Net,
    root: &Path,
    id: &str,
    bundle_games: &Path,
    known: &BTreeSet<String>,
    idx: &Index,
    force: bool,
    now: u64,
    allow_net: bool,
    log: &mut dyn FnMut(&str),
) -> Result<Outcome, RefreshErr> {
    let Some(tree) = idx.games.get(id) else {
        return Ok(Outcome::NotUpstream);
    };
    let dir = root.join(id);
    let old = Record::read(&dir).filter(|r| r.id == id);
    if let Some(r) = &old {
        if !force && now.saturating_sub(r.checked_unix) < REFRESH_INTERVAL_SECS {
            return Ok(Outcome::NotDue);
        }
        if &r.tree == tree {
            let mut r = r.clone();
            r.checked_unix = now;
            let _ = r.write(&dir);
            return Ok(Outcome::Unchanged(
                "the game's folder is the one already compared".into(),
            ));
        }
    }
    if !allow_net {
        return Ok(Outcome::Deferred);
    }
    let commit = &idx.commit;
    // ---- the listing of the game's folder
    let url = format!(
        "{}/repos/{REPO}/contents/dm/games/{id}?ref={commit}",
        up.api_base
    );
    match net.get(&url, "application/vnd.github+json", MAX_LISTING_BYTES)? {
        200 => {}
        404 => return Ok(Outcome::NotUpstream),
        s => return Err(net.err(&url, s)),
    }
    let entries: Vec<serde_json::Value> = match serde_json::from_slice(&net.body()) {
        Ok(serde_json::Value::Array(a)) => a,
        _ => {
            return Err(RefreshErr::plain(format!(
                "{url}: the listing is not a folder"
            )));
        }
    };
    let mut upstream_files: BTreeMap<String, (u64, String)> = BTreeMap::new();
    for e in &entries {
        let name = e["name"].as_str().unwrap_or("");
        let blob = e["sha"].as_str().unwrap_or("").to_ascii_lowercase();
        if e["type"].as_str() == Some("file")
            && (REFRESHABLE.contains(&name) || name == "game.tsv")
            && is_commit(&blob)
        {
            upstream_files.insert(
                name.to_string(),
                (e["size"].as_u64().unwrap_or(u64::MAX), blob),
            );
        }
    }
    let mut notes: Vec<String> = Vec::new();
    let mut plan: Vec<(FileRec, bool)> = Vec::new(); // (file, must be downloaded)
    let lists = Lists::read(bundle_games);
    for name in REFRESHABLE {
        let Some((size, blob)) = upstream_files.get(name) else {
            continue;
        };
        if *size > MAX_REFRESH_FILE_BYTES {
            notes.push(format!(
                "{name} is {size} bytes upstream, more than a refresh takes ({MAX_REFRESH_FILE_BYTES}): left as it is"
            ));
            continue;
        }
        // the same bytes as the app's own: nothing newer
        let base = baseline_blob(bundle_games, &up.cache_root, &lists, id, name);
        if base.as_deref() == Some(blob.as_str()) {
            continue;
        }
        let rec = FileRec {
            name: name.to_string(),
            size: *size,
            blob: blob.clone(),
        };
        let have = old.as_ref().and_then(|r| r.file(name)).is_some_and(|f| {
            f.blob == *blob
                && fs::metadata(dir.join(name))
                    .map(|m| m.len() == f.size)
                    .unwrap_or(false)
        });
        plan.push((rec, !have));
    }
    let total: u64 = plan.iter().map(|(f, _)| f.size).sum();
    if total > MAX_REFRESH_GAME_BYTES {
        return Err(RefreshErr::plain(format!(
            "dm/games/{id}: the newer tables are {total} bytes, more than a game's refresh takes ({MAX_REFRESH_GAME_BYTES})"
        )));
    }
    // ---- game.tsv: compared and reported, never taken (its rows feed the build's inputs)
    if let Some((size, blob)) = upstream_files.get("game.tsv") {
        let base = baseline_path(bundle_games, &up.cache_root, id, "game.tsv");
        let same = base
            .as_ref()
            .and_then(|p| git_blob_sha1_file(p).ok())
            .is_some_and(|(_, h)| h == *blob);
        if !same && *size <= MAX_GAME_TSV_BYTES {
            let url = format!("{}/{REPO}/{commit}/dm/games/{id}/game.tsv", up.raw_base);
            if net.ok(&url, "*/*", *size).is_ok()
                && let Ok((n, h)) = git_blob_sha1_file(&net.scratch)
                && n == *size
                && h == *blob
                && let Ok(new) = fs::read_to_string(&net.scratch)
            {
                let was = base
                    .and_then(|p| fs::read_to_string(p).ok())
                    .unwrap_or_default();
                let keys = changed_keys(&was, &new);
                if !keys.is_empty() {
                    let unknown = unknown_keys(&new, known);
                    if !unknown.is_empty() {
                        notes.push(format!(
                            "game.tsv uses keys this app's engine does not know: {} (a profile written for a newer host)",
                            unknown.join(", ")
                        ));
                    }
                    notes.push(format!(
                        "game.tsv differs upstream in: {} (not taken: the profile rows feed the build, which keeps the app's)",
                        keys.join(", ")
                    ));
                }
            }
        }
    }
    // ---- the downloads, into a temporary folder that becomes the game's folder only once whole
    let tag = temp_tag();
    let mut part = Part(root.join(format!(".{id}.part-{tag}")), false);
    fs::create_dir_all(&part.0)
        .map_err(|e| RefreshErr::plain(format!("{}: {e}", part.0.display())))?;
    let mut downloaded: Vec<String> = Vec::new();
    for (f, fetch) in &plan {
        let to = part.0.join(&f.name);
        if !fetch {
            link_or_copy(&dir.join(&f.name), &to)
                .map_err(|e| RefreshErr::plain(format!("{}: {e}", f.name)))?;
            continue;
        }
        let url = format!("{}/{REPO}/{commit}/dm/games/{id}/{}", up.raw_base, f.name);
        net.ok(&url, "*/*", f.size)?;
        let (n, h) = git_blob_sha1_file(&net.scratch)
            .map_err(|e| RefreshErr::plain(format!("{url}: {e}")))?;
        if n != f.size || h != f.blob {
            return Err(RefreshErr::plain(format!(
                "{url}: {n} bytes arrived that are not the listed file ({} bytes, blob {})",
                f.size,
                &f.blob[..12]
            )));
        }
        let st = table_stats(&net.scratch, &f.name).map_err(RefreshErr::plain)?;
        if matches!(
            f.name.as_str(),
            ibuilder_pipeline::seedlist::SEED_TSV | ibuilder_pipeline::seedlist::SEED_GZ
        ) && (st.unread > 0 || st.other > 0)
        {
            notes.push(format!(
                "{}: {} of {} pipeline rows have a key layout this host does not read, {} rows of an unknown kind: the host skips them (prewarm only)",
                f.name, st.unread, st.keyed, st.other
            ));
        }
        fs::rename(&net.scratch, &to).map_err(|e| RefreshErr::plain(format!("{}: {e}", f.name)))?;
        downloaded.push(f.name.clone());
    }
    let record = Record {
        id: id.into(),
        commit: commit.clone(),
        tree: tree.clone(),
        checked_unix: now,
        changed_unix: if downloaded.is_empty() {
            old.as_ref().map(|r| r.changed_unix).unwrap_or(0)
        } else {
            now
        },
        files: plan.iter().map(|(f, _)| f.clone()).collect(),
        notes,
    };
    record
        .write(&part.0)
        .map_err(|e| RefreshErr::plain(format!("refresh.txt: {e}")))?;
    install_whole(root, id, &mut part, &tag).map_err(RefreshErr::plain)?;
    for n in &record.notes {
        log(&format!("  refresh note ({id}): {n}"));
    }
    if downloaded.is_empty() {
        Ok(Outcome::Unchanged(
            "the tables are the bundle's or already refreshed".into(),
        ))
    } else {
        Ok(Outcome::Updated(downloaded))
    }
}

// ---- a pass ---------------------------------------------------------------------------------------------------------------------------

/// What one pass may do.
#[derive(Clone, Debug)]
pub struct PassOptions {
    /// a player's request: ask even when a day has not passed (the commit is still asked first: unchanged = nothing more)
    pub force: bool,
    /// at most this many games are looked at on the network
    pub max_games: usize,
    /// at most this many titles of online-only games are fetched for the list
    pub max_titles: usize,
    /// only the index (and the titles), no game
    pub index_only: bool,
    /// the shader chain of this app's host (e.g. `e2490ba328fe`); empty = unknown
    pub own_chain: String,
    pub now: u64,
}

impl Default for PassOptions {
    fn default() -> PassOptions {
        PassOptions {
            force: false,
            max_games: DEFAULT_MAX_GAMES,
            max_titles: 0,
            index_only: false,
            own_chain: String::new(),
            now: now_unix(),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct PassReport {
    pub commit: String,
    pub chain: String,
    /// `None`: one of the two is unknown
    pub chain_matches: Option<bool>,
    pub index_asked: bool,
    pub games: Vec<(String, Outcome)>,
    pub titles_fetched: usize,
    /// requests made
    pub calls: usize,
    pub rate_limited: bool,
    /// the pass stopped on this (offline, the index could not be read, off)
    pub error: Option<String>,
}

impl PassReport {
    pub fn updated(&self) -> usize {
        self.games
            .iter()
            .filter(|(_, o)| matches!(o, Outcome::Updated(_)))
            .count()
    }
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "commit": self.commit,
            "chain": self.chain,
            "chain_matches": self.chain_matches,
            "index_asked": self.index_asked,
            "titles_fetched": self.titles_fetched,
            "calls": self.calls,
            "rate_limited": self.rate_limited,
            "error": self.error,
            "games": self.games.iter().map(|(id, o)| serde_json::json!({
                "id": id,
                "status": o.label(),
                "detail": match o {
                    Outcome::Updated(f) => f.join(", "),
                    Outcome::Unchanged(m) | Outcome::Failed(m) => m.clone(),
                    _ => String::new(),
                },
            })).collect::<Vec<_>>(),
        })
    }
}

/// One pass: the index, then each game of `ids` that is due, then (when asked) titles. Stops at once on a rate limit, after three failures in a row
/// (offline), and after `max_games` games that needed the network. Every step is logged.
pub fn run_pass(
    up: &Upstream,
    ids: &[String],
    bundle_games: &Path,
    known: &BTreeSet<String>,
    o: &PassOptions,
    log: &mut dyn FnMut(&str),
) -> PassReport {
    let mut rep = PassReport::default();
    let Some(fetcher) = up.fetcher.clone() else {
        rep.error = Some("off: no fetcher, nothing was asked".into());
        return rep;
    };
    if !is_safe_ref(&up.git_ref) {
        rep.error = Some(format!("the ref {:?} cannot be asked for", up.git_ref));
        return rep;
    }
    let root = refresh_root(up);
    if let Err(e) = fs::create_dir_all(&root) {
        rep.error = Some(format!("{}: {e}", root.display()));
        return rep;
    }
    sweep_parts(&root);
    let mut net = Net {
        f: fetcher.as_ref(),
        scratch: root.join(format!(".response-{}", temp_tag())),
        calls: 0,
    };
    let result = pass_inner(
        up,
        &mut net,
        &root,
        ids,
        bundle_games,
        known,
        o,
        log,
        &mut rep,
    );
    let _ = fs::remove_file(&net.scratch);
    rep.calls = net.calls;
    if let Err(e) = result {
        log(&format!("refresh: stopped: {}", e.msg));
        rep.rate_limited |= e.rate_limited;
        rep.error = Some(e.msg);
    }
    rep
}

#[allow(clippy::too_many_arguments)]
fn pass_inner(
    up: &Upstream,
    net: &mut Net,
    root: &Path,
    ids: &[String],
    bundle_games: &Path,
    known: &BTreeSet<String>,
    o: &PassOptions,
    log: &mut dyn FnMut(&str),
    rep: &mut PassReport,
) -> Result<(), RefreshErr> {
    let (idx, asked) = ensure_index(up, net, root, o.force, o.now, log)?;
    rep.commit = idx.commit.clone();
    rep.chain = idx.chain.clone();
    rep.index_asked = asked;
    if !o.own_chain.is_empty() && !idx.chain.is_empty() {
        let same = o.own_chain.eq_ignore_ascii_case(&idx.chain);
        rep.chain_matches = Some(same);
        if !same && asked {
            log(&format!(
                "refresh: upstream's shader chain at {} is {}, this app's is {}: its tables are taken all the same; a seed row that names a shader the library does not hold is skipped by the host and counted when the table is applied",
                &idx.commit[..12],
                idx.chain,
                o.own_chain
            ));
        }
    }
    if !o.index_only {
        let mut ids: Vec<&String> = ids.iter().filter(|i| is_title_id(i)).collect();
        ids.sort();
        ids.dedup();
        let (mut asked_games, mut fails) = (0usize, 0usize);
        for id in ids {
            let before = net.calls;
            let allow = asked_games < o.max_games && fails < 3;
            let r = refresh_game(
                up,
                net,
                root,
                id,
                bundle_games,
                known,
                &idx,
                o.force,
                o.now,
                allow,
                log,
            );
            if net.calls > before {
                asked_games += 1;
            }
            let outcome = match r {
                Ok(out) => {
                    fails = 0;
                    out
                }
                Err(e) if e.rate_limited => {
                    rep.rate_limited = true;
                    rep.games.push((id.clone(), Outcome::Failed(e.msg.clone())));
                    log(&format!("refresh: {id}: {}", e.msg));
                    return Err(e);
                }
                Err(e) => {
                    fails += 1;
                    log(&format!("refresh: {id}: {}", e.msg));
                    Outcome::Failed(e.msg)
                }
            };
            match &outcome {
                Outcome::Updated(f) => log(&format!(
                    "refresh: {id}: newer {} from {REPO}@{} (applied at the next start of the game)",
                    f.join(", "),
                    &idx.commit[..12]
                )),
                Outcome::Unchanged(m) if net.calls > before => {
                    log(&format!("refresh: {id}: nothing newer ({m})"))
                }
                _ => {}
            }
            rep.games.push((id.clone(), outcome));
        }
    }
    if o.max_titles > 0 {
        rep.titles_fetched = fetch_titles(up, net, root, bundle_games, &idx, o.max_titles, log)?;
    }
    Ok(())
}

// ---- titles of games the app has no table for -----------------------------------------------------------------------------------------

fn read_titles(root: &Path) -> BTreeMap<String, (String, String)> {
    let mut m = BTreeMap::new();
    if let Ok(t) = fs::read_to_string(root.join(TITLES)) {
        for l in t.lines() {
            let c: Vec<&str> = l.split('\t').collect();
            if c.len() == 3 && is_title_id(c[0]) && is_commit(c[1]) {
                m.insert(c[0].to_string(), (c[1].to_string(), c[2].to_string()));
            }
        }
    }
    m
}

fn game_name(text: &str) -> Option<String> {
    game_rows(text)
        .get("name")
        .and_then(|v| v.first())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && s.chars().count() <= 120 && !s.chars().any(|c| c.is_control()))
}

/// The names of the online-only games the list has none for: `game.tsv` of each (a few KB, `raw.githubusercontent.com`), at the index's commit,
/// at most `limit` a pass. Kept in `titles.tsv` with the folder's tree SHA, so a name is asked again only when the folder changed. A name is for
/// display: no stage reads this file, and nothing in it is checked beyond being one line of text.
fn fetch_titles(
    up: &Upstream,
    net: &mut Net,
    root: &Path,
    bundle_games: &Path,
    idx: &Index,
    limit: usize,
    log: &mut dyn FnMut(&str),
) -> Result<usize, RefreshErr> {
    let mut titles = read_titles(root);
    let mut got = 0usize;
    let mut changed = false;
    // what this pass learned is kept even when it stops early (offline, rate limit): else the same folders are asked again each time
    let mut stopped = None;
    // C2-G-5.7: ask folders absent from the app bundle first (more likely to hold a new game's
    // game.tsv), and count every network request (including 404) against `limit`.
    let mut candidates: Vec<(&String, &String)> = idx
        .games
        .iter()
        .filter(|(id, tree)| {
            !bundle_games.join(id).join("game.tsv").is_file()
                && !up.cache_root.join(id).join("game.tsv").is_file()
                && !titles.get(*id).is_some_and(|(t, _)| t == *tree)
        })
        .collect();
    candidates.sort_by_key(|(id, _)| (bundle_games.join(id).exists(), id.as_str()));
    for (id, tree) in candidates.into_iter().take(limit) {
        let url = format!(
            "{}/{REPO}/{}/dm/games/{id}/game.tsv",
            up.raw_base, idx.commit
        );
        match net.get(&url, "*/*", MAX_GAME_TSV_BYTES) {
            Ok(200) => {
                // no usable name is remembered too: else the folder is asked again at every pass and takes the place of others
                let n = game_name(&String::from_utf8_lossy(&net.body()));
                got += usize::from(n.is_some());
                let n = n.unwrap_or_else(|| NAMELESS.into());
                titles.insert(id.clone(), (tree.clone(), n));
                changed = true;
            }
            Ok(404) => {
                // a folder without a game.tsv: no title, asked again when the folder changes
                titles.insert(id.clone(), (tree.clone(), String::new()));
                changed = true;
            }
            Ok(s) => {
                stopped = Some(net.err(&url, s));
                break;
            }
            Err(e) => {
                log(&format!("refresh: title of {id}: {}", e.msg));
                break;
            }
        }
    }
    if changed || !root.join(TITLES).exists() {
        let mut s = String::new();
        for (id, (tree, n)) in &titles {
            s.push_str(&format!("{id}\t{tree}\t{n}\n"));
        }
        let tmp = root.join(format!(".{TITLES}.part"));
        if fs::write(&tmp, s).is_ok() {
            let _ = fs::rename(&tmp, root.join(TITLES));
        }
    }
    if got > 0 {
        log(&format!("refresh: {got} titles of online-only games read"));
    }
    if let Some(e) = stopped {
        return Err(e);
    }
    Ok(got)
}

// ---- what the app can say about it ----------------------------------------------------------------------------------------------------

fn text_of(p: &Path) -> Option<String> {
    fs::read_to_string(p).ok()
}

/// The numbers a version label starts with, for comparing: `1.1.3` > `1.1.1`, `1.0.0a` and `1.0` equal `1.0.0`.
fn version_numbers(label: &str) -> Vec<u64> {
    let mut out = Vec::new();
    for part in label.trim_start_matches(['v', 'V']).split('.') {
        let rest = part.trim_start_matches(|c: char| c.is_ascii_digit());
        let Ok(n) = part[..part.len() - rest.len()].parse() else {
            break;
        };
        out.push(n);
        if !rest.is_empty() {
            break;
        }
    }
    while out.last() == Some(&0) {
        out.pop();
    }
    out
}

/// Picks the highest human-readable game version from a table's `build` rows (C2-C-3.29),
/// ignoring placeholder labels (`?`, `v0`, `v655360`, or `key=val` tokens).
fn highest_build_version(builds: Option<&Vec<String>>) -> Option<String> {
    let builds = builds?;
    // (version numbers, package, row), label
    type Rank = (Vec<u64>, u64, usize);
    let mut best: Option<(Rank, String)> = None;
    for (idx, row) in builds.iter().enumerate() {
        let mut cols = row.split('\t');
        let patch_col = cols.next().unwrap_or("").trim();
        let ver_col = cols.next().unwrap_or("").trim();
        let is_placeholder = ver_col.is_empty()
            || ver_col == "?"
            || ver_col.contains('=')
            || (ver_col.starts_with('v')
                && ver_col.len() > 1
                && ver_col[1..].bytes().all(|b| b.is_ascii_digit()));
        if is_placeholder {
            continue;
        }
        let patch_num = patch_col
            .strip_prefix('v')
            .and_then(|d| d.parse::<u64>().ok())
            .unwrap_or(0);
        let rank = (version_numbers(ver_col), patch_num, idx);
        if best.as_ref().is_none_or(|b| rank >= b.0) {
            best = Some((rank, ver_col.to_string()));
        }
    }
    best.map(|(_, v)| v)
}

fn first_note(game_tsv: &str) -> Option<String> {
    game_tsv
        .lines()
        .map(|l| l.trim_start_matches('#').trim())
        .zip(game_tsv.lines().map(|l| l.starts_with('#')))
        .take_while(|(l, comment)| *comment || l.is_empty())
        .map(|(l, _)| l)
        .find(|l| {
            !l.is_empty()
                && !l.starts_with("Format:")
                && !l.starts_with("See README")
                && !l.starts_with("----")
        })
        .map(|l| l.chars().take(180).collect())
}

/// What the list can say of a game's profile (`game.tsv`). About half of upstream's folders hold only a pipeline list, recorded without a profile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProfileState {
    /// in the app's bundle
    Bundled,
    /// upstream has one (read there for its title), or the app holds it in its cache or from an installed profile pack
    Online,
    /// no profile known, a pipeline list at most: the game is built with the provisional profile
    None,
    /// only listed by the index: its folder has not been looked at yet
    Unknown,
}

impl ProfileState {
    fn name(self) -> &'static str {
        match self {
            ProfileState::Bundled => "bundled",
            ProfileState::Online => "online",
            ProfileState::None => "none",
            ProfileState::Unknown => "unknown",
        }
    }
}

/// One line of the list of compatible games.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GameEntry {
    pub id: String,
    pub title: Option<String>,
    /// the app bundles this game's tables
    pub bundled: bool,
    /// upstream's `dm/games` lists it (as of the last index), or the app holds its upstream profile
    pub online: bool,
    pub profile: ProfileState,
    /// the first remark of its `game.tsv` header that says something about the game
    pub note: Option<String>,
    /// the game version its `build` row names
    pub version: Option<String>,
    /// `fps_target` of its table
    pub fps_target: Option<String>,
    /// data lines of its pipeline prewarm seed list (`None`: no table here to count)
    pub seed_rows: Option<u64>,
    pub seen_rows: Option<u64>,
    /// its `game.tsv` header says the measured status is in the repository's README.md
    pub status_in_readme: bool,
    /// the commit its newer tables were read at, when it has some
    pub refreshed_commit: Option<String>,
}

pub struct GamesList {
    pub index_commit: String,
    pub index_unix: u64,
    pub chain: String,
    pub games: Vec<GameEntry>,
}

/// Every game the engine knows to the app: each `<bundle_games>/<id>/game.tsv`, each upstream-cached profile, and each folder of the last index.
/// Reads local files only (no request).
pub fn games_list(docs: &Path, bundle_games: &Path) -> GamesList {
    let cache = docs.join(crate::upstream::CACHE_DIR);
    let packs = docs.join(ibuilder_pipeline::profilepack::PROFILE_PACKS); // installed profile packs: the table a build uses first
    let root = docs.join(PROFILES_REFRESH);
    let idx = Index::read(&root).unwrap_or_default();
    let titles = read_titles(&root);
    let lists = Lists::read(bundle_games);
    let mut ids: BTreeSet<String> = idx.games.keys().cloned().collect();
    for base in [bundle_games, cache.as_path(), packs.as_path()] {
        if let Ok(rd) = fs::read_dir(base) {
            for e in rd.flatten() {
                let n = e.file_name().to_string_lossy().into_owned();
                if is_title_id(&n) && e.path().join("game.tsv").is_file() {
                    ids.insert(n);
                }
            }
        }
    }
    count_lists_ahead(
        ids.iter()
            .flat_map(|id| [bundle_games.join(id), cache.join(id)])
            .filter(|d| ibuilder_pipeline::seedlist::has_seed(d))
            .map(|d| ibuilder_pipeline::seedlist::seed_in(&d))
            .collect(),
    );
    let mut games = Vec::new();
    for id in ids {
        let bundled = bundle_games.join(&id).join("game.tsv").is_file();
        let cached = [&cache, &packs]
            .iter()
            .any(|d| d.join(&id).join("game.tsv").is_file());
        let rec = Record::read(&root.join(&id)).filter(|r| r.id == id);
        let table = [packs.join(&id), bundle_games.join(&id), cache.join(&id)]
            .into_iter()
            .map(|d| d.join("game.tsv"))
            .find_map(|p| text_of(&p));
        let rows = table.as_deref().map(game_rows).unwrap_or_default();
        // C2-C-3.29: hide sub-programs of multi-program collections (`program_of` row) from the
        // compatible-games count so collections are counted once as games, not once per sub-program.
        if rows.contains_key("program_of") {
            continue;
        }
        let one = |k: &str| {
            rows.get(k)
                .and_then(|v| v.first())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        };
        let version = highest_build_version(rows.get("build"));
        let pick = |name: &str| -> Option<PathBuf> {
            let mut c: Vec<PathBuf> = Vec::new();
            if let Some(r) = &rec
                && r.file(name).is_some()
            {
                c.push(root.join(&id).join(name));
            }
            c.push(bundle_games.join(&id).join(name));
            c.push(cache.join(&id).join(name));
            c.into_iter().find(|p| p.is_file())
        };
        // the rows of the seed list the host reads: the first folder (refreshed, bundle, cache) holding one, its `.gz` first in that folder only (a `.gz`
        // looked for in every folder first counted the bundle's old list over a refreshed plain one). The app's index speaks for a list it downloads
        let seed_rows = || -> u64 {
            use ibuilder_pipeline::seedlist::{SEED_GZ, SEED_TSV, has_seed, seed_in};
            let refreshed = rec
                .as_ref()
                .is_some_and(|r| r.file(SEED_GZ).is_some() || r.file(SEED_TSV).is_some())
                .then(|| root.join(&id));
            let count = |d: PathBuf| has_seed(&d).then(|| count_rows(&seed_in(&d)));
            refreshed
                .and_then(count)
                .or_else(|| count(bundle_games.join(&id)))
                .or_else(|| lists.get(&id).map(|e| e.rows))
                .or_else(|| count(cache.join(&id)))
                .unwrap_or(0)
        };
        let status_in_readme = table.as_deref().is_some_and(|t| {
            t.lines().any(|l| {
                l.starts_with('#') && l.contains("README.md") && l.to_lowercase().contains("status")
            })
        });
        // an answer counts for the folder it was read in only: a changed folder may have gained a profile since
        let asked = titles
            .get(&id)
            .filter(|(tree, _)| idx.games.get(&id) == Some(tree));
        let profile = if bundled {
            ProfileState::Bundled
        } else if cached || asked.is_some_and(|(_, n)| !n.is_empty()) {
            ProfileState::Online
        } else if asked.is_some()
            || lists.get(&id).is_some()
            || ibuilder_pipeline::seedlist::has_seed(&bundle_games.join(&id))
        {
            ProfileState::None
        } else {
            ProfileState::Unknown
        };
        games.push(GameEntry {
            title: one("name").or_else(|| {
                titles
                    .get(&id)
                    .map(|(_, n)| n.clone())
                    .filter(|n| !n.is_empty() && n != NAMELESS)
            }),
            bundled,
            online: idx.games.contains_key(&id) || cached,
            profile,
            note: table.as_deref().and_then(first_note),
            version,
            fps_target: one("fps_target"),
            seed_rows: if bundled || cached {
                Some(seed_rows())
            } else {
                None
            },
            seen_rows: if bundled || cached {
                Some(pick("shader_seen.tsv").map(|p| count_rows(&p)).unwrap_or(0))
            } else {
                None
            },
            status_in_readme,
            refreshed_commit: rec
                .as_ref()
                .filter(|r| !r.files.is_empty())
                .map(|r| r.commit.clone()),
            id,
        });
    }
    GamesList {
        index_commit: idx.commit,
        index_unix: idx.fetched_unix,
        chain: idx.chain,
        games,
    }
}

impl GamesList {
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "index_commit": self.index_commit,
            "index_unix": self.index_unix,
            "chain": self.chain,
            "games": self.games.iter().map(|g| serde_json::json!({
                "id": g.id,
                "title": g.title,
                "bundled": g.bundled,
                "online": g.online,
                "profile": g.profile.name(),
                "note": g.note,
                "version": g.version,
                "fps_target": g.fps_target,
                "seed_rows": g.seed_rows,
                "seen_rows": g.seen_rows,
                "status_in_readme": g.status_in_readme,
                "refreshed_commit": g.refreshed_commit,
            })).collect::<Vec<_>>(),
        })
    }
}

/// The state of the refresh, for Réglages: the index, and what each refreshed game holds. Local files only.
pub fn status_json(docs: &Path) -> serde_json::Value {
    let root = docs.join(PROFILES_REFRESH);
    let idx = Index::read(&root);
    let mut games = Vec::new();
    let (mut last_checked, mut last_changed, mut last_commit) = (0u64, 0u64, String::new());
    if let Ok(rd) = fs::read_dir(&root) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if !is_title_id(&n) {
                continue;
            }
            let Some(r) = Record::read(&e.path()).filter(|r| r.id == n) else {
                continue;
            };
            last_checked = last_checked.max(r.checked_unix);
            if r.changed_unix > last_changed {
                last_changed = r.changed_unix;
                last_commit = r.commit.clone();
            }
            games.push(serde_json::json!({
                "id": r.id,
                "commit": r.commit,
                "checked_unix": r.checked_unix,
                "changed_unix": r.changed_unix,
                "files": r.files.iter().map(|f| f.name.clone()).collect::<Vec<_>>(),
                "notes": r.notes,
            }));
        }
    }
    serde_json::json!({
        "index": idx.as_ref().map(|i| serde_json::json!({
            "commit": i.commit, "fetched_unix": i.fetched_unix, "chain": i.chain, "games": i.games.len(),
        })),
        "last_checked_unix": last_checked.max(idx.as_ref().map(|i| i.fetched_unix).unwrap_or(0)),
        "last_changed_unix": last_changed,
        "last_changed_commit": last_commit,
        "refreshed": games,
    })
}

/// The keys of an upstream `game.tsv` this app's engine does not know (the check `validate_dir` refuses a profile for), as a note here.
pub fn unknown_keys(new_game_tsv: &str, known: &BTreeSet<String>) -> Vec<String> {
    table_keys(new_game_tsv)
        .into_iter()
        .filter(|k| !known.contains(k) && !crate::upstream::INERT_KEYS.contains(&k.as_str()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn count_rows_follows_a_file_that_changes() {
        let p = std::env::temp_dir().join(format!("ib-count-rows-{}.tsv", std::process::id()));
        fs::write(&p, "# h\na\nb\n").unwrap();
        assert_eq!((count_rows(&p), count_rows(&p)), (2, 2));
        fs::write(&p, "# h\na\nb\nc\n").unwrap();
        assert_eq!(count_rows(&p), 3);
        fs::remove_file(&p).unwrap();
        assert_eq!(count_rows(&p), 0);
    }

    #[test]
    fn table_stats_handles_gzipped_seed_list() {
        let dir = std::env::temp_dir().join(format!("ibp-ref-gz-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let p = dir.join("pso_manifest.tsv.gz");
        let key = "0".repeat(864);
        let content = format!("S\t1111111111111111_b\t0\nG\tmesh\nR\t{key}\n");
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(content.as_bytes()).unwrap();
        fs::write(&p, gz.finish().unwrap()).unwrap();
        let st = table_stats(&p, "pso_manifest.tsv.gz").unwrap();
        assert_eq!(st.rows, 3);
        assert_eq!(st.g_rows, 1);
        assert_eq!(st.keyed, 1);
        assert_eq!(st.unread, 0);
        assert_eq!(st.other, 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn highest_build_version_picks_highest_non_placeholder() {
        let rows = vec![
            "v0\t?\tmain=aaa".to_string(),
            "v65536\tv65536\tmain=bbb".to_string(),
            "v131072\t1.0.2\tmain=ccc".to_string(),
            "v262144\t1.2.0\tmain=ddd".to_string(),
            "v196608\t1.1.0\tmain=eee".to_string(),
        ];
        assert_eq!(highest_build_version(Some(&rows)).as_deref(), Some("1.2.0"));
        let only_placeholders = vec![
            "v0\tv0\tmain=aaa".to_string(),
            "v0\t?\tmain=bbb".to_string(),
        ];
        assert_eq!(highest_build_version(Some(&only_placeholders)), None);
    }

    #[test]
    fn highest_build_version_compares_versions_before_packages() {
        let of = |rows: &[&str]| {
            highest_build_version(Some(&rows.iter().map(|r| r.to_string()).collect()))
        };
        // Ocarina of Time: the 1.1.3 base NUP is package v0
        let oot = ["v131072\t1.1.1\tmain=a", "v0\t1.1.3\tmain=b"];
        assert_eq!(of(&oot).as_deref(), Some("1.1.3"));
        let numbers = ["v0\t1.10.0\tmain=a", "v65536\t1.9.0\tmain=b"];
        assert_eq!(of(&numbers).as_deref(), Some("1.10.0"));
        // equal numbers: the order as it was (the package, then the row)
        let equal = ["v65536\t1.0.0a\tmain=a", "v0\t1.0.0\tmain=b"];
        assert_eq!(of(&equal).as_deref(), Some("1.0.0a"));
        let equal = ["v0\t1.0.0\tmain=a", "v0\t1.0\tmain=b"];
        assert_eq!(of(&equal).as_deref(), Some("1.0"));
    }

    #[test]
    fn games_list_hides_collection_subprograms_and_picks_highest_version() {
        let dir = std::env::temp_dir().join(format!("ibp-ref-c2-329-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let docs = dir.join("docs");
        let bundle = dir.join("bundle");
        let main_id = "010049900F546000";
        let sub_id = "010049900F546001";
        fs::create_dir_all(bundle.join(main_id)).unwrap();
        fs::create_dir_all(bundle.join(sub_id)).unwrap();
        fs::write(
            bundle.join(main_id).join("game.tsv"),
            "name\tSuper Mario 3D All-Stars\nbuild\tv0\t1.0.0\tmain=1\nbuild\tv196608\t1.1.1\tmain=2\n",
        )
        .unwrap();
        fs::write(
            bundle.join(sub_id).join("game.tsv"),
            "name\tSuper Mario 64\nprogram_of\t010049900F546000\nbuild\tv0\t1.0.0\tmain=3\n",
        )
        .unwrap();
        let list = games_list(&docs, &bundle);
        assert_eq!(list.games.len(), 1);
        assert_eq!(list.games[0].id, main_id);
        assert_eq!(list.games[0].version.as_deref(), Some("1.1.1"));
        let _ = fs::remove_dir_all(&dir);
    }
}
