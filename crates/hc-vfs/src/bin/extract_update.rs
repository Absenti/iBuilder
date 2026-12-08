//! `extract-with-update <base> <update> <prod.keys> <out_dir>`: a base programme and its update
//! into the `extract/` layout, with the RomFS **merged** through the update's `PatchInfo.indirect`
//! tree.  Pass the same path twice when one SuperXCI holds both NCAs.
//!
//! ```text
//! cargo run -p hc-vfs --release --bin extract_with_update -- game.xci game.xci prod.keys /tmp/ex_game_v22
//! ```
//!
//! Both proofs are on: the merged RomFS's IVFC chain against the update's master hash, and the
//! **update's** ExeFS `HierarchicalSha256` chain against its fs-header.
//!
//! Options after the four paths:
//! * `--title <id>`: the application of a container that holds several (a collection's SuperNSP),
//!   merged with its own update (`extract::Options::title`);
//! * `--no-romfs`: the IVFC proof still reads the whole merged section, but `RomFS.img` is not
//!   written (a 10 GB image proven without 10 GB of disk).
//!
//! Exit code 0 when the extraction completed, 1 with the reason otherwise.
use std::path::{Path, PathBuf};

use hc_vfs::extract::{self, Options};

fn main() {
    let mut args = std::env::args().skip(1);
    let (Some(base), Some(update), Some(keys_path), Some(out)) =
        (args.next(), args.next(), args.next(), args.next())
    else {
        eprintln!(
            "usage: extract-with-update <base> <update> <prod.keys> <out_dir> [--title <id>] [--no-romfs]"
        );
        std::process::exit(2);
    };
    let mut title = None;
    let mut no_romfs = false;
    while let Some(a) = args.next() {
        match a.as_str() {
            "--title" => {
                title = args
                    .next()
                    .and_then(|t| u64::from_str_radix(t.trim_start_matches("0x"), 16).ok());
                if title.is_none() {
                    eprintln!("extract-with-update: --title needs a title id in hex");
                    std::process::exit(2);
                }
            }
            "--no-romfs" => no_romfs = true,
            other => {
                eprintln!("extract-with-update: unknown argument {other}");
                std::process::exit(2);
            }
        }
    }
    if let Err(e) = run(
        Path::new(&base),
        Path::new(&update),
        Path::new(&keys_path),
        PathBuf::from(out),
        title,
        no_romfs,
    ) {
        eprintln!("extract-with-update: {e}");
        std::process::exit(1);
    }
}

fn run(
    base: &Path,
    update: &Path,
    keys_path: &Path,
    out: PathBuf,
    title: Option<u64>,
    no_romfs: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let keys = hc_keys::Keys::parse(&std::fs::read_to_string(keys_path)?)?;
    let say = |line: &str| println!("{line}");
    let opts = Options::with_say(&say)
        .with_ivfc_verification()
        .with_exefs_verification()
        .for_title(title);
    let opts = if no_romfs { opts.without_romfs() } else { opts };
    let started = std::time::Instant::now();
    let report = extract::extract_with_update_with(base, update, &keys, &out, &opts)?;

    println!(
        "\nextract-with-update: {} en {:.3} s — titre {:016X} (version {}), mise à jour {}",
        report.kind,
        started.elapsed().as_secs_f64(),
        report.title_id,
        report
            .version
            .map(|v| format!("{}.{}.{}", v >> 16, (v >> 8) & 0xFF, v & 0xFF))
            .unwrap_or_else(|| "inconnue".into()),
        report.program
    );
    if let Some(m) = &report.merge {
        println!(
            "  fusion   : {} + {}\n             {} plages, {} octets depuis la base, {} depuis la mise à jour, image de {} octets",
            m.base, m.update, m.entries, m.from_base, m.from_update, m.len
        );
    }
    println!(
        "  ExeFS    : {} modules, {} octets",
        report.exefs.len(),
        report.exefs.iter().map(|w| w.bytes).sum::<u64>()
    );
    if let Some(h) = &report.exefs_hash {
        println!(
            "  ExeFS sha: HierarchicalSha256, {} blocs de 0x{:x}, données 0x{:x}+0x{:x}, master {} — {}",
            h.blocks,
            h.block_size,
            h.data.offset,
            h.data.size,
            h.master
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>(),
            if h.master_ok {
                "vérifié"
            } else {
                "INCORRECT"
            }
        );
    }
    if let Some(w) = &report.romfs {
        println!("  RomFS.img: {} octets", w.bytes);
    }
    if let Some(ivfc) = &report.ivfc {
        println!(
            "  IVFC     : {} niveaux, {} blocs, master {} — {}",
            ivfc.levels,
            ivfc.blocks,
            ivfc.master
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>(),
            if ivfc.master_ok {
                "vérifié"
            } else {
                "INCORRECT"
            }
        );
    }
    println!(
        "  control  : nacp {}, icône {}",
        report
            .control_nacp
            .map(|n| n.to_string())
            .unwrap_or_else(|| "absent".into()),
        report
            .icon
            .map(|n| n.to_string())
            .unwrap_or_else(|| "absente".into())
    );
    println!("  sortie   : {}", out.display());
    Ok(())
}
