//! Newer start-time tables for a bundled game, and the list of compatible games (src/refresh.rs, docs/UPSTREAM-PROFILES.md): no network, a fake
//! GitHub behind the `Fetcher` trait that keeps every URL it is asked and serves one commit at a time.
use ibuilder_pipeline::refresh::{REFRESHABLE, Record};
use ibuilder_profile::refresh::{
    Index, Outcome, PassOptions, ProfileState, REFRESH_INTERVAL_SECS, games_list, parse_chain,
    refresh_root, run_pass, status_json,
};
use ibuilder_profile::upstream::{Fetcher, SCHEMA_KEYS, Upstream, git_blob_sha1, known_keys};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const API: &str = "https://api.test";
const RAW: &str = "https://raw.test";
const BUNDLED: &str = "0100AAAA00000000";
const ONLINE: &str = "0100BBBB00000000";
const DAY: u64 = REFRESH_INTERVAL_SECS;
const T0: u64 = 1_800_000_000;

fn tmp(name: &str) -> PathBuf {
    let d = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("profile-refresh")
        .join(name);
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

fn write(p: impl AsRef<Path>, text: impl AsRef<[u8]>) {
    let p = p.as_ref();
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, text).unwrap();
}

#[derive(Default)]
struct State {
    commit: String,
    games: BTreeMap<String, BTreeMap<String, Vec<u8>>>,
    chain: String,
    urls: Vec<String>,
    rate_limited: bool,
    offline: bool,
    /// the trees API answers `truncated: true`
    truncated: bool,
    /// this file arrives with one byte changed
    corrupt: Option<String>,
}

#[derive(Default)]
struct Gh(Mutex<State>);

impl Gh {
    fn new(commit_n: u32, chain: &str) -> Arc<Gh> {
        let g = Gh::default();
        {
            let mut s = g.0.lock().unwrap();
            s.commit = format!("{commit_n:040x}");
            s.chain = chain.into();
        }
        Arc::new(g)
    }
    fn set_game(&self, id: &str, files: &[(&str, &[u8])]) {
        self.0.lock().unwrap().games.insert(
            id.into(),
            files
                .iter()
                .map(|(n, b)| (n.to_string(), b.to_vec()))
                .collect(),
        );
    }
    fn push_commit(&self, n: u32) {
        self.0.lock().unwrap().commit = format!("{n:040x}");
    }
    fn commit(&self) -> String {
        self.0.lock().unwrap().commit.clone()
    }
    fn asked(&self) -> Vec<String> {
        self.0.lock().unwrap().urls.clone()
    }
    fn forget(&self) {
        self.0.lock().unwrap().urls.clear();
    }
    fn with<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
        f(&mut self.0.lock().unwrap())
    }
}

/// The trees above the game folders in the fake repository
const DM_TREE: &str = "d0000000000000000000000000000000000000d0";
const GAMES_TREE: &str = "9a0000000000000000000000000000000000009a";

fn tree_sha(files: &BTreeMap<String, Vec<u8>>) -> String {
    let mut all = Vec::new();
    for (n, b) in files {
        all.extend_from_slice(n.as_bytes());
        all.extend_from_slice(git_blob_sha1(b).as_bytes());
    }
    git_blob_sha1(&all)
}

impl Fetcher for Gh {
    fn get(&self, url: &str, _accept: &str, max: u64, out: &Path) -> Result<u16, String> {
        let mut s = self.0.lock().unwrap();
        s.urls.push(url.to_string());
        if s.offline {
            return Err("timed out".into());
        }
        let reply = |status: u16, body: &[u8]| -> Result<u16, String> {
            if body.len() as u64 > max {
                return Err("too big".into());
            }
            fs::write(out, body).unwrap();
            Ok(status)
        };
        let api = format!("{API}/repos/seedds/nxnative/");
        if let Some(rest) = url.strip_prefix(&api) {
            if s.rate_limited {
                return reply(
                    403,
                    b"{\"message\":\"API rate limit exceeded for 192.0.2.1.\"}",
                );
            }
            if rest == "commits/main" {
                return reply(200, s.commit.as_bytes());
            }
            if let Some(tree) = rest.strip_prefix("git/trees/") {
                let folder = |path: &str, sha: &str| serde_json::json!({"path": path, "mode": "040000", "type": "tree", "sha": sha});
                let entries: Vec<serde_json::Value> = if tree == s.commit {
                    vec![folder("docs", GAMES_TREE), folder("dm", DM_TREE)]
                } else if tree == DM_TREE {
                    vec![folder("games", GAMES_TREE)]
                } else if tree == GAMES_TREE {
                    let blob =
                        serde_json::json!({"path": "README.md", "type": "blob", "sha": DM_TREE});
                    s.games
                        .iter()
                        .map(|(id, f)| folder(id, &tree_sha(f)))
                        .chain([blob])
                        .collect()
                } else {
                    return reply(404, b"{\"message\":\"Not Found\"}");
                };
                let v = serde_json::json!({"sha": tree, "tree": entries, "truncated": s.truncated});
                return reply(200, v.to_string().as_bytes());
            }
            let want = format!("?ref={}", s.commit);
            if let Some(path) = rest
                .strip_prefix("contents/dm/games")
                .and_then(|r| r.strip_suffix(want.as_str()))
            {
                let id = path.trim_start_matches('/');
                return match s.games.get(id) {
                    None => reply(404, b"{\"message\":\"Not Found\"}"),
                    Some(files) => {
                        let v: Vec<serde_json::Value> = files
                            .iter()
                            .map(|(n, b)| {
                                serde_json::json!({"name": n, "type": "file", "size": b.len(), "sha": git_blob_sha1(b)})
                            })
                            .collect();
                        reply(200, serde_json::to_string(&v).unwrap().as_bytes())
                    }
                };
            }
        }
        if let Some(rest) = url.strip_prefix(&format!("{RAW}/seedds/nxnative/{}/", s.commit)) {
            if rest == "dm/gfx/nvn/dmsh_chain.h" {
                let h = format!("#pragma once\n#define DMSH_CHAIN \"{}\"\n", s.chain);
                return reply(200, h.as_bytes());
            }
            if let Some(r) = rest.strip_prefix("dm/games/")
                && let Some((id, name)) = r.split_once('/')
                && let Some(b) = s.games.get(id).and_then(|f| f.get(name))
            {
                let mut b = b.clone();
                if s.corrupt.as_deref() == Some(name) && !b.is_empty() {
                    b[0] ^= 1;
                }
                return reply(200, &b);
            }
        }
        reply(404, b"404: Not Found")
    }
}

