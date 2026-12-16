use std::path::PathBuf;

fn main() {
    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let vendor = manifest_dir.join("vendor");
    let entropy = vendor.join("entropy");
    // the decoder, and the encoder the tests round-trip through (the linker only keeps what the crate calls: the
    // app pulls the decoder alone)
    let files = [
        vendor.join("lz5_decompress.c"),
        vendor.join("lz5_compress.c"),
        entropy.join("entropy_common.c"),
        entropy.join("fse_decompress.c"),
        entropy.join("huf_decompress.c"),
        entropy.join("fse_compress.c"),
        entropy.join("huf_compress.c"),
    ];
    println!("cargo:rerun-if-changed=vendor");
    cc::Build::new()
        .opt_level(2)
        .define("NDEBUG", None)
        .warnings(false)
        // FSE_* / HUF_* renamed: libzstd (linked in the same binary) exports the same names with other signatures
        .flag("-include")
        .flag(vendor.join("ibuilder_lz5_prefix.h").to_str().unwrap())
        .include(&vendor)
        .files(&files)
        .compile("ibuilder_lz5");
}
