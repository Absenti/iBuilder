//! Every test of the workspace is in a program `cargo test` builds. Some crates list their tests by hand (`autotests = false` and `tests/all.rs`), programs without a test
//! are not built as tests (`test = false`) and libraries without an example run no doctest (`doctest = false`): a test, a file or an example added later would then be
//! left out without a word. This reads the manifests and the sources and names what would not run.

use std::fs;
use std::path::{Path, PathBuf};

fn crates() -> Vec<PathBuf> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut v: Vec<PathBuf> = fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.join("Cargo.toml").is_file())
        .collect();
    v.sort();
    assert!(v.len() > 20, "found only {} crates", v.len());
    v
}

fn read(p: &Path) -> String {
    fs::read_to_string(p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() {
            rust_files(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

/// The `[[kind]]` tables of a manifest: each one's lines.
fn tables(manifest: &str, kind: &str) -> Vec<String> {
    let head = format!("[[{kind}]]");
    let mut out: Vec<String> = Vec::new();
    let mut inside = false;
    for l in manifest.lines() {
        if l.starts_with('[') {
            inside = l.starts_with(&head);
            if inside {
                out.push(String::new());
            }
        } else if inside {
            let t = out.last_mut().unwrap();
            t.push_str(l);
            t.push('\n');
        }
    }
    out
}

fn has_test(source: &str) -> bool {
    source
        .lines()
        .any(|l| l.trim_start().starts_with("#[test]"))
}

/// Whether the documentation of `source` holds an example rustdoc would run: a fence with no language, or with Rust's.
fn has_example(source: &str) -> bool {
    let mut open = false;
    for l in source.lines() {
        let l = l.trim_start();
        let Some(doc) = l.strip_prefix("///").or_else(|| l.strip_prefix("//!")) else {
            open = false;
            continue;
        };
        let Some(lang) = doc.trim().strip_prefix("```") else {
            continue;
        };
        if open {
            open = false;
            continue;
        }
        open = true;
        let not_run = [
            "text", "ignore", "sh", "c", "tsv", "toml", "json", "msl", "metal",
        ];
        if !lang.split(',').any(|w| not_run.contains(&w.trim())) {
            return true;
        }
    }
    false
}

#[test]
fn every_test_file_is_in_a_program() {
    let mut lost = Vec::new();
    let mut by_hand = 0;
    for c in crates() {
        let manifest = read(&c.join("Cargo.toml"));
        if !manifest.lines().any(|l| l.starts_with("autotests = false")) {
            continue;
        }
        by_hand += 1;
        let all = read(&c.join("tests/all.rs"));
        let own = tables(&manifest, "test").concat();
        for e in fs::read_dir(c.join("tests")).unwrap().flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let Some(stem) = name.strip_suffix(".rs").filter(|s| *s != "all") else {
                continue;
            };
            let grouped = all.lines().any(|l| l == format!("mod {stem};"));
            if !grouped && !own.contains(&format!("path = \"tests/{name}\"")) {
                lost.push(format!("{}/tests/{name}", c.display()));
            }
        }
    }
    assert!(by_hand > 0, "no crate lists its tests by hand any more");
    assert!(
        lost.is_empty(),
        "never compiled: add them to tests/all.rs, or as a [[test]] of their own:\n{}",
        lost.join("\n")
    );
}

/// What the files of one `tests/all.rs` may not do: they run at the same time in one process (a build of `tool_memo.rs` stopped on the request of `stop_build.rs`).
#[test]
fn a_grouped_file_changes_nothing_the_process_shares() {
    let shared = [
        "stop::request(",
        "diag::start(",
        "env::set_var(",
        "env::remove_var(",
        "env::set_current_dir(",
    ];
    let mut bad = Vec::new();
    for c in crates() {
        let Ok(all) = fs::read_to_string(c.join("tests/all.rs")) else {
            continue;
        };
        for m in all.lines().filter_map(|l| l.strip_prefix("mod ")) {
            let f = c.join("tests").join(m.replace(';', ".rs"));
            let source = read(&f);
            bad.extend(
                shared
                    .iter()
                    .filter(|s| source.contains(**s))
                    .map(|s| format!("{}: {s}..)", f.display())),
            );
        }
    }
    assert!(
        bad.is_empty(),
        "give these files a [[test]] of their own:\n{}",
        bad.join("\n")
    );
}

#[test]
fn a_program_left_out_of_the_tests_has_none() {
    let mut lost = Vec::new();
    for c in crates() {
        for t in tables(&read(&c.join("Cargo.toml")), "bin") {
            if !t.lines().any(|l| l.starts_with("test = false")) {
                continue;
            }
            let path = t
                .lines()
                .find_map(|l| l.strip_prefix("path = \"")?.strip_suffix('"'))
                .unwrap_or_else(|| panic!("{}: a [[bin]] without a path", c.display()));
            if has_test(&read(&c.join(path))) {
                lost.push(format!("{}/{path}", c.display()));
            }
        }
    }
    assert!(
        lost.is_empty(),
        "these programs have tests: remove `test = false`:\n{}",
        lost.join("\n")
    );
}

#[test]
fn a_library_without_doctests_has_no_example() {
    let mut lost = Vec::new();
    for c in crates() {
        let manifest = read(&c.join("Cargo.toml"));
        if !manifest.lines().any(|l| l.starts_with("doctest = false")) {
            continue;
        }
        let mut files = Vec::new();
        rust_files(&c.join("src"), &mut files);
        files.retain(|f| !f.starts_with(c.join("src/bin")));
        lost.extend(
            files
                .iter()
                .filter(|f| has_example(&read(f)))
                .map(|f| f.display().to_string()),
        );
    }
    assert!(
        lost.is_empty(),
        "these files have an example: remove `doctest = false`, or mark the fence `text`:\n{}",
        lost.join("\n")
    );
}

#[test]
fn the_readers_see_what_they_look_for() {
    let m = "[package]\n[[test]] # why\nname = \"a\"\npath = \"tests/a.rs\"\n\n[[bin]]\nname = \"b\"\ntest = false\n[lib]\n";
    assert_eq!(
        tables(m, "test"),
        ["name = \"a\"\npath = \"tests/a.rs\"\n\n"]
    );
    assert_eq!(tables(m, "bin"), ["name = \"b\"\ntest = false\n"]);
    assert!(has_test("mod t {\n    #[test]\n    fn x() {}\n}") && !has_test("// #[test]"));
    assert!(has_example("/// ```\n/// f();\n/// ```\n"));
    assert!(has_example("//! ```rust\n//! f();\n//! ```\n"));
    assert!(!has_example("/// ```text\n/// f\n/// ```\nfn f() {}\n"));
    assert!(!has_example("let s = \"```\";\n"));
}
