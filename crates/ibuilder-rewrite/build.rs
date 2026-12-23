use std::path::{Path, PathBuf};

fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            sources(&p, out);
        } else if p
            .extension()
            .is_some_and(|x| ["rs", "c", "h"].iter().any(|k| x == *k))
        {
            out.push(p);
        }
    }
}

/// FNV-1a of every source of the rewriter (`code_version`): a cached rewrite of another version is made again.
fn code_version() -> String {
    let mut files = Vec::new();
    for d in ["src", "c"] {
        println!("cargo:rerun-if-changed={d}");
        sources(Path::new(d), &mut files);
    }
    files.sort();
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for f in files {
        let name = f.to_string_lossy().replace('\\', "/");
        for b in name.bytes().chain([0]).chain(std::fs::read(&f).unwrap()) {
            h = (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    format!("{h:016x}")
}

fn main() {
    println!("cargo:rustc-env=IBUILDER_REWRITE_CODE={}", code_version());
    println!("cargo:rerun-if-changed=c/arm32_xlate_lib.c");
    println!("cargo:rerun-if-changed=c/tools/arm32_xlate.c");
    println!("cargo:rerun-if-changed=c/host/arm32.h");

    cc::Build::new()
        .file("c/arm32_xlate_lib.c")
        .include("c/host")
        .flag("-O2")
        .flag("-fvisibility=hidden")
        .flag("-Wno-unused-function")
        .warnings(false)
        .compile("ibuilder_arm32_xlate");
}
