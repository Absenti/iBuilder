//! The per-game patches of the engine against what the Rust rewriter can rewrite (FR1 of docs/CONFORMITY-AUDIT.md): an engine update must not silently leave the rewriter stale.
//!
//! * `every_code_valued_registration_of_the_tables_is_ported`: always runs, needs nothing from the engine. `tables.rs` lists every FRAME_STEP / STUBS build ID and every
//!   MATCH_FRAME_STEP / MATCH_STUBS rule of the engine's patch files it was generated from; each needs a ported stub function (`stubs_games`) verified against the patch file's
//!   current code digest. Regenerating `tables.rs` from a newer engine without redoing the port fails here, listing the game, the build or rule and the digests.
//! * `the_engine_tree_registers_nothing_the_rewriter_cannot_rewrite`: with the engine's `dm` folder (`IBUILDER_ENGINE_DM`, else the shipped engine tree if this machine has it) runs
//!   `scripts/check-patch-coverage.sh`: `tables.rs` is what the engine's patch files generate, and every registration of the engine is covered. Skips (loudly, `ibuilder_testkit::skip`)
//!   without the engine tree or without Python.

use ibuilder_rewrite::{stubs_games, tables};
use std::path::{Path, PathBuf};
use std::process::Command;

#[test]
fn every_code_valued_registration_of_the_tables_is_ported() {
    let rows = stubs_games::coverage_rows();
    let covered = |kind: &str, profile: &str, key: &str| {
        rows.iter()
            .any(|r| r[0] == kind && r[1] == profile && r[2] == key)
    };
    let digest_of = |profile: &str| {
        tables::CODE_DIGESTS
            .iter()
            .find(|(p, _, _)| *p == profile)
            .map(|(_, _, d)| *d)
            .unwrap_or("?")
    };
    let game_of = |profile: &str| {
        tables::CODE_DIGESTS
            .iter()
            .find(|(p, _, _)| *p == profile)
            .map(|(_, g, _)| g.to_string())
            .unwrap_or_else(|| profile.to_string())
    };
    let mut missing: Vec<String> = Vec::new();
    for (kind, list) in [("FRAME_STEP", tables::FRAME_STEP), ("STUBS", tables::STUBS)] {
        for (build, profile) in list {
            if !covered(kind, profile, build) {
                missing.push(format!(
                    "{kind} of build {build}: {} ({profile}, patch file code digest {})",
                    game_of(profile),
                    digest_of(profile)
                ));
            }
        }
    }
    for (kind, list) in [
        ("MATCH_FRAME_STEP", tables::MATCH_FRAME_STEP),
        ("MATCH_STUBS", tables::MATCH_STUBS),
    ] {
        for (profile, module, rules) in list {
            for (i, r) in rules.iter().enumerate() {
                if !covered(kind, profile, &format!("{module}#{i}:{}", r.name)) {
                    missing.push(format!(
                        "{kind} rule {:?} of {module}: {} ({profile}, patch file code digest {})",
                        r.name,
                        game_of(profile),
                        digest_of(profile)
                    ));
                }
            }
        }
    }
    assert!(
        missing.is_empty(),
        "the rewriter cannot rewrite these (not ported, or the port was verified against older code than the tables' patch file: redo it with tools/stubtest.py, then put the new digest in its GamePort):\n  {}",
        missing.join("\n  ")
    );
    // and the other way: a port whose game the tables do not know is dead code
    for g in stubs_games::PORTS {
        assert!(
            tables::CODE_DIGESTS.iter().any(|(p, _, _)| *p == g.profile),
            "{} has a port but the tables list no code-valued patch for it",
            g.profile
        );
    }
}