fn game_tsv(name: &str, id: &str, extra: &str) -> String {
    format!(
        "# {name} (engine test), update 1.0.0.\ntitle_id\t{id}\nprogram_id\t{id}\nname\t{name}\nbuild\tv1\t1.0.0\tmain=aa\nfps_target\t30\n{extra}"
    )
}

struct World {
    d: PathBuf,
    gh: Arc<Gh>,
}

impl World {
    fn new(name: &str) -> World {
        let d = tmp(name);
        let gh = Gh::new(1, "ce42b3f44d72");
        World { d, gh }
    }
    fn bundle_games(&self) -> PathBuf {
        self.d.join("app/dm/games")
    }
    fn bundle(&self, id: &str, name: &str, bytes: &str) {
        write(self.bundle_games().join(id).join(name), bytes);
    }
    fn up(&self) -> Upstream {
        let mut u = Upstream::new(
            self.d.join("profiles-cache"),
            Some(self.gh.clone() as Arc<dyn Fetcher>),
        );
        u.api_base = API.into();
        u.raw_base = RAW.into();
        u
    }
    fn known(&self) -> BTreeSet<String> {
        known_keys(&self.bundle_games())
    }
    fn pass(&self, ids: &[&str], now: u64, force: bool) -> ibuilder_profile::refresh::PassReport {
        self.pass_with(
            ids,
            PassOptions {
                force,
                now,
                own_chain: "ce42b3f44d72".into(),
                ..PassOptions::default()
            },
        )
    }
    fn pass_with(&self, ids: &[&str], o: PassOptions) -> ibuilder_profile::refresh::PassReport {
        let ids: Vec<String> = ids.iter().map(|s| s.to_string()).collect();
        run_pass(
            &self.up(),
            &ids,
            &self.bundle_games(),
            &self.known(),
            &o,
            &mut |_| {},
        )
    }
    fn root(&self) -> PathBuf {
        refresh_root(&self.up())
    }
    fn outcome(rep: &ibuilder_profile::refresh::PassReport, id: &str) -> Outcome {
        rep.games.iter().find(|(i, _)| i == id).unwrap().1.clone()
    }
}

const OLD_SEED: &str = "# bundled\nS\t1111111111111111_b\t0\n";
const NEW_SEED: &str = "# upstream\nS\t1111111111111111_b\t0\nS\t2222222222222222_b\t1\nR\t0000\n";

/// A bundled game with the bundle's seed list, and upstream holding a newer one.
fn newer_seed_world(name: &str) -> World {
    let w = World::new(name);
    w.bundle(BUNDLED, "game.tsv", &game_tsv("Bundled Game", BUNDLED, ""));
    w.bundle(BUNDLED, "pso_manifest.tsv", OLD_SEED);
    w.gh.set_game(
        BUNDLED,
        &[
            ("game.tsv", game_tsv("Bundled Game", BUNDLED, "").as_bytes()),
            ("pso_manifest.tsv", NEW_SEED.as_bytes()),
            ("README.md", b"readme"),
            ("patches.py", b"x"),
        ],
    );
    w
}

