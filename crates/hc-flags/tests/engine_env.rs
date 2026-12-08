//! `ENGINE_ENV`: which engine switches a flag turns on — and, more importantly, which ones it must
//! never claim.
//!
//! These tests exist because the app used to map `HYPER_EXP_INDIRECT_CMD_BUFFER` onto
//! `DM_PSO_HYBRID`.  That switch is real and the ICB bit is real, but they are unrelated: the
//! engine has no `MTLIndirectCommandBuffer` path (`docs/ENGINE-ACCEL.md`, accelerator 5), so the
//! toggle looked wired in the UI while changing nothing but the pipeline wait.
//!
//! The decisions of **2026-11-28** closed two accelerators outright (bindless Tier 2 for its shader
//! cache cost, ICB because `MTLDrawIndexedPrimitivesIndirectArguments` already covers NVN).  Their
//! tests are written the *other* way round — "this bit sets no switch, and says why" — so the
//! regression they guard against is a future pass quietly wiring them back in.
//!
//! The last test reads the engine's own switch manifest when the checkout is reachable
//! (`$IOSBUILDER`, else the sibling layout `../../iOSBuilder` of this repository).  It is a no-op
//! with a printed reason when the engine tree is not there, so `cargo test` stays green on a
//! machine without it — but on a machine that has the engine, a switch name we invented fails.

use hc_flags::*;
use std::path::PathBuf;

#[test]
fn wired_flags_drive_proven_engine_switches() {
    assert_eq!(
        Flags::new(MEMORYLESS_2FRAME).engine_env(),
        vec![("DM_NVN_MEMLESS", "1"), ("DM_NVN_MS_FUSE", "1")],
    );
    assert_eq!(
        Flags::new(METALFX_UPSCALER).engine_env(),
        vec![
            ("DM_PRESENT_UPSCALE", "metalfx"),
            ("DM_NVN_MFX_DIRECT", "1"),
        ],
        "HYPER_EXP_METALFX_UPSCALER must turn the engine's present scaler on; \
         DM_NVN_MFX_DIRECT alone only changes how its input is fed and is inert while \
         DM_PRESENT_UPSCALE is off (its default)"
    );
    assert_eq!(
        Flags::new(SMART_MIP_DROP_8GB).engine_env(),
        vec![("DM_NVN_TEX_MIP_SKIP", "1")],
    );
    // DM_UPSCALER is compiled behind DM_GAME_UPSCALER_N (0 in the generic host): the flag sets nothing
    assert!(Flags::new(BYPASS_NEURAL_UPSCALE).engine_env().is_empty());
}

// ---- The closed accelerators: no engine path or decided against -------------------------------

/// The exact list of closed flags.
#[test]
fn the_closed_set_is_the_seven_discarded_or_unbacked() {
    let mut names: Vec<&str> = DISCARDED.iter().map(|(_, n, _)| *n).collect();
    names.sort_unstable();
    assert_eq!(
        names,
        vec![
            "HYPER_EXP_BYPASS_NEURAL_UPSCALE",
            "HYPER_EXP_FUNC_CONST_FOLDING",
            "HYPER_EXP_INDIRECT_CMD_BUFFER",
            "HYPER_EXP_MTL_BINDLESS_TIER2",
            "HYPER_EXP_NV2MSL_COMPILER",
            "HYPER_EXP_UMA_ZERO_COPY_64K",
            "HYPER_EXP_VM_REMAP_16K_ONLY",
        ],
    );
}

