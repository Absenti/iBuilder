//! The kept translation cache's bound (`shader_cache_keep=1`): `prune_lru` removes the least recently used files first, both levels of the chain's folder, never a file being written.
use ibuilder_pipeline::shaderpack::{
    cache_keep, prune_lru, set_cache_keep, set_tool_memo, tool_memo,
};
use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime};

fn put(dir: &Path, name: &str, bytes: usize, age_s: u64) {
    fs::create_dir_all(dir).unwrap();
    let p = dir.join(name);
    fs::write(&p, vec![7u8; bytes]).unwrap();
    fs::OpenOptions::new()
        .write(true)
        .open(&p)
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(age_s))
        .unwrap();
}

fn names(root: &Path) -> Vec<String> {
    let mut v = Vec::new();
    fn walk(d: &Path, v: &mut Vec<String>) {
        for e in fs::read_dir(d).unwrap().flatten() {
            if e.file_type().unwrap().is_dir() {
                walk(&e.path(), v);
            } else {
                v.push(e.file_name().to_string_lossy().into_owned());
            }
        }
    }
    walk(root, &mut v);
    v.sort();
    v
}

#[test]
fn the_least_recently_used_files_go_first_across_both_levels() {
    let root = std::env::temp_dir().join(format!("ibp-prune-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    // an entry, a memo entry and a half-written one, of different ages (seconds ago): the limit is on what they take on the drive (a 4 KiB block each at least)
    put(&root.join("ab"), "e-old", 10_000, 5000);
    put(&root.join("t").join("cd"), "m-older", 10_000, 9000);
    put(&root.join("ab"), "e-new", 10_000, 10);
    put(&root.join("t").join("cd"), "m-new", 10_000, 20);
    put(&root.join("ef"), "e.tmp-1-ThreadId1", 10_000, 99_999);
    let all = ibuilder_pipeline::shaderpack::prune_lru(&root, u64::MAX);
    assert_eq!(
        (all.files, all.removed_files),
        (4, 0),
        "the temporary file is not counted, nothing goes under the limit"
    );
    let one = all.bytes / 4;
    // room for two: the two oldest go, whatever level they are on
    let st = prune_lru(&root, one * 2);
    assert_eq!(st.removed_files, 2);
    assert_eq!(names(&root), vec!["e-new", "e.tmp-1-ThreadId1", "m-new"]);
    // a limit of zero empties it (the file being written stays)
    let st = prune_lru(&root, 0);
    assert_eq!(st.removed_files, 2);
    assert_eq!(names(&root), vec!["e.tmp-1-ThreadId1"]);
    // the single-file cache is not an entry, nor is the list of what the app took from the NAS into it: without it every delta is downloaded again
    let single = ["cas-c.applied-deltas.txt", "cas-c.idx", "cas-c.pack"];
    for name in single {
        put(&root, name, 10_000, 99_999);
    }
    assert_eq!(prune_lru(&root, 0).removed_files, 0);
    assert_eq!(names(&root)[..3], single);
    // an absent folder is nothing
    assert_eq!(prune_lru(&root.join("nope"), 0), Default::default());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn the_two_switches_are_process_wide_cells_that_default_off() {
    // one test touches them (the cells are the process's)
    set_cache_keep(true);
    set_tool_memo(true);
    assert!(cache_keep() && tool_memo());
    set_cache_keep(false);
    set_tool_memo(false);
    assert!(!cache_keep() && !tool_memo());
}
