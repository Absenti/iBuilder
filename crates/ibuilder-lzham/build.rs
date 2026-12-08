use std::path::PathBuf;

fn main() {
    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let vendor = manifest_dir.join("vendor");
    let include = vendor.join("include");
    let decomp = vendor.join("lzhamdecomp");

    let mut cpps: Vec<PathBuf> = std::fs::read_dir(&decomp)
        .expect("read vendor/lzhamdecomp")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "cpp"))
        .collect();
    cpps.sort();
    cpps.push(vendor.join("lzham_api.cpp"));

    println!("cargo:rerun-if-changed=vendor/lzham_api.cpp");
    for p in &cpps {
        println!("cargo:rerun-if-changed={}", p.display());
    }

    cc::Build::new()
        .cpp(true)
        .opt_level(2)
        .flag("-fno-strict-aliasing")
        .flag("-fno-exceptions")
        .flag("-fno-rtti")
        .define("NDEBUG", None)
        .warnings(false)
        .include(&include)
        .include(&decomp)
        .files(&cpps)
        .compile("ibuilder_lzham_decomp");
}