#[test]
fn a_bundled_game_gets_the_newer_seed_list_and_only_that() {
    let w = newer_seed_world("newer");
    let rep = w.pass(&[BUNDLED], T0, false);
    assert_eq!(rep.error, None, "{rep:?}");
    assert_eq!(
        World::outcome(&rep, BUNDLED),
        Outcome::Updated(vec!["pso_manifest.tsv".into()])
    );
    let dir = w.root().join(BUNDLED);
    assert_eq!(
        fs::read_to_string(dir.join("pso_manifest.tsv")).unwrap(),
        NEW_SEED
    );
    let rec = Record::read(&dir).expect("a record");
    assert_eq!(rec.commit, w.gh.commit());
    assert_eq!(rec.files.len(), 1);
    assert_eq!(rec.files[0].blob, git_blob_sha1(NEW_SEED.as_bytes()));
    assert_eq!(rec.checked_unix, T0);
    assert_eq!(rec.changed_unix, T0);
    // the bundle is the app's and was not touched; the cache of unknown games neither
    assert_eq!(
        fs::read_to_string(w.bundle_games().join(BUNDLED).join("pso_manifest.tsv")).unwrap(),
        OLD_SEED
    );
    assert!(!w.d.join("profiles-cache").exists());
    // the requests: the commit, the trees down to dm/games, the chain header, the game's folder, the one table. Nothing for README.md or patches.py.
    let c = w.gh.commit();
    assert_eq!(
        w.gh.asked(),
        vec![
            format!("{API}/repos/seedds/nxnative/commits/main"),
            format!("{API}/repos/seedds/nxnative/git/trees/{c}"),
            format!("{API}/repos/seedds/nxnative/git/trees/{DM_TREE}"),
            format!("{API}/repos/seedds/nxnative/git/trees/{GAMES_TREE}"),
            format!("{RAW}/seedds/nxnative/{c}/dm/gfx/nvn/dmsh_chain.h"),
            format!("{API}/repos/seedds/nxnative/contents/dm/games/{BUNDLED}?ref={c}"),
            format!("{RAW}/seedds/nxnative/{c}/dm/games/{BUNDLED}/pso_manifest.tsv"),
        ]
    );
    assert_eq!(rep.chain, "ce42b3f44d72");
    assert_eq!(rep.chain_matches, Some(true));
    // no temporary file anywhere
    for e in fs::read_dir(w.root()).unwrap().flatten() {
        let n = e.file_name().to_string_lossy().into_owned();
        assert!(!n.contains(".part-") && !n.contains(".response"), "{n}");
    }
}

#[test]
fn a_table_that_is_the_bundles_own_is_not_downloaded() {
    let w = newer_seed_world("same");
    w.bundle(BUNDLED, "pso_manifest.tsv", NEW_SEED); // the bundle already has what upstream has
    let rep = w.pass(&[BUNDLED], T0, false);
    assert!(matches!(
        World::outcome(&rep, BUNDLED),
        Outcome::Unchanged(_)
    ));
    assert!(
        !w.gh.asked().iter().any(|u| u.ends_with("pso_manifest.tsv")),
        "{:?}",
        w.gh.asked()
    );
    let rec = Record::read(&w.root().join(BUNDLED)).unwrap();
    assert!(rec.files.is_empty(), "a record of a game found current");
    assert!(!w.root().join(BUNDLED).join("pso_manifest.tsv").exists());
}

/// The app downloads its seed lists (docs/UPSTREAM-PROFILES.md): its index speaks for them. Upstream's list is compared with the one the index names, on this phone or not,
/// and « Jeux compatibles » counts its rows without the list.
#[test]
fn a_list_the_app_downloads_is_known_by_its_index() {
    let list: &[u8] = b"S\t1111111111111111_b\t0\n";
    let index = |blob: &str| {
        format!(
            "file\tx.bin\t9\taa\n{BUNDLED}\t0\t9\tbb\t4711\t{blob}\t-\t-\n{ONLINE}\t0\t9\tbb\t12\t{blob}\t-\t-\n"
        )
    };
    let table = game_tsv("Bundled Game", BUNDLED, "");
    for (blob, newer) in [(git_blob_sha1(list), false), ("0".repeat(40), true)] {
        let w = World::new(if newer { "index-newer" } else { "index-same" });
        w.bundle(BUNDLED, "game.tsv", &table);
        write(w.bundle_games().join("pso_lists.tsv"), index(&blob));
        w.gh.set_game(
            BUNDLED,
            &[
                ("game.tsv", table.as_bytes()),
                ("pso_manifest.tsv.gz", list),
            ],
        );
        // upstream lists a game with a pipeline list and no profile, which the app's index has too
        w.gh.set_game(ONLINE, &[("pso_manifest.tsv.gz", list)]);
        let l = games_list(&w.d, &w.bundle_games());
        assert_eq!(l.games[0].seed_rows, Some(4711));
        w.pass(&[BUNDLED], T0, false);
        assert_eq!(
            w.gh.asked()
                .iter()
                .any(|u| u.ends_with("pso_manifest.tsv.gz")),
            newer,
            "{:?}",
            w.gh.asked()
        );
        let l = games_list(&w.d, &w.bundle_games());
        let on = l.games.iter().find(|g| g.id == ONLINE).unwrap();
        assert_eq!(on.profile, ProfileState::None);
    }
}

