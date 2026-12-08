//! `hyperforge-client list|download|verify <host:port> ...`
//!
//! `download` reconnects after a transport failure and resumes from the `.part` (3 attempts by
//! default); the final rename happens only after the SHA-256 from `LIST` matches.

use std::path::PathBuf;
use std::process::ExitCode;

use hc_forge_lan::{Client, ClientOptions, DownloadReport, fetch_resumable, hex};

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("hyperforge-client: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<ExitCode, Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = args.first() else {
        usage();
        return Ok(ExitCode::FAILURE);
    };
    match cmd.as_str() {
        "list" => {
            let addr = args.get(1).ok_or("list needs <host:port>")?;
            let mut client = Client::connect(addr)?;
            println!(
                "server: {} v{}",
                client.server().name,
                client.server().version
            );
            let games = client.list()?;
            println!(
                "{:<20} {:<12} {:>14}  {:<24} SHA-256",
                "TITLE ID", "VERSION", "SIZE", "NAME"
            );
            for g in &games {
                println!(
                    "{:<20} v{:<11} {:>14}  {:<24} {}",
                    g.title_id,
                    g.version,
                    g.size,
                    truncate(&g.name, 24),
                    g.sha256.map(hex).unwrap_or_else(|| "-".into())
                );
            }
            println!("{} game(s)", games.len());
            Ok(ExitCode::SUCCESS)
        }
        "download" => {
            let addr = args
                .get(1)
                .ok_or("download needs <host:port> <title-id> --dest DIR")?;
            let title_id = args.get(2).ok_or("download needs <title-id>")?;
            let mut dest: Option<PathBuf> = None;
            let mut retries = 3u32;
            let mut i = 3;
            while i < args.len() {
                match args[i].as_str() {
                    "--dest" => {
                        i += 1;
                        dest = Some(PathBuf::from(args.get(i).ok_or("--dest needs a path")?));
                    }
                    "--retries" => {
                        i += 1;
                        retries = args.get(i).ok_or("--retries needs a count")?.parse()?;
                    }
                    other => return Err(format!("unknown argument {other:?}").into()),
                }
                i += 1;
            }
            let dest = dest.ok_or("--dest DIR is required")?;
            let report =
                fetch_resumable(addr, title_id, &dest, &ClientOptions::default(), retries)?;
            print_report(&report);
            Ok(ExitCode::SUCCESS)
        }
        "verify" => {
            let addr = args
                .get(1)
                .ok_or("verify needs <host:port> <title-id> <path>")?;
            let title_id = args.get(2).ok_or("verify needs <title-id>")?;
            let path = PathBuf::from(args.get(3).ok_or("verify needs a file path")?);
            let mut client = Client::connect(addr)?;
            let v = client.verify(title_id, &path)?;
            println!("file     : {}", v.path.display());
            println!("size     : {} (catalog {})", v.size, v.expected_size);
            println!(
                "expected : {}",
                v.expected.map(hex).unwrap_or_else(|| "(none)".into())
            );
            println!("actual   : {}", hex(v.actual));
            println!("verdict  : {}", if v.ok { "OK" } else { "MISMATCH" });
            Ok(if v.ok {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            })
        }
        "--help" | "-h" => {
            usage();
            Ok(ExitCode::SUCCESS)
        }
        other => {
            eprintln!("unknown command {other:?}");
            usage();
            Ok(ExitCode::FAILURE)
        }
    }
}

fn print_report(r: &DownloadReport) {
    println!("game       : {}", r.title_id);
    println!("file       : {}", r.path.display());
    println!("size       : {} bytes", r.size);
    println!("resumed at : {} bytes", r.resumed_from);
    println!(
        "fetched    : {} bytes in {} chunk(s), {} attempt(s)",
        r.bytes_fetched, r.chunks, r.attempts
    );
    println!(
        "sha256     : {}",
        r.sha256.map(hex).unwrap_or_else(|| "-".into())
    );
    println!(
        "verdict    : {}",
        if r.already_present {
            "ALREADY PRESENT"
        } else if r.verified {
            "SHA-256 VERIFIED"
        } else {
            "COMPLETE (no hash announced)"
        }
    );
}

fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(n - 1).collect::<String>())
    }
}

fn usage() {
    println!(
        "usage:\n  hyperforge-client list <host:port>\n  hyperforge-client download <host:port> <title-id> --dest DIR [--retries N]\n  hyperforge-client verify <host:port> <title-id> <path>"
    );
}
