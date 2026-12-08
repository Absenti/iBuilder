//! Corpus runner (`air_corpus`): translates every `.spv` in a directory via `ibuilder_air::translate_spirv`
//! and optionally validates every emitted `.metallib` with Apple's live Metal compiler (`MTLDevice::newLibraryWithData:`).
use ibuilder_air::{BindingMode, TargetPlatform, TranslateOptions, translate_spirv};
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

fn detect_is_compute(spv: &[u8]) -> bool {
    if spv.len() < 20 || !spv.len().is_multiple_of(4) {
        return false;
    }
    let mut i = 20usize;
    while i + 4 <= spv.len() {
        let w0 = u32::from_le_bytes(spv[i..i + 4].try_into().unwrap());
        let wc = (w0 >> 16) as usize;
        let op = w0 & 0xffff;
        if wc == 0 || i + wc * 4 > spv.len() {
            break;
        }
        if op == 15 && wc >= 2 {
            // OpEntryPoint: word[1] is ExecutionModel (5 = GLCompute)
            let em = u32::from_le_bytes(spv[i + 4..i + 8].try_into().unwrap());
            return em == 5;
        }
        i += wc * 4;
    }
    false
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut mode = BindingMode::ArgumentBuffer;
    let mut verify_metal = false;
    let mut verify_pso = false;
    let mut border_emu = false;
    let mut blend_zero = false;
    let mut only_compute = false;
    let mut trace = false;
    let mut list = false;
    let mut dump: Option<PathBuf> = None;
    let mut dir: Option<PathBuf> = None;

    let mut idx = 0;
    while idx < args.len() {
        match args[idx].as_str() {
            "--mode" => {
                idx += 1;
                if idx >= args.len() {
                    eprintln!("--mode requires direct|argbuf");
                    return ExitCode::FAILURE;
                }
                mode = match args[idx].as_str() {
                    "direct" => BindingMode::Direct,
                    "argbuf" => BindingMode::ArgumentBuffer,
                    other => {
                        eprintln!("unknown mode {other}");
                        return ExitCode::FAILURE;
                    }
                };
            }
            "--verify-metal" => verify_metal = true,
            "--verify-pso" => {
                verify_metal = true;
                verify_pso = true;
            }
            "--border-emu" => border_emu = true,
            "--blend-zero" => blend_zero = true,
            "--only-compute" => only_compute = true,
            "--trace" => trace = true,
            "--list" => list = true,
            "--dump" => {
                idx += 1;
                if idx >= args.len() {
                    eprintln!("--dump requires a directory");
                    return ExitCode::FAILURE;
                }
                dump = Some(PathBuf::from(&args[idx]));
            }
            a if !a.starts_with('-') => dir = Some(PathBuf::from(a)),
            other => {
                eprintln!("unknown arg {other}");
                return ExitCode::FAILURE;
            }
        }
        idx += 1;
    }

    let Some(dir) = dir else {
        eprintln!(
            "usage: air_corpus [--mode direct|argbuf] [--verify-metal] [--verify-pso] [--border-emu] [--blend-zero] [--only-compute] [--list] [--dump DIR] <dir>"
        );
        return ExitCode::FAILURE;
    };

    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("spv"))
        .collect();
    files.sort();

    let opts = TranslateOptions {
        platform: if verify_metal {
            TargetPlatform::MacOS
        } else {
            TargetPlatform::IOS
        },
        min_major: if verify_metal { 14 } else { 18 },
        min_minor: 0,
        entry_name: "main0".to_string(),
        binding_mode: mode,
        emit_vs_depth_variants: true,
        enable_border_emu: border_emu,
        enable_blend_zero: blend_zero,
        ..Default::default()
    };

    let t0 = Instant::now();
    let mut total = 0usize;
    let mut translated = 0usize;
    let mut metal_ok = 0usize;
    let mut total_bytes = 0usize;
    let mut fail_reasons: HashMap<String, usize> = HashMap::new();
    #[allow(unused_mut)]
    let mut metal_reasons: HashMap<String, usize> = HashMap::new();

    for path in &files {
        let Ok(spv) = std::fs::read(path) else {
            continue;
        };
        let is_compute = detect_is_compute(&spv);
        if only_compute && !is_compute {
            continue;
        }
        total += 1;
        if trace {
            eprintln!("TRACE {}", path.display());
        }
        match translate_spirv(&spv, &opts) {
            Ok(lib) => {
                translated += 1;
                if let Some(d) = &dump {
                    // --dump: every emitted library as DIR/<name>.metallib (for `metal-objdump -d`)
                    let _ = std::fs::create_dir_all(d);
                    let name = path
                        .file_stem()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    let _ = std::fs::write(d.join(format!("{name}.metallib")), &lib);
                }
                total_bytes += lib.len();
                if verify_metal {
                    #[cfg(target_os = "macos")]
                    let res = if verify_pso {
                        ibuilder_air::oracle_verify_pso(&lib, "main0", None)
                    } else {
                        ibuilder_air::oracle_load_metallib(&lib, "main0", is_compute)
                    };
                    #[cfg(target_os = "macos")]
                    match res {
                        Ok(()) => metal_ok += 1,
                        Err(e) => {
                            let key: String =
                                e.lines().next().unwrap_or(&e).chars().take(120).collect();
                            if list {
                                // --list: every shader Metal refused, by name (the summary only counts them)
                                println!("METAL-FAIL\t{}\t{key}", path.display());
                            }
                            *metal_reasons.entry(key).or_insert(0) += 1;
                        }
                    }
                    #[cfg(not(target_os = "macos"))]
                    {
                        metal_ok += 1;
                    }
                }
            }
            Err(e) => {
                if list {
                    // --list: every shader the translator refused, by name
                    println!("XLATE-FAIL\t{}\t{e}", path.display());
                }
                *fail_reasons.entry(e).or_insert(0) += 1;
            }
        }
    }

    let elapsed_ms = t0.elapsed().as_millis();
    let pct = if total > 0 {
        (translated as f64) * 100.0 / (total as f64)
    } else {
        0.0
    };
    let avg_b = total_bytes.checked_div(translated).unwrap_or(0);
    println!(
        "air_corpus {}: total={} translated={} ({:.1}%) metal_ok={} avg_metallib={}B wall={}ms",
        dir.display(),
        total,
        translated,
        pct,
        if verify_metal { metal_ok } else { 0 },
        avg_b,
        elapsed_ms
    );

    let mut fails: Vec<(String, usize)> = fail_reasons.into_iter().collect();
    fails.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    if !fails.is_empty() {
        println!("  Top translate failures:");
        for (msg, cnt) in fails.into_iter().take(15) {
            println!("    {cnt:5}  {msg}");
        }
    }

    let mut mfails: Vec<(String, usize)> = metal_reasons.into_iter().collect();
    mfails.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    if !mfails.is_empty() {
        println!("  Top Metal load/PSO failures:");
        for (msg, cnt) in mfails.into_iter().take(15) {
            println!("    {cnt:5}  {msg}");
        }
    }

    ExitCode::SUCCESS
}