#[test]
fn only_the_start_time_tables_are_ever_refreshed() {
    let w = newer_seed_world("which");
    w.bundle(BUNDLED, "bf_want.tsv", "0123456789abcdef\n");
    w.gh.set_game(
        BUNDLED,
        &[
            (
                "game.tsv",
                game_tsv("Bundled Game", BUNDLED, "fps_target\t60\n").as_bytes(),
            ),
            ("pso_manifest.tsv", NEW_SEED.as_bytes()),
            ("shader_seen.tsv", b"1111111111111111\n"),
            ("bench.tsv", b"x\n"),
            ("bf_want.tsv", b"ffffffffffffffff\n"),
            ("geo_mesh.tsv", b"g\n"),
            ("shader_facts_manual.tsv", b"f\n"),
            ("dual_want.tsv", b"d\n"),
        ],
    );
    let rep = w.pass(&[BUNDLED], T0, false);
    match World::outcome(&rep, BUNDLED) {
        Outcome::Updated(mut f) => {
            f.sort();
            assert_eq!(f, vec!["bench.tsv", "pso_manifest.tsv", "shader_seen.tsv"]);
        }
        o => panic!("{o:?}"),
    }
    let asked = w.gh.asked().join("\n");
    for never in ["bf_want", "geo_mesh", "shader_facts_manual", "dual_want"] {
        assert!(!asked.contains(never), "{never} was asked for:\n{asked}");
    }
    let names: BTreeSet<String> = fs::read_dir(w.root().join(BUNDLED))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    for n in &names {
        assert!(
            n == "refresh.txt" || REFRESHABLE.contains(&n.as_str()),
            "{n} is in the refresh folder"
        );
    }
    // game.tsv differs upstream (fps_target): said, never taken
    let rec = Record::read(&w.root().join(BUNDLED)).unwrap();
    assert!(
        rec.notes
            .iter()
            .any(|n| n.contains("game.tsv differs upstream in: fps_target")
                && n.contains("not taken")),
        "{:?}",
        rec.notes
    );
}

#[test]
fn a_day_gates_every_game_and_the_commit_gates_the_rest() {
    let w = newer_seed_world("daily");
    w.pass(&[BUNDLED], T0, false);
    w.gh.forget();

    // an hour later: nothing is asked at all
    let rep = w.pass(&[BUNDLED], T0 + 3600, false);
    assert_eq!(w.gh.asked(), Vec::<String>::new());
    assert_eq!(World::outcome(&rep, BUNDLED), Outcome::NotDue);
    assert!(!rep.index_asked);

    // a day later and main has not moved: ONE request, the commit
    let rep = w.pass(&[BUNDLED], T0 + DAY + 1, false);
    assert_eq!(
        w.gh.asked(),
        vec![format!("{API}/repos/seedds/nxnative/commits/main")]
    );
    assert!(matches!(
        World::outcome(&rep, BUNDLED),
        Outcome::Unchanged(_)
    ));
    assert!(rep.index_asked);
    w.gh.forget();

    // a player's request an hour after that: the commit again (it is the cheap question), nothing else
    let rep = w.pass(&[BUNDLED], T0 + DAY + 3600, true);
    assert_eq!(
        w.gh.asked(),
        vec![format!("{API}/repos/seedds/nxnative/commits/main")]
    );
    assert!(matches!(
        World::outcome(&rep, BUNDLED),
        Outcome::Unchanged(_)
    ));
    w.gh.forget();

    // main moved, but this game's folder did not: the dm/games listing is asked, the game's own is not
    w.gh.push_commit(2);
    let rep = w.pass(&[BUNDLED], T0 + 3 * DAY, false);
    let asked = w.gh.asked();
    assert!(asked.iter().any(|u| u.ends_with(GAMES_TREE)));
    assert!(
        !asked
            .iter()
            .any(|u| u.contains(&format!("games/{BUNDLED}"))),
        "{asked:?}"
    );
    assert!(matches!(
        World::outcome(&rep, BUNDLED),
        Outcome::Unchanged(_)
    ));
    w.gh.forget();

    // the game's folder changed upstream (more seed rows): its listing, and only the changed table
    let newer = format!("{NEW_SEED}S\t3333333333333333_b\t1\n");
    w.gh.set_game(
        BUNDLED,
        &[
            ("game.tsv", game_tsv("Bundled Game", BUNDLED, "").as_bytes()),
            ("pso_manifest.tsv", newer.as_bytes()),
        ],
    );
    w.gh.push_commit(3);
    let rep = w.pass(&[BUNDLED], T0 + 5 * DAY, false);
    assert_eq!(
        World::outcome(&rep, BUNDLED),
        Outcome::Updated(vec!["pso_manifest.tsv".into()])
    );
    assert_eq!(
        fs::read_to_string(w.root().join(BUNDLED).join("pso_manifest.tsv")).unwrap(),
        newer
    );
    let rec = Record::read(&w.root().join(BUNDLED)).unwrap();
    assert_eq!(rec.commit, w.gh.commit());
    assert_eq!(rec.changed_unix, T0 + 5 * DAY);
}

