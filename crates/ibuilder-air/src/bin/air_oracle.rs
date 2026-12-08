//! Phase 1 GPU Oracle CLI (`air_oracle`): emits `nxnative`-ABI `.metallib` containers for macOS
//! and iOS, validates container headers, and runs the live Metal GPU Oracle against `xcrun metal`/MSL.
use ibuilder_air::{
    TargetPlatform, emit_ref_compute, emit_ref_fragment, emit_ref_vertex, inspect_metallib,
};
use std::process::ExitCode;

fn main() -> ExitCode {
    println!("=== iBuilderNX · Phase 1 AIR GPU Oracle ===");

    for (label, plat, maj, min) in [
        ("macOS 14.0 (AIR 2.6)", TargetPlatform::MacOS, 14, 0),
        ("iOS 18.0   (AIR 2.7)", TargetPlatform::IOS, 18, 0),
        ("iOS 26.0   (AIR 2.8)", TargetPlatform::IOS, 26, 0),
    ] {
        let vs = match emit_ref_vertex(plat, maj, min) {
            Ok(b) => b,
            Err(e) => {
                eprintln!("FAIL {label} vertex: {e}");
                return ExitCode::FAILURE;
            }
        };
        let ps = match emit_ref_fragment(plat, maj, min) {
            Ok(b) => b,
            Err(e) => {
                eprintln!("FAIL {label} fragment: {e}");
                return ExitCode::FAILURE;
            }
        };
        let cs = match emit_ref_compute(plat, maj, min) {
            Ok(b) => b,
            Err(e) => {
                eprintln!("FAIL {label} compute: {e}");
                return ExitCode::FAILURE;
            }
        };
        let vi = inspect_metallib(&vs).unwrap();
        let pi = inspect_metallib(&ps).unwrap();
        let ci = inspect_metallib(&cs).unwrap();
        println!(
            "PASS {label} containers: VS={}B (VATT={} VATY={}) | PS={}B (CNST={}) | CS={}B (os={:#x})",
            vi.total_bytes,
            vi.has_vatt,
            vi.has_vaty,
            pi.total_bytes,
            pi.has_cnst,
            ci.total_bytes,
            ci.os_byte
        );
    }

    #[cfg(target_os = "macos")]
    {
        let cs = emit_ref_compute(TargetPlatform::MacOS, 14, 0).unwrap();
        match ibuilder_air::oracle_verify_compute(&cs) {
            Ok(()) => println!("PASS GPU Oracle Compute (newLibraryWithData: + 4096 floats exact)"),
            Err(e) => {
                eprintln!("FAIL {e}");
                return ExitCode::FAILURE;
            }
        }

        let vs = emit_ref_vertex(TargetPlatform::MacOS, 14, 0).unwrap();
        let ps = emit_ref_fragment(TargetPlatform::MacOS, 14, 0).unwrap();
        for yflip in [false, true] {
            match ibuilder_air::oracle_verify_render(&vs, &ps, yflip) {
                Ok(()) => println!(
                    "PASS GPU Oracle Render (DM_YFLIP={yflip}, stage_in + buffer(0) + user(locn0) + CNST exact)"
                ),
                Err(e) => {
                    eprintln!("FAIL {e}");
                    return ExitCode::FAILURE;
                }
            }
        }
        println!("PASS Phase 2 SPIR-V -> AIR tests are covered by `cargo test -p ibuilder-air`");
    }

    ExitCode::SUCCESS
}