/// Bindless Tier 2: two shader caches, 76 000 shaders, no gain.  It must not come back wired.
#[test]
fn bindless_tier2_is_closed_and_sets_no_switch() {
    let flags = Flags::new(MTL_BINDLESS_TIER2);
    assert!(
        flags.engine_env().is_empty(),
        "bindless Tier 2 is closed (cache cost, 2026-11-28); got {:?}",
        flags.engine_env()
    );
    assert!(
        !flags.has_engine_env(),
        "bindless Tier 2 must not look wired"
    );
    assert!(
        !ENGINE_ENV
            .iter()
            .any(|(bit, _, _)| *bit == MTL_BINDLESS_TIER2),
        "HYPER_EXP_MTL_BINDLESS_TIER2 is in ENGINE_ENV again — the decision of 2026-11-28 is undone"
    );
    match verdict(MTL_BINDLESS_TIER2) {
        Verdict::Discarded(why) => assert!(
            why.contains("cache"),
            "the reason the UI prints must name the cache cost; got {why:?}"
        ),
        other => panic!("bindless Tier 2 must read as discarded, not {other:?}"),
    }
}

/// ICB: `MTLDrawIndexedPrimitivesIndirectArguments` covers NVN.  Never `DM_PSO_HYBRID`, never any
/// switch at all.
#[test]
fn icb_is_closed_and_claims_no_engine_switch() {
    let flags = Flags::new(INDIRECT_CMD_BUFFER);
    assert!(
        flags.engine_env().is_empty(),
        "HYPER_EXP_INDIRECT_CMD_BUFFER has no engine path; got {:?}",
        flags.engine_env()
    );
    assert!(!flags.has_engine_env());
    // The exact regression: this pairing is what the app shipped.
    assert!(
        !flags
            .engine_env()
            .iter()
            .any(|(name, _)| *name == "DM_PSO_HYBRID"),
        "ICB must never be mapped onto the pipeline-wait switch"
    );
    assert!(
        !ENGINE_ENV
            .iter()
            .any(|(bit, _, _)| *bit == INDIRECT_CMD_BUFFER),
        "HYPER_EXP_INDIRECT_CMD_BUFFER is in ENGINE_ENV again — the decision of 2026-11-28 is undone"
    );
    match verdict(INDIRECT_CMD_BUFFER) {
        Verdict::Discarded(why) => assert!(
            why.contains("IndirectArguments"),
            "the reason the UI prints must name what already covers NVN; got {why:?}"
        ),
        other => panic!("ICB must read as discarded, not {other:?}"),
    }
}

/// No bit is ever both wired and closed: the table would then contradict the UI and the log.
#[test]
fn no_flag_is_both_wired_and_closed() {
    for (bit, name, _) in DISCARDED {
        assert!(
            !ENGINE_ENV.iter().any(|(b, _, _)| b == bit),
            "{name} is closed but still in ENGINE_ENV"
        );
        assert_eq!(
            verdict(*bit),
            Verdict::Discarded(DISCARDED.iter().find(|(b, _, _)| b == bit).unwrap().2),
            "{name}: verdict must be the closed one"
        );
    }
    for (bit, name, _) in ENGINE_ENV {
        assert_eq!(
            verdict(*bit),
            Verdict::Wired,
            "{name}: a switch means wired"
        );
    }
}

/// A closed flag is still a *known* bit: `hyperflags.tsv` from an older build round-trips, and the
/// shader cache it names keeps being read (no re-emission happened, so the pack is still valid).
#[test]
fn a_closed_flag_still_round_trips_and_keeps_its_cache_dir() {
    let f = Flags::new(MTL_BINDLESS_TIER2);
    assert_eq!(f.unknown(), 0, "a closed flag is known, not unknown");
    assert_eq!(f.shader_cache_dir(), "bindless_v1");
    assert_eq!(Flags::new(0).shader_cache_dir(), "classic_v1");
}

// ---- Every flag is either wired or discarded: no inert "pending" flag remains ----------------

#[test]
fn no_flag_is_left_pending() {
    for (bit, name, _) in CATALOGUE {
        assert_ne!(
            verdict(*bit),
            Verdict::Pending,
            "{name} must be either wired or discarded, never pending"
        );
    }
    for (bit, name, _) in DISCARDED {
        let env = Flags::new(*bit).engine_env();
        assert!(
            env.is_empty(),
            "{name} is discarded and must set no engine switch; got {env:?}"
        );
    }
}