#[test]
fn a_file_already_refreshed_is_kept_not_downloaded_again() {
    let w = newer_seed_world("kept");
    w.pass(&[BUNDLED], T0, false);
    // another table appears upstream; the seed list is the same bytes
    w.gh.set_game(
        BUNDLED,
        &[
            ("game.tsv", game_tsv("Bundled Game", BUNDLED, "").as_bytes()),
            ("pso_manifest.tsv", NEW_SEED.as_bytes()),
            ("shader_seen.tsv", b"1111111111111111\n"),
        ],
    );
    w.gh.push_commit(2);
    w.gh.forget();
    let rep = w.pass(&[BUNDLED], T0 + 2 * DAY, false);
    assert_eq!(
        World::outcome(&rep, BUNDLED),
        Outcome::Updated(vec!["shader_seen.tsv".into()])
    );
    assert!(
        !w.gh.asked().iter().any(|u| u.ends_with("pso_manifest.tsv")),
        "{:?}",
        w.gh.asked()
    );
    let rec = Record::read(&w.root().join(BUNDLED)).unwrap();
    assert_eq!(rec.files.len(), 2);
    assert_eq!(
        fs::read_to_string(w.root().join(BUNDLED).join("pso_manifest.tsv")).unwrap(),
        NEW_SEED
    );
}

#[test]
fn every_failure_leaves_the_folder_and_the_record_as_they_were() {
    // a changed byte
    let w = newer_seed_world("corrupt");
    w.gh.with(|s| s.corrupt = Some("pso_manifest.tsv".into()));
    let rep = w.pass(&[BUNDLED], T0, false);
    assert!(
        matches!(World::outcome(&rep, BUNDLED), Outcome::Failed(m) if m.contains("not the listed file")),
        "{rep:?}"
    );
    assert!(!w.root().join(BUNDLED).exists());
    for e in fs::read_dir(w.root()).unwrap().flatten() {
        let n = e.file_name().to_string_lossy().into_owned();
        assert!(!n.contains(".part-") && !n.contains(".response"), "{n}");
    }

    // a good refresh, then upstream is unreachable at the next one: the old stays and serves
    let w = newer_seed_world("offline");
    w.pass(&[BUNDLED], T0, false);
    w.gh.with(|s| s.offline = true);
    let rep = w.pass(&[BUNDLED], T0 + 2 * DAY, false);
    assert!(rep.error.is_some(), "{rep:?}");
    assert_eq!(
        fs::read_to_string(w.root().join(BUNDLED).join("pso_manifest.tsv")).unwrap(),
        NEW_SEED
    );
    assert_eq!(
        Record::read(&w.root().join(BUNDLED)).unwrap().checked_unix,
        T0,
        "a failed pass is not a comparison"
    );

    // not UTF-8 text
    let w = newer_seed_world("binary");
    let bad: &[u8] = &[b'S', b'\t', 0xff, 0xfe, b'\n'];
    w.gh.set_game(
        BUNDLED,
        &[
            ("game.tsv", game_tsv("Bundled Game", BUNDLED, "").as_bytes()),
            ("pso_manifest.tsv", bad),
        ],
    );
    let rep = w.pass(&[BUNDLED], T0, false);
    assert!(
        matches!(World::outcome(&rep, BUNDLED), Outcome::Failed(m) if m.contains("not UTF-8")),
        "{rep:?}"
    );
    assert!(!w.root().join(BUNDLED).exists());
}

#[test]
fn a_rate_limit_stops_the_pass_at_once() {
    let w = newer_seed_world("rate");
    w.gh.set_game(ONLINE, &[("game.tsv", b"name\tx\n")]);
    w.gh.with(|s| s.rate_limited = true);
    let rep = w.pass(&[BUNDLED, ONLINE], T0, false);
    assert!(rep.rate_limited, "{rep:?}");
    assert!(
        rep.error
            .as_deref()
            .is_some_and(|e| e.contains("rate limit"))
    );
    assert_eq!(
        w.gh.asked().len(),
        1,
        "the first request was refused: no more are made"
    );
}

#[test]
fn a_pass_looks_at_a_bounded_number_of_games_and_leaves_the_rest_for_the_next() {
    let w = World::new("budget");
    let ids: Vec<String> = (0..5).map(|i| format!("0100CCCC0000000{i}")).collect();
    for id in &ids {
        w.bundle(id, "game.tsv", &game_tsv("G", id, ""));
        w.bundle(id, "pso_manifest.tsv", OLD_SEED);
        w.gh.set_game(
            id,
            &[
                ("game.tsv", game_tsv("G", id, "").as_bytes()),
                ("pso_manifest.tsv", format!("{NEW_SEED}# {id}\n").as_bytes()),
            ],
        );
    }
    let refs: Vec<&str> = ids.iter().map(|s| s.as_str()).collect();
    let rep = w.pass_with(
        &refs,
        PassOptions {
            max_games: 2,
            now: T0,
            ..PassOptions::default()
        },
    );
    let done = rep
        .games
        .iter()
        .filter(|(_, o)| matches!(o, Outcome::Updated(_)))
        .count();
    let deferred = rep
        .games
        .iter()
        .filter(|(_, o)| *o == Outcome::Deferred)
        .count();
    assert_eq!((done, deferred), (2, 3), "{rep:?}");
    // the next pass, an hour later, takes the ones left (the first two are not due)
    let rep = w.pass_with(
        &refs,
        PassOptions {
            max_games: 2,
            now: T0 + 3600,
            ..PassOptions::default()
        },
    );
    assert_eq!(rep.updated(), 2, "{rep:?}");
}

