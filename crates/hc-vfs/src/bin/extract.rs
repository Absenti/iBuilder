//! `extract <nsp|xci> <prod.keys> <out_dir> [update]`: a container into the `extract/` layout the chain
//! reads — `ExeFS/`, `RomFS.img`, `control.nacp`, `icon.jpg` — by extents, with every step logged.
//! With an update, both are merged (pass the same file twice when it holds the base and its update).
//!
//! ```text
//! cargo run -p hc-vfs --release --bin extract -- game.nsp prod.keys /tmp/ex_game
//! ```
//!
//! The ExeFS section's `HierarchicalSha256` chain is verified against its fs-header's master hash
//! before a module is written (`Options::verify_exefs`); a mismatch is a refusal naming the block.
//!
//! Exit code 0 when the extraction completed, 1 with the reason otherwise.
use std::path::{Path, PathBuf};

use hc_vfs::extract::{self, Options};

fn main() {
    let mut allow_damaged = false;
    let mut extract_html = false;
    let mut positional = Vec::new();
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--allow-damaged" => allow_damaged = true,
            "--extract-html" => extract_html = true,
            _ if arg.starts_with("--") => {
                eprintln!("extract: option inconnue: {arg}");
                eprintln!(
                    "usage: extract [--allow-damaged] [--extract-html] <nsp|xci> <prod.keys> <out_dir> [update]"
                );
                std::process::exit(2);
            }
            _ => positional.push(arg),
        }
    }
    if positional.len() < 3 || positional.len() > 4 {
        eprintln!(
            "usage: extract [--allow-damaged] [--extract-html] <nsp|xci> <prod.keys> <out_dir> [update]"
        );
        std::process::exit(2);
    }
    let container = PathBuf::from(&positional[0]);
    let keys_path = PathBuf::from(&positional[1]);
    let out = PathBuf::from(&positional[2]);
    let update = positional.get(3).map(PathBuf::from);
    if let Err(e) = run(
        &container,
        &keys_path,
        out,
        update,
        allow_damaged,
        extract_html,
    ) {
        eprintln!("extract: {e}");
        std::process::exit(1);
    }
}

fn run(
    container: &Path,
    keys_path: &Path,
    out: PathBuf,
    update: Option<PathBuf>,
    allow_damaged: bool,
    extract_html: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let keys = hc_keys::Keys::parse(&std::fs::read_to_string(keys_path)?)?;
    let say = |line: &str| println!("{line}");
    let mut opts = Options::with_say(&say).with_exefs_verification();
    if allow_damaged {
        opts = opts.allowing_damaged();
    }
    if extract_html {
        opts = opts.with_html();
    }
    let started = std::time::Instant::now();
    let report = match &update {
        Some(update) => extract::extract_with_update_with(container, update, &keys, &out, &opts)?,
        None => extract::extract_to_with(container, &keys, &out, &opts)?,
    };

    println!(
        "\nextract: {} en {:.3} s — titre {:016X} (version {}), programme {}",
        report.kind,
        started.elapsed().as_secs_f64(),
        report.title_id,
        report
            .version
            .map(|v| format!("{}.{}.{}", v >> 16, (v >> 8) & 0xFF, v & 0xFF))
            .unwrap_or_else(|| "inconnue".into()),
        report.program
    );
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
        println!(
            "  RomFS.img: {} octets{}",
            w.bytes,
            if report.romfs_compressed {
                " (décompressé depuis LZ4)"
            } else {
                ""
            }
        );
    }
    if let Some(c) = report.compression {
        println!(
            "  compression: {} entrées, table_size 0x{:x}, arbre 0x{:x} ({} nœuds)",
            c.entries,
            c.table_size,
            c.tree_bytes,
            c.tree_bytes / 0x4000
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
    if report.html_ncas > 0 {
        println!("  html     : {} manuel(s) extrait(s)", report.html_ncas);
    }
    if !report.damaged.is_empty() {
        println!(
            "  endommagé: {} erreur(s) d'intégrité tolérée(s) (--allow-damaged)",
            report.damaged.len()
        );
    }
    println!("  sortie   : {}", out.display());
    Ok(())
}