#[test]
fn a_word_never_lists_a_switch_twice_and_the_core_sets_nothing() {
    assert!(Flags::new(DEFAULT).engine_env().is_empty());
    let all = Flags::new(KNOWN).engine_env();
    let mut names: Vec<&str> = all.iter().map(|(n, _)| *n).collect();
    let before = names.len();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), before, "duplicate switch in {all:?}");
}

/// Every switch we set is one the engine documents as a switch (`switch` / `player` in its own
/// `env_switches.tsv`).  Catches an invented or renamed `DM_*` name: the engine would ignore it in
/// silence and the flag would look wired while doing nothing.
#[test]
fn every_switch_is_one_the_engine_documents() {
    let root = std::env::var_os("IOSBUILDER")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            // The sibling checkout this repository is developed beside.
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../iOSBuilder")
        });
    let engine_manifest = root.join("engine/docs/env_switches.tsv");
    let Ok(text) = std::fs::read_to_string(&engine_manifest) else {
        eprintln!(
            "skipped: {} not found (set IOSBUILDER=/path/to/iOSBuilder to check)",
            engine_manifest.display()
        );
        return;
    };
    let documented: Vec<(&str, &str)> = text
        .lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .filter_map(|l| {
            let mut it = l.split('\t');
            Some((it.next()?, it.next()?))
        })
        .collect();
    let reads_manifest = manifest();
    for (_bit, name, value) in ENGINE_ENV {
        if let Some(row) = documented.iter().find(|(n, _)| n == name) {
            assert!(
                row.1 == "switch" || row.1 == "player",
                "{name} is a {} row, not a switch",
                row.1
            );
        } else {
            assert!(
                reads_manifest.contains_key(*name),
                "{name} is neither in {} nor in tests/engine_reads.tsv",
                engine_manifest.display()
            );
        }
        assert!(!value.is_empty(), "{name} is set to an empty value");
    }
}

// ---- Every DM_* the app can send is READ by the shipped engine -------------------------------
//
// `engine_reads.tsv` is the manifest: each switch the app can set (the settings sheet, the
// profiles, GameApp's rows, `ENGINE_ENV`) and where the patched next engine reads it.  The first
// test needs no engine checkout, so it runs everywhere: adding a `DM_*` to the app without a row
// here fails.  The second compares the rows with the engine's sources when they are reachable.
// Both exist because a switch the engine never reads looks wired in the UI and does nothing
// (`DM_NVN_TEX_MIP_LEVELS` was sent for a form of `DM_NVN_TEX_MIP_SKIP` the engine no longer has;
// `DM_NVN_TEX_MIP_SKIP=512` read as "two levels").

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// `(layer, where)` by switch
fn manifest() -> BTreeMap<String, (String, String)> {
    let text = std::fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/engine_reads.tsv"),
    )
    .expect("tests/engine_reads.tsv");
    let mut out = BTreeMap::new();
    for l in text
        .lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
    {
        let mut it = l.split('\t');
        let (name, layer, at) = (
            it.next().unwrap(),
            it.next().expect("a layer"),
            it.next().expect("a place"),
        );
        assert!(
            matches!(layer, "engine" | "patch" | "host"),
            "{name}: layer {layer}"
        );
        assert!(
            out.insert(name.to_string(), (layer.to_string(), at.to_string()))
                .is_none(),
            "{name} twice"
        );
    }
    out
}

/// Every switch the app can send: the settings module's, and the hyper flags'.
fn app_switches() -> BTreeSet<String> {
    let mut all: BTreeSet<String> = ibuilder_pipeline::settings::settable_switches()
        .into_iter()
        .map(String::from)
        .collect();
    all.extend(ENGINE_ENV.iter().map(|(_, n, _)| n.to_string()));
    all
}