#[test]
fn a_table_over_the_cap_is_left_alone_and_said() {
    let w = newer_seed_world("cap");
    // the listing says it is 80 MiB; it is never asked for
    struct Big(Arc<Gh>);
    impl Fetcher for Big {
        fn get(&self, url: &str, a: &str, m: u64, out: &Path) -> Result<u16, String> {
            let r = self.0.get(url, a, m, out)?;
            if url.contains(&format!("games/{BUNDLED}?ref=")) {
                let text = fs::read_to_string(out).unwrap();
                let mut v: Vec<serde_json::Value> = serde_json::from_str(&text).unwrap();
                for e in &mut v {
                    if e["name"] == "pso_manifest.tsv" {
                        e["size"] = serde_json::json!(80u64 << 20);
                    }
                }
                fs::write(out, serde_json::to_string(&v).unwrap()).unwrap();
            }
            Ok(r)
        }
    }
    let mut up = w.up();
    up.fetcher = Some(Arc::new(Big(w.gh.clone())));
    let rep = run_pass(
        &up,
        &[BUNDLED.to_string()],
        &w.bundle_games(),
        &w.known(),
        &PassOptions {
            now: T0,
            ..PassOptions::default()
        },
        &mut |_| {},
    );
    assert!(matches!(
        World::outcome(&rep, BUNDLED),
        Outcome::Unchanged(_)
    ));
    assert!(!w.gh.asked().iter().any(|u| u.ends_with("pso_manifest.tsv")));
    let rec = Record::read(&w.root().join(BUNDLED)).unwrap();
    assert!(
        rec.notes
            .iter()
            .any(|n| n.contains("more than a refresh takes"))
    );
}

#[test]
fn a_chain_that_differs_is_reported_and_unreadable_pipeline_rows_are_counted() {
    let w = newer_seed_world("chain");
    w.gh.with(|s| s.chain = "19d183a2b462".into());
    let long_row = format!("R\t{}\n", "0".repeat(1024));
    let odd_row = format!("R\t{}\n", "0".repeat(777));
    let seed = format!("S\t1111111111111111_b\t0\n{long_row}{odd_row}X\tweird\n");
    w.gh.set_game(
        BUNDLED,
        &[
            ("game.tsv", game_tsv("Bundled Game", BUNDLED, "").as_bytes()),
            ("pso_manifest.tsv", seed.as_bytes()),
        ],
    );
    let ids = vec![BUNDLED.to_string()];
    let mut lines = Vec::new();
    let rep = run_pass(
        &w.up(),
        &ids,
        &w.bundle_games(),
        &w.known(),
        &PassOptions {
            now: T0,
            own_chain: "ce42b3f44d72".into(),
            ..PassOptions::default()
        },
        &mut |l| lines.push(l.to_string()),
    );
    assert_eq!(rep.chain, "19d183a2b462");
    assert_eq!(rep.chain_matches, Some(false));
    assert!(
        lines.iter().any(|l| l.contains("shader chain")
            && l.contains("19d183a2b462")
            && l.contains("ce42b3f44d72")
            && l.contains("skipped by the host")),
        "{lines:?}"
    );
    // taken all the same, with the rows the host cannot read counted
    assert!(matches!(World::outcome(&rep, BUNDLED), Outcome::Updated(_)));
    let rec = Record::read(&w.root().join(BUNDLED)).unwrap();
    assert!(
        rec.notes
            .iter()
            .any(|n| n.contains("1 of 2 pipeline rows") && n.contains("1 rows of an unknown kind")),
        "{:?}",
        rec.notes
    );
}

#[test]
fn off_means_no_request_and_no_trace() {
    let w = newer_seed_world("off");
    let mut up = w.up();
    up.fetcher = None;
    let rep = run_pass(
        &up,
        &[BUNDLED.to_string()],
        &w.bundle_games(),
        &w.known(),
        &PassOptions::default(),
        &mut |_| {},
    );
    assert!(rep.error.as_deref().is_some_and(|e| e.starts_with("off")));
    assert_eq!(w.gh.asked(), Vec::<String>::new());
    assert!(!w.root().exists());
}

#[test]
fn a_game_upstream_does_not_have_is_said_not_asked_about() {
    let w = newer_seed_world("absent");
    w.bundle("0100DDDD00000000", "game.tsv", "name\tLocal only\n");
    let rep = w.pass(&["0100DDDD00000000"], T0, false);
    assert_eq!(
        World::outcome(&rep, "0100DDDD00000000"),
        Outcome::NotUpstream
    );
    assert!(
        !w.gh.asked().iter().any(|u| u.contains("0100DDDD00000000")),
        "the index already says it is not there"
    );
}

#[test]
fn an_upstream_cached_game_is_compared_with_its_cache() {
    let w = World::new("cached");
    // not bundled: the app holds its upstream profile in the cache (docs/UPSTREAM-PROFILES.md)
    write(
        w.d.join("profiles-cache")
            .join(ONLINE)
            .join("pso_manifest.tsv"),
        OLD_SEED,
    );
    w.gh.set_game(
        ONLINE,
        &[
            ("game.tsv", b"name\tOnline Game\n"),
            ("pso_manifest.tsv", OLD_SEED.as_bytes()),
        ],
    );
    let rep = w.pass(&[ONLINE], T0, false);
    assert!(matches!(
        World::outcome(&rep, ONLINE),
        Outcome::Unchanged(_)
    ));
    assert!(!w.gh.asked().iter().any(|u| u.ends_with("pso_manifest.tsv")));
}