/// a MATCH_CUTS function with a `check` (nso_match: `check(module, start)` before its cuts) needs the check ported, verified against the code the tables digest
#[test]
fn every_check_of_the_match_cuts_is_ported() {
    let rules = tables::SDK_MATCH_CUTS
        .iter()
        .map(|(m, r)| (format!("sdk_patches.py {m}"), *r))
        .chain(
            tables::PROFILE_MATCH_CUTS
                .iter()
                .flat_map(|(p, mods)| mods.iter().map(move |(m, r)| (format!("{p} {m}"), *r))),
        );
    let mut missing: Vec<String> = Vec::new();
    for (who, rules) in rules {
        for r in rules {
            for f in r.functions {
                if let Some((name, digest)) = f.check
                    && !ibuilder_rewrite::matching::CHECKS
                        .iter()
                        .any(|(n, d, _)| *n == name && *d == digest)
                {
                    missing.push(format!("{who}: {:?}: check {name} ({digest})", r.name));
                }
            }
            if let Some(dyn_rule) = r.dynamic {
                match dyn_rule {
                    ibuilder_rewrite::patches::DynamicRule::Anchored {
                        find: (name, digest),
                        ..
                    } => {
                        if !ibuilder_rewrite::matching::CUT_FINDERS
                            .iter()
                            .any(|(n, d, _)| *n == name && *d == digest)
                        {
                            missing.push(format!("{who}: {:?}: find {name} ({digest})", r.name));
                        }
                    }
                    ibuilder_rewrite::patches::DynamicRule::Located {
                        locate: (name, digest),
                    } => {
                        if !ibuilder_rewrite::matching::CUT_LOCATORS
                            .iter()
                            .any(|(n, d, _)| *n == name && *d == digest)
                        {
                            missing.push(format!("{who}: {:?}: locate {name} ({digest})", r.name));
                        }
                    }
                }
            }
        }
    }
    assert!(
        missing.is_empty(),
        "these MATCH_CUTS checks are not ported, or the port is older than the patch file's check (port it to matching::CHECKS with the new digest):\n  {}",
        missing.join("\n  ")
    );
}

/// The engine tree to compare with: IBUILDER_ENGINE_DM, else the shipped engine `src/tables.rs` is generated from:
/// the patched next tree (`<repo>/target/host-work-next/engine/dm`: base-next plus engine-patches-next, which adds
/// patch files such as 0600's Storm 4 EU profile), else the unpatched `<repo>/target/engine-sync/base-next/dm`
fn engine_dm() -> Option<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let dm = match ibuilder_testkit::local_env("IBUILDER_ENGINE_DM") {
        Some(d) => PathBuf::from(d),
        None => [
            root.join("target/host-work-next/engine/dm"),
            root.join("target/engine-sync/base-next/dm"),
        ]
        .into_iter()
        .find(|d| d.join("tools/patch_nso.py").is_file())
        .unwrap_or_else(|| root.join("target/engine-sync/base-next/dm")),
    };
    (dm.join("tools/patch_nso.py").is_file() && dm.join("games").is_dir()).then_some(dm)
}

#[test]
fn the_engine_tree_registers_nothing_the_rewriter_cannot_rewrite() {
    let Some(dm) = engine_dm() else {
        ibuilder_testkit::skip(
            "no engine tree on this machine (<repo>/target/engine-sync/base-next/dm, or set IBUILDER_ENGINE_DM=<engine>/dm): the engine's patch files were not compared with the rewriter's tables and ports",
        );
        return;
    };
    let python = std::env::var("IBUILDER_PYTHON").unwrap_or_else(|_| "python3".to_string());
    if Command::new(&python).arg("--version").output().is_err() {
        ibuilder_testkit::skip(&format!(
            "{python} is not available: the engine's patch files cannot be read"
        ));
        return;
    }
    let script =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/check-patch-coverage.sh");
    let out = Command::new(&script)
        .arg(&dm)
        .env("IBR_BIN", env!("CARGO_BIN_EXE_ibuilder-rewrite"))
        .env("IBUILDER_PYTHON", &python)
        .output()
        .unwrap_or_else(|e| panic!("{}: {e}", script.display()));
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "scripts/check-patch-coverage.sh failed against {}:\n{text}{}",
        dm.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    eprintln!("{}", text.trim());
}

/// Tears of the Kingdom Switch 2 Edition takes the ScreenPicker fix of the original edition, and nothing else of it
#[test]
fn totk_switch_2_edition_has_the_screen_pick_fix_and_no_frame_step() {
    use ibuilder_rewrite::patches::{match_frame_step_rules, match_stub_rules};
    const S1: &str = "0100F2C0115B6000";
    const S2: &str = "0400F2C0115B6001";
    let names =
        |p: &str| -> Vec<&str> { match_stub_rules(p, "main").iter().map(|r| r.name).collect() };
    assert_eq!(names(S2), ["screen-pick model finalization lifetime"]);
    assert_eq!(names(S2), names(S1));
    assert!(
        stubs_games::match_rules(S2, "main", true).is_some(),
        "ported"
    );
    assert!(match_frame_step_rules(S2, "main").is_empty());
    assert!(stubs_games::match_rules(S2, "main", false).is_none());
    let with_it: Vec<&str> = tables::MATCH_STUBS
        .iter()
        .filter(|(_, _, r)| r.iter().any(|r| r.name == names(S1)[0]))
        .map(|(p, _, _)| *p)
        .collect();
    assert_eq!(with_it, [S1, S2], "no other game");
}