#[test]
fn every_switch_the_app_can_send_has_a_row_in_the_engine_read_manifest() {
    let rows = manifest();
    let missing: Vec<String> = app_switches()
        .into_iter()
        .filter(|n| !rows.contains_key(n))
        .collect();
    assert!(
        missing.is_empty(),
        "the app can send {missing:?}, which the engine-read manifest (tests/engine_reads.tsv) does not list: \
         find where the engine reads each one and add the row, or do not send it"
    );
    // the switches that were sent and that the engine never read
    let gone = "DM_NVN_TEX_MIP_LEVELS";
    assert!(!rows.contains_key(gone), "{gone}: no engine reads it");
    assert!(
        !app_switches().contains(gone),
        "the app still sends {gone}, which no engine reads"
    );
    // the manifest does not list what the app does not send (it would hide a switch that was dropped)
    let sent = app_switches();
    let stale: Vec<&String> = rows.keys().filter(|n| !sent.contains(*n)).collect();
    assert!(
        stale.is_empty(),
        "manifest rows the app does not send: {stale:?}"
    );
}

/// Source files of an engine tree (`dm/`), tests left out.
fn engine_sources(tree: &Path) -> Vec<String> {
    fn walk(dir: &Path, out: &mut Vec<String>) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for e in rd.flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            if p.is_dir() {
                if name != "tests" && name != "third_party" && name != ".git" {
                    walk(&p, out);
                }
            } else if matches!(
                p.extension().and_then(|x| x.to_str()),
                Some("c" | "m" | "mm" | "h" | "inc" | "swift")
            ) && let Ok(t) = std::fs::read_to_string(&p)
            {
                out.push(t);
            }
        }
    }
    let mut out = Vec::new();
    walk(&tree.join("dm"), &mut out);
    out
}

/// The added lines (`+`) of the engine patches that belong to a source file that is not a test
fn patch_added_lines(dir: &Path) -> String {
    let mut out = String::new();
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "patch"))
        .collect();
    files.sort();
    for f in files {
        let Ok(text) = std::fs::read_to_string(&f) else {
            continue;
        };
        let mut in_test_file = false;
        for l in text.lines() {
            if let Some(rest) = l.strip_prefix("+++ ") {
                in_test_file = rest.contains("/tests/");
            } else if l.starts_with('+') && !in_test_file {
                out.push_str(l);
                out.push('\n');
            }
        }
    }
    out
}

/// whether the engine reads `name`: the quoted name is in a source file (an environment read: `getenv("X")`, `sw_on("X")`, ...)
fn reads(sources: &[String], extra: &str, name: &str) -> bool {
    let q = format!("\"{name}\"");
    sources.iter().any(|s| s.contains(&q)) || extra.contains(&q)
}

/// The patched engine tree if there is one, else the base tree with the patches' added lines.
fn engine_tree() -> Option<(Vec<String>, String, PathBuf)> {
    let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(t) = std::env::var_os("IBUILDER_ENGINE_TREE") {
        candidates.push(PathBuf::from(t));
    }
    candidates.push(repo.join("target/host-work-next/engine"));
    candidates.push(repo.join("target/engine-sync/base-next"));
    let patches = repo.join("engine-patches-next");
    for c in candidates {
        if c.join("dm").is_dir() {
            // a base tree has not the patches applied: their added lines count (a patched tree has them twice, which changes nothing)
            return Some((engine_sources(&c), patch_added_lines(&patches), c));
        }
    }
    None
}

fn local_env_value(repo: &std::path::Path, var: &str) -> Option<PathBuf> {
    let text = std::fs::read_to_string(repo.join("scripts/local.env")).ok()?;
    for line in text.lines() {
        let Some(rest) = line.trim().strip_prefix("export ") else {
            continue;
        };
        let rest = rest.trim();
        let Some((k, v)) = rest.split_once('=') else {
            continue;
        };
        if k.trim() != var {
            continue;
        }
        let v = v.trim().trim_matches('"').trim_matches('\'');
        let prefix = format!("${{{var}-");
        let val = v
            .strip_prefix(&prefix)
            .and_then(|s| s.strip_suffix('}'))
            .unwrap_or(v);
        if !val.is_empty() {
            return Some(PathBuf::from(val));
        }
    }
    None
}