#[test]
fn the_index_round_trips_and_the_chain_header_is_read() {
    let w = newer_seed_world("index");
    w.pass(&[], T0, false);
    let idx = Index::read(&w.root()).unwrap();
    assert_eq!(idx.commit, w.gh.commit());
    assert_eq!(idx.chain, "ce42b3f44d72");
    assert!(idx.games.contains_key(BUNDLED));
    assert_eq!(Index::parse(&idx.to_text()), Some(idx));
    assert_eq!(
        parse_chain("#pragma once\n#define DMSH_CHAIN \"19D183A2B462\"\n"),
        Some("19d183a2b462".into())
    );
    assert_eq!(parse_chain("#define OTHER \"x\"\n"), None);
}

#[test]
fn the_list_of_compatible_games_is_the_bundle_plus_what_upstream_lists() {
    let w = newer_seed_world("list");
    w.bundle(
        BUNDLED,
        "shader_seen.tsv",
        "# keys\n1111111111111111\n2222222222222222\n",
    );
    w.gh.set_game(
        ONLINE,
        &[("game.tsv", game_tsv("Online Game", ONLINE, "").as_bytes())],
    );
    // offline: just the bundle, nothing asked
    let l = games_list(&w.d, &w.bundle_games());
    assert_eq!(l.games.len(), 1);
    assert_eq!(w.gh.asked().len(), 0);
    let g = &l.games[0];
    assert_eq!(g.id, BUNDLED);
    assert_eq!(g.title.as_deref(), Some("Bundled Game"));
    assert!(g.bundled && !g.online);
    assert_eq!(
        g.note.as_deref(),
        Some("Bundled Game (engine test), update 1.0.0.")
    );
    assert_eq!(g.version.as_deref(), Some("1.0.0"));
    assert_eq!(g.fps_target.as_deref(), Some("30"));
    assert_eq!((g.seed_rows, g.seen_rows), (Some(1), Some(2)));
    assert!(
        !g.status_in_readme,
        "no key says a status, and none is invented"
    );

    // with the online switch: the index, and the titles of the games the bundle lacks
    let rep = w.pass_with(
        &[],
        PassOptions {
            index_only: true,
            max_titles: 10,
            now: T0,
            ..PassOptions::default()
        },
    );
    assert_eq!(rep.titles_fetched, 1, "{rep:?}");
    let l = games_list(&w.d, &w.bundle_games());
    assert_eq!(l.games.len(), 2);
    let on = l.games.iter().find(|g| g.id == ONLINE).unwrap();
    assert_eq!(on.title.as_deref(), Some("Online Game"));
    assert!(on.online && !on.bundled);
    assert_eq!(on.seed_rows, None, "no table of it on this phone to count");
    let b = l.games.iter().find(|g| g.id == BUNDLED).unwrap();
    assert!(b.bundled && b.online);
    assert_eq!(l.index_commit, w.gh.commit());
    // the titles are not asked again while the folder is the same
    w.gh.forget();
    let rep = w.pass_with(
        &[],
        PassOptions {
            index_only: true,
            max_titles: 10,
            force: true,
            now: T0 + 10,
            ..PassOptions::default()
        },
    );
    assert_eq!(rep.titles_fetched, 0);
    assert!(!w.gh.asked().iter().any(|u| u.ends_with("game.tsv")));
    // a refreshed seed list is the one counted
    w.pass(&[BUNDLED], T0 + 20, true);
    let l = games_list(&w.d, &w.bundle_games());
    let b = l.games.iter().find(|g| g.id == BUNDLED).unwrap();
    assert_eq!(b.seed_rows, Some(3));
    assert_eq!(b.refreshed_commit.as_deref(), Some(w.gh.commit().as_str()));
    // the bundle's gzipped list (five rows) does not hide the refreshed plain one: the host reads the refreshed folder's list, as its own
    // `.gz` first but in that folder only
    let mut z = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    std::io::Write::write_all(&mut z, b"S\ta\t0\nS\tb\t0\nS\tc\t0\nS\td\t0\nS\te\t0\n").unwrap();
    fs::write(
        w.bundle_games()
            .join(BUNDLED)
            .join(ibuilder_pipeline::seedlist::SEED_GZ),
        z.finish().unwrap(),
    )
    .unwrap();
    let l = games_list(&w.d, &w.bundle_games());
    let b = l.games.iter().find(|g| g.id == BUNDLED).unwrap();
    assert_eq!(
        b.seed_rows,
        Some(3),
        "the refreshed list is the one counted"
    );
}

