fn main() {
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