#[test]
fn every_manifest_switch_is_read_by_the_engine_tree() {
    let Some((sources, patched, tree)) = engine_tree() else {
        eprintln!(
            "skipped: no engine tree (set IBUILDER_ENGINE_TREE=<patched engine>, or run scripts/make-next-base.sh): \
             the manifest's own check ran in the other test"
        );
        return;
    };
    let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let host_dir: Option<Vec<String>> = std::env::var_os("IOSBUILDER_WORKTREE")
        .map(PathBuf::from)
        .filter(|r| r.join("load").is_dir())
        .or_else(|| {
            std::env::var_os("IOSBUILDER")
                .map(PathBuf::from)
                .filter(|r| r.join("load").is_dir())
        })
        .or_else(|| {
            local_env_value(&repo, "IOSBUILDER_WORKTREE").filter(|r| r.join("load").is_dir())
        })
        .or_else(|| local_env_value(&repo, "IOSBUILDER").filter(|r| r.join("load").is_dir()))
        .or_else(|| Some(repo.join("../iOSBuilder")).filter(|r| r.join("load").is_dir()))
        .map(|r| r.join("load"))
        .map(|d| {
            let mut v = Vec::new();
            if let Ok(rd) = std::fs::read_dir(&d) {
                for e in rd.flatten() {
                    if let Ok(t) = std::fs::read_to_string(e.path()) {
                        v.push(t);
                    }
                }
            }
            v
        });
    let mut unread = Vec::new();
    for (name, (layer, at)) in manifest() {
        let ok = match layer.as_str() {
            "host" => match &host_dir {
                Some(h) => reads(h, "", &name),
                None => true, // the host layer's checkout is not here: nothing to check against
            },
            "engine" => reads(&sources, "", &name),
            _ => reads(&sources, &patched, &name),
        };
        if !ok {
            unread.push(format!("{name} ({layer}: {at})"));
        }
    }
    assert!(
        unread.is_empty(),
        "switches the app sends and the engine at {} does not read: {unread:?}",
        tree.display()
    );
}

/// The checker itself: a switch no source or patch mentions is reported, one a source or a patch's added line names is not.
#[test]
fn the_reader_check_fails_on_an_unread_switch() {
    let dir = std::env::temp_dir().join(format!("hcflags-engine-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("dm/gfx/tests")).unwrap();
    std::fs::create_dir_all(dir.join("patches")).unwrap();
    std::fs::write(
        dir.join("dm/gfx/a.m"),
        "if (getenv(\"DM_READ_BY_SOURCE\")) {}\n",
    )
    .unwrap();
    // a test file reads it, which is not the engine reading it
    std::fs::write(
        dir.join("dm/gfx/tests/t_a.m"),
        "setenv(\"DM_ONLY_IN_A_TEST\", \"1\", 1);\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("patches/0001-x.patch"),
        "+++ b/dm/gfx/b.m\n+  getenv(\"DM_READ_BY_PATCH\");\n-  getenv(\"DM_REMOVED_BY_PATCH\");\n+++ b/dm/gfx/tests/t_b.m\n+  setenv(\"DM_ONLY_IN_A_PATCHED_TEST\", \"1\", 1);\n",
    )
    .unwrap();
    let sources = engine_sources(&dir);
    let added = patch_added_lines(&dir.join("patches"));
    assert!(reads(&sources, &added, "DM_READ_BY_SOURCE"));
    assert!(reads(&sources, &added, "DM_READ_BY_PATCH"));
    for unread in [
        "DM_ONLY_IN_A_TEST",
        "DM_ONLY_IN_A_PATCHED_TEST",
        "DM_REMOVED_BY_PATCH",
        "DM_NEVER_MENTIONED",
    ] {
        assert!(!reads(&sources, &added, unread), "{unread}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