#[test]
fn the_list_tells_an_online_profile_from_a_pipeline_list_only() {
    const LIST: &str = "0100CCCC00000000";
    let w = newer_seed_world("list-kinds");
    w.gh.set_game(
        ONLINE,
        &[("game.tsv", game_tsv("Online Game", ONLINE, "").as_bytes())],
    );
    w.gh.set_game(LIST, &[("pso_manifest.tsv", b"S\ta\t0\n")]);
    let state = |id: &str| {
        let l = games_list(&w.d, &w.bundle_games());
        l.games.iter().find(|g| g.id == id).unwrap().profile
    };
    let pass = |max_titles, now| {
        w.pass_with(
            &[],
            PassOptions {
                index_only: true,
                force: true,
                max_titles,
                now,
                ..PassOptions::default()
            },
        )
    };
    pass(0, T0);
    assert_eq!(state(BUNDLED), ProfileState::Bundled);
    assert_eq!(state(ONLINE), ProfileState::Unknown, "not looked at yet");
    pass(10, T0 + 10);
    assert_eq!(state(ONLINE), ProfileState::Online);
    assert_eq!(state(LIST), ProfileState::None, "listed, without a profile");
    // a folder that changed is looked at again, and a 404 alone is remembered: the next pass does not ask a second time
    w.gh.set_game(LIST, &[("pso_manifest.tsv", b"S\tb\t0\n")]);
    w.gh.push_commit(99);
    pass(0, T0 + 20);
    assert_eq!(state(LIST), ProfileState::Unknown);
    pass(10, T0 + 30);
    assert_eq!(state(LIST), ProfileState::None);
    w.gh.forget();
    pass(10, T0 + 40);
    assert!(!w.gh.asked().iter().any(|u| u.ends_with("game.tsv")));
}

/// A `game.tsv` with no usable name is remembered: its folder does not take another's place at every pass.
#[test]
fn a_table_without_a_name_is_not_asked_again() {
    let w = newer_seed_world("title-nameless");
    w.gh.set_game(ONLINE, &[("game.tsv", b"title_id\t0\nfps_target\t30\n")]);
    let pass = |now| {
        w.pass_with(
            &[],
            PassOptions {
                index_only: true,
                force: true,
                max_titles: 10,
                now,
                ..PassOptions::default()
            },
        )
    };
    assert_eq!(pass(T0).titles_fetched, 0);
    assert!(w.gh.asked().iter().any(|u| u.ends_with("game.tsv")));
    w.gh.forget();
    assert_eq!(pass(T0 + 10).titles_fetched, 0);
    assert!(!w.gh.asked().iter().any(|u| u.ends_with("game.tsv")));
    let l = games_list(&w.d, &w.bundle_games());
    let g = l.games.iter().find(|g| g.id == ONLINE).unwrap();
    assert_eq!(g.title, None);
    assert_eq!(g.profile, ProfileState::Online); // it has a table all the same
}

#[test]
fn the_game_header_that_points_at_the_readme_is_not_a_note_and_says_where_the_status_is() {
    let w = World::new("readme");
    w.bundle(
        BUNDLED,
        "game.tsv",
        "# Format: see dm/games/README.md; bring-up evidence and status: README.md.\n# Real note here.\nname\tX\n",
    );
    let l = games_list(&w.d, &w.bundle_games());
    assert_eq!(l.games[0].note.as_deref(), Some("Real note here."));
    assert!(l.games[0].status_in_readme);
}

#[test]
fn the_status_for_settings_names_the_last_comparison_and_commit() {
    let w = newer_seed_world("status");
    assert!(status_json(&w.d)["index"].is_null());
    w.pass(&[BUNDLED], T0, false);
    let s = status_json(&w.d);
    assert_eq!(s["index"]["commit"], w.gh.commit());
    assert_eq!(s["last_checked_unix"], T0);
    assert_eq!(s["last_changed_unix"], T0);
    assert_eq!(s["last_changed_commit"], w.gh.commit());
    assert_eq!(s["refreshed"][0]["files"][0], "pso_manifest.tsv");
    let _ = SCHEMA_KEYS.len();
}

/// C-5.3: every game folder is looked at, however many there are; a listing cut short is an error, not « up to date »; the index an earlier version left cut at 1,000 games is asked again.
#[test]
fn every_game_of_a_large_repository_is_looked_at() {
    let w = newer_seed_world("refresh-large");
    // BUNDLED sorts after the first thousand names
    for i in 0..1200u32 {
        w.gh.set_game(&format!("00000000{i:08X}"), &[("game.tsv", b"x")]);
    }
    w.gh.with(|s| s.truncated = true);
    let rep = w.pass(&[BUNDLED], T0, true);
    assert!(
        rep.error
            .as_deref()
            .is_some_and(|e| e.contains("cut short")),
        "{rep:?}"
    );
    w.gh.with(|s| s.truncated = false);

    // the index of the contents API: this very commit, its first 1,000 games
    let cut = ibuilder_profile::refresh::Index {
        git_ref: w.up().git_ref,
        commit: w.gh.commit(),
        fetched_unix: T0,
        chain: String::new(),
        games: (0..1000u32)
            .map(|i| (format!("00000000{i:08X}"), w.gh.commit()))
            .collect(),
    };
    write(
        w.root().join(ibuilder_profile::refresh::INDEX),
        cut.to_text(),
    );
    let rep = w.pass(&[BUNDLED], T0 + 60, true);
    assert!(
        matches!(World::outcome(&rep, BUNDLED), Outcome::Updated(..)),
        "{:?}",
        rep.games
    );
}
