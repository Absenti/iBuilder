//! Build script: a fingerprint of the Rust sources whose behaviour decides the library's bytes -- this crate's `src/*.rs` and `ibuilder-shader`'s `src/**` (the post-rewrite chain,
//! the finish port, the tables) -- exported as `IBSB_SRC_FP`. It is part of every shader's cache digest (`key::CODE_FP`), so a change to any of them can never be served a stale
//! cache entry: the Python got this from hashing its own source text (`dmsh_build.CODE_FP`), and nobody has to remember to bump a version. When the sources are not beside this crate
//! (a vendored copy), the fingerprint is `none` and the crate version alone stands (documented in `key.rs`).
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

/// Sources whose output was compared, file by file, with an earlier app's and is the same: `(theirs, the earlier fingerprint)`. They keep that fingerprint, so what the earlier app
/// translated is served again. An edit gives other sources: the entry then matches nothing, and the cache is keyed apart as always. Add a row only after such a comparison of whole libraries.
///
/// 2026-12-22: each distinct shader finished once (`share.rs`), the shadow-input idioms, the fast-boot list, the space check, the cache's compaction. Asterix's 20,956 shaders (73,875 files)
/// and Pokopia's 27,046 (113,212 files) are identical to those of commit dbe59f2c, every cache entry's facts included.
///
/// 2026-12-23: those sources, and `packcas.rs` putting off a compaction of the cache that failed (C2-C-1.32): when the cache's file is cut back, never what is in an entry.
///
/// 2026-12-23, C2-G-1.11: those sources, and what `struct_dedup` compares: only a build with that option on, which has a word of its own in the digest, runs that code. Asterix's 73,875 files are
/// identical to those of commit fb490115 with the option off, with AIR and without.
///
/// 2026-12-23, 0.2.7: those sources as `cargo fmt` lays them out (two expressions of `rt_build.rs`): the same program.
///
/// 2026-12-24: those sources and `first_sample.rs`, which a game's `shader_first_sample_kill` row alone runs (that row is in the digests of the game that has it). Plants vs. Zombies: Battle for
/// Neighborville's 22,863 shaders (68,945 files) are identical to those of commit e7d95b3a without the row, with AIR and without, and that commit's cache serves every one of them.
///
/// 2026-12-24: those sources and the library's text files stored compressed (`ibuilder-libpack`), which is how the image holds them, not what a shader is. The same game's 68,945 files and its
/// digests are identical to those of the sources before, with AIR and without; with the option on (and AIR), every file reads back the same.
///
/// 2026-12-24, second review: those sources, and what only a minified build runs (its digests now say `minify=2`), a truncated SPIR-V instruction refused instead of read past, the records of a
/// build that keeps no cache compressed when room is short, and the header of a raw record read alone. The same game's 68,945 files are identical, with AIR and without.
const SAME_OUTPUT: &[(&str, &str)] = &[
    ("bc04e4a22eea72e4", "5ba1b5834951a8df"),
    ("26edf11591ad3cee", "5ba1b5834951a8df"),
    ("07e787d4d0e3bd52", "5ba1b5834951a8df"),
    ("053988e2db3e0195", "5ba1b5834951a8df"),
    ("b5bc60a6a9cdadaa", "5ba1b5834951a8df"),
    ("393dda212f357ce1", "5ba1b5834951a8df"),
    ("900e03933ed66bce", "5ba1b5834951a8df"),
];

fn collect(dir: &Path, recurse: bool, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            // src/bin holds command line tools, not what decides an output
            if recurse && p.file_name().map(|n| n != "bin").unwrap_or(true) {
                collect(&p, true, out);
            }
        } else if p.extension().map(|x| x == "rs").unwrap_or(false) {
            out.push(p);
        }
    }
}

fn main() {
    let here = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let own = here.join("src");
    let shader = here.join("..").join("ibuilder-shader").join("src");
    let mut files = Vec::new();
    collect(&own, false, &mut files);
    let have_shader = shader.is_dir();
    if have_shader {
        collect(&shader, true, &mut files);
    }
    files.sort();
    let mut h = Sha256::new();
    for f in &files {
        let rel = f.strip_prefix(&here).unwrap_or(f);
        h.update(rel.to_string_lossy().as_bytes());
        h.update([0u8]);
        if let Ok(b) = std::fs::read(f) {
            h.update((b.len() as u64).to_le_bytes());
            h.update(&b);
        }
    }
    let d = h.finalize();
    let mut hex: String = d.iter().take(8).map(|b| format!("{b:02x}")).collect();
    if let Some((_, earlier)) = SAME_OUTPUT.iter().find(|(now, _)| *now == hex) {
        hex = earlier.to_string();
    }
    println!(
        "cargo:rustc-env=IBSB_SRC_FP={}",
        if have_shader { hex } else { "none".to_string() }
    );
    println!("cargo:rerun-if-changed=src");
    println!("cargo:rerun-if-changed=../ibuilder-shader/src");
}
