//! `ibuilder air-census FILE|DIR...`: why shaders stay `.metal` across games, the reasons ranked by the shaders they hold back.
//!
//! It reads what the builds leave: each pack's `air_fallback.tsv` (every reason, with an example key: `ibuilder_shaderbuild::build::air_fallback_tsv`),
//! and, for builds made before it existed, the `air emit:` / `air side fallbacks:` lines of `pipeline.stages.log` (their top 8 only). A folder is searched
//! for both. The same game counted from two sources (its pack and its log) is counted once: the pack wins.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// One input: a label (the file's path, for the report) and its text.
pub struct Source {
    pub label: String,
    pub text: String,
}

#[derive(Default, Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub count: usize,
    pub games: BTreeSet<String>,
    /// `<game>:<key>` of one shader that fell back for it, when the source names one
    pub example: Option<String>,
}

/// (kind, reason) → row; kind is `core` (a shader's own `_b`) or `side` (a `_bx` / `_bf` / `_bv` variant).
pub type Census = BTreeMap<(String, String), Row>;

/// The files under `paths` the census reads: `air_fallback.tsv` and `*stages.log`, a folder searched to any depth (symbolic links not followed).
pub fn collect_files(paths: &[PathBuf]) -> Vec<PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>, depth: usize) {
        if depth > 12 {
            return;
        }
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        let mut names: Vec<_> = rd.flatten().collect();
        names.sort_by_key(|e| e.file_name());
        for e in names {
            let Ok(ft) = e.file_type() else { continue };
            let p = e.path();
            if ft.is_dir() {
                walk(&p, out, depth + 1);
            } else if ft.is_file() && wanted(&p) {
                out.push(p);
            }
        }
    }
    fn wanted(p: &Path) -> bool {
        let n = p
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        n == "air_fallback.tsv" || n.ends_with("stages.log")
    }
    let mut out = Vec::new();
    for p in paths {
        if p.is_dir() {
            walk(p, &mut out, 0);
        } else {
            out.push(p.clone());
        }
    }
    out
}

/// The game an `air_fallback.tsv` belongs to: its pack folder's name (`Documents/shaders/[<profile>/]<tid>/air_fallback.tsv`), else the label.
fn game_of_pack(label: &str) -> String {
    Path::new(label)
        .parent()
        .and_then(|d| d.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| label.to_string())
}

fn add(c: &mut Census, kind: &str, reason: &str, n: usize, game: &str, example: Option<String>) {
    let r = c.entry((kind.to_string(), reason.to_string())).or_default();
    r.count += n;
    r.games.insert(game.to_string());
    if r.example.is_none() {
        r.example = example;
    }
}

/// `reason=count, reason=count` (a log line's list): a reason may hold `=` but never `, ` (the build buckets its errors so).
fn parse_list(list: &str) -> Vec<(String, usize)> {
    list.split(", ")
        .filter_map(|item| {
            let (r, n) = item.trim().rsplit_once('=')?;
            Some((r.to_string(), n.trim().parse().ok()?))
        })
        .collect()
}

/// The `air emit:` / `air side fallbacks:` lines of a stages log, each with the game it belongs to: the build's own lines come before the
/// `stage 3 shaders: Documents/shaders/<tid> built ...` line that names the game.
fn parse_stages_log(text: &str) -> Vec<(String, String, String, usize)> {
    let mut done = Vec::new();
    let mut pending: Vec<(String, String, usize)> = Vec::new();
    for line in text.lines() {
        let line = line.trim_end();
        if let Some(rest) = line.strip_prefix("air emit: ") {
            if let Some((_, top)) = rest.split_once("; top fallbacks: ") {
                for (r, n) in parse_list(top) {
                    pending.push(("core".into(), r, n));
                }
            }
        } else if let Some(rest) = line.strip_prefix("air side fallbacks: ") {
            if let (Some(a), Some(b)) = (rest.find('('), rest.rfind(')')) {
                if a < b {
                    for (r, n) in parse_list(&rest[a + 1..b]) {
                        pending.push(("side".into(), r, n));
                    }
                }
            }
        } else if let Some(rest) = line.strip_prefix("stage 3 shaders: Documents/shaders/") {
            let tid = rest
                .split(|c: char| c == ' ' || c == '/')
                .next()
                .unwrap_or("?")
                .to_string();
            for (k, r, n) in pending.drain(..) {
                done.push((tid.clone(), k, r, n));
            }
        }
    }
    for (k, r, n) in pending {
        done.push(("?".into(), k, r, n));
    }
    done
}

/// The census of `sources`, and the games it read.
pub fn census(sources: &[Source]) -> (Census, BTreeSet<String>) {
    let mut c = Census::new();
    let mut games = BTreeSet::new();
    let mut from_packs = BTreeSet::new();
    let mut logs = Vec::new();
    for s in sources {
        if s.text.starts_with("# air_fallback v1") {
            let game = game_of_pack(&s.label);
            from_packs.insert(game.clone());
            games.insert(game.clone());
            for line in s.text.lines().filter(|l| !l.starts_with('#')) {
                let f: Vec<&str> = line.split('\t').collect();
                if f.len() >= 3
                    && let Ok(n) = f[2].parse::<usize>()
                {
                    let ex = f
                        .get(3)
                        .filter(|k| !k.is_empty())
                        .map(|k| format!("{game}:{k}"));
                    add(&mut c, f[0], f[1], n, &game, ex);
                }
            }
        } else {
            logs.push(s);
        }
    }
    for s in logs {
        // a game built several times in one log: its last build counts
        let mut current: BTreeMap<String, Vec<(String, String, usize)>> = BTreeMap::new();
        let mut seen_order: Vec<String> = Vec::new();
        for (g, k, r, n) in parse_stages_log(&s.text) {
            if !seen_order.last().is_some_and(|x| *x == g) {
                // a new build of `g` starts: what it had before is replaced
                current.remove(&g);
                seen_order.push(g.clone());
            }
            current.entry(g).or_default().push((k, r, n));
        }
        for (g, rows) in current {
            if from_packs.contains(&g) {
                continue;
            }
            games.insert(g.clone());
            for (k, r, n) in rows {
                add(&mut c, &k, &r, n, &g, None);
            }
        }
    }
    (c, games)
}

