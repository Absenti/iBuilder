//! Phase 0 CLI for auditing SPIR-V modules, `.metal` folders, and `DMROMFS1` `b-*.img` archives.
use ibuilder_shader::air_audit::AuditSummary;
use std::path::PathBuf;
use std::process::ExitCode;

fn usage() {
    eprintln!("usage: air_audit [--json] [--top N] <path>...");
    eprintln!("  <path> may be a .spv file, .metal file, DMROMFS1 b-*.img archive, or directory");
}

fn main() -> ExitCode {
    let mut json_out = false;
    let mut top_n: usize = 15;
    let mut inputs: Vec<PathBuf> = Vec::new();

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--json" => json_out = true,
            "--top" => {
                let Some(val) = args.next() else {
                    eprintln!("air_audit: --top requires a number");
                    usage();
                    return ExitCode::from(2);
                };
                match val.parse::<usize>() {
                    Ok(n) if n > 0 => top_n = n,
                    _ => {
                        eprintln!("air_audit: invalid --top value '{val}'");
                        return ExitCode::from(2);
                    }
                }
            }
            "-h" | "--help" => {
                usage();
                return ExitCode::SUCCESS;
            }
            _ if arg.starts_with('-') => {
                eprintln!("air_audit: unknown option '{arg}'");
                usage();
                return ExitCode::from(2);
            }
            _ => inputs.push(PathBuf::from(arg)),
        }
    }

    if inputs.is_empty() {
        usage();
        return ExitCode::from(2);
    }

    let mut summary = AuditSummary::default();
    for path in &inputs {
        if !path.exists() {
            eprintln!("air_audit: path not found: {}", path.display());
            return ExitCode::from(2);
        }
        summary.scan_path(path);
    }

    if json_out {
        match serde_json::to_string_pretty(&summary.to_json(top_n)) {
            Ok(text) => println!("{text}"),
            Err(e) => {
                eprintln!("air_audit: json serialization failed: {e}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        print!("{}", summary.format_markdown(top_n));
    }

    ExitCode::SUCCESS
}