/// The census as text: totals, then every reason by the shaders it holds back.
pub fn report(c: &Census, games: &BTreeSet<String>) -> String {
    let mut out = format!(
        "AIR census: {} game(s): {}\n",
        games.len(),
        games.iter().cloned().collect::<Vec<_>>().join(", ")
    );
    for kind in ["core", "side"] {
        let total: usize = c
            .iter()
            .filter(|((k, _), _)| k == kind)
            .map(|(_, r)| r.count)
            .sum();
        out.push_str(&format!(
            "{kind}: {total} shader(s) left .metal{}\n",
            if kind == "core" {
                " (the shader itself)"
            } else {
                " (a side variant: _bx / _bf / _bv)"
            }
        ));
    }
    let mut rows: Vec<(&(String, String), &Row)> = c.iter().collect();
    rows.sort_by(|a, b| b.1.count.cmp(&a.1.count).then_with(|| a.0.cmp(b.0)));
    out.push_str("\nkind\tcount\tgames\treason\texample\n");
    for ((kind, reason), r) in rows {
        out.push_str(&format!(
            "{kind}\t{}\t{}\t{reason}\t{}\n",
            r.count,
            r.games.len(),
            r.example.as_deref().unwrap_or("-")
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOG: &str = "stage 1/5 nsp: Kirby.xci read\n\
air emit: 27267 .metallib (5131 direct, 15543 _bx, 5940 _bf, 3889 _bv), 21 .metal fallback; top fallbacks: mesh_vs=11, stage:gs=10\n\
air side fallbacks: 4415 .metal (side_bf:air:mainN_f requires N..N plain color outputs and <=N fetch call=4345, side_bf:air:tiled fetch mixed-use texture ambiguous=70)\n\
stage 3 shaders: air emit: 27267 .metallib, 21 .metal fallback; top fallbacks: mesh_vs=11, stage:gs=10\n\
stage 3 shaders: Documents/shaders/01004D300C5AE000 built on this device in 188 s (27288 shaders)\n\
air emit: 5106 .metallib (136 direct), 43 .metal fallback; top fallbacks: stage:ds=18, stage:hs=15, stage:gs=10\n\
stage 3 shaders: Documents/shaders/0100DCA0064A6000 built on this device in 63 s\n";

    #[test]
    fn a_stages_log_counts_each_game_once_and_skips_the_summary_line() {
        let (c, games) = census(&[Source {
            label: "pipeline.stages.log".into(),
            text: LOG.into(),
        }]);
        assert_eq!(
            games.into_iter().collect::<Vec<_>>(),
            vec!["01004D300C5AE000", "0100DCA0064A6000"]
        );
        let gs = &c[&("core".to_string(), "stage:gs".to_string())];
        assert_eq!((gs.count, gs.games.len()), (20, 2)); // not 30: the « stage 3 shaders: air emit » repeat is not a build
        assert_eq!(
            c[&(
                "side".to_string(),
                "side_bf:air:mainN_f requires N..N plain color outputs and <=N fetch call"
                    .to_string()
            )]
                .count,
            4345
        );
        let r = report(&c, &BTreeSet::new());
        assert!(
            r.lines().nth(5).unwrap().starts_with("side\t4345\t1\t"),
            "{r}"
        );
    }

    #[test]
    fn a_pack_report_wins_over_the_log_of_the_same_game() {
        let tsv = "# air_fallback v1\n# translated\t10\ncore\tstage:gs\t3\t00aa\n";
        let (c, _) = census(&[
            Source {
                label: "shaders/classic_v1/0100DCA0064A6000/air_fallback.tsv".into(),
                text: tsv.into(),
            },
            Source {
                label: "pipeline.stages.log".into(),
                text: LOG.into(),
            },
        ]);
        let gs = &c[&("core".to_string(), "stage:gs".to_string())];
        assert_eq!(gs.count, 13); // Kirby's 10 from the log + Luigi's 3 from its pack (not its log's 10)
        assert_eq!(gs.example.as_deref(), Some("0100DCA0064A6000:00aa"));
    }

    #[test]
    fn a_game_built_twice_in_one_log_counts_its_last_build() {
        let log = "air emit: 1 .metallib, 5 .metal fallback; top fallbacks: stage:gs=5\nstage 3 shaders: Documents/shaders/AAAA built\n\
air emit: 1 .metallib, 2 .metal fallback; top fallbacks: stage:gs=2\nstage 3 shaders: Documents/shaders/BBBB built\n\
air emit: 1 .metallib, 1 .metal fallback; top fallbacks: stage:gs=1\nstage 3 shaders: Documents/shaders/AAAA built\n";
        let (c, _) = census(&[Source {
            label: "x.stages.log".into(),
            text: log.into(),
        }]);
        assert_eq!(c[&("core".to_string(), "stage:gs".to_string())].count, 3);
    }
}
