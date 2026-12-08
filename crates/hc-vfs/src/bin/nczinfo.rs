//! `nczinfo <conteneur.nsz|.xcz|.ncz> [prod.keys]`: what a compressed NCA says about itself — the spans
//! it tiles the NCA with, where each one sits, how the body is stored, and whether the NCA's own
//! header agrees with it.
//!
//! ```text
//! cargo run -p hc-vfs --release --bin nczinfo -- game.nsz prod.keys
//! ```
//!
//! With keys, the header (the `.ncz`'s first 0x4000 bytes are the NCA's own, still encrypted) is
//! decrypted and its size compared with the length the section spans imply: the two must be equal,
//! or [`hc_vfs::ncz`] would be reading a different NCA than the one the header describes.
use std::fs::File;
use std::path::Path;

use hc_vfs::ncz::{Crypto, Envelope, Layout, Ncz};
use hc_vfs::{Pfs0, container, hfs0};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(path) = args.first() else {
        eprintln!("usage: nczinfo <conteneur.nsz|.xcz|.ncz> [prod.keys]");
        std::process::exit(2);
    };
    if let Err(e) = run(Path::new(path), args.get(1).map(Path::new)) {
        eprintln!("nczinfo: {e}");
        std::process::exit(1);
    }
}

fn run(path: &Path, keys: Option<&Path>) -> Result<(), Box<dyn std::error::Error>> {
    let f = File::open(path)?;
    let len = f.metadata()?.len();
    let mut probe = f.try_clone()?;
    let kind = container::detect(&mut probe, len)?;
    println!("{}: {len} octets — {}", path.display(), kind.label());

    let header_key: Option<[u8; 32]> = match keys {
        Some(p) => {
            let keys = hc_keys::Keys::parse(&std::fs::read_to_string(p)?)?;
            Some(
                *keys
                    .get(hc_vfs::nca::HEADER_KEY)
                    .and_then(|k| k.as32())
                    .ok_or("header_key")?,
            )
        }
        None => None,
    };

    match kind {
        container::Kind::Ncz => {
            report(
                &f,
                0,
                len,
                "<fichier>",
                Envelope::Standalone,
                header_key.as_ref(),
            )?;
        }
        container::Kind::Nsp | container::Kind::Nsz { .. } => {
            use std::os::unix::fs::FileExt;
            let mut head = vec![0u8; 0x10];
            f.read_exact_at(&mut head, 0)?;
            let count = u32::from_le_bytes(head[4..8].try_into().unwrap()) as usize;
            let names = u32::from_le_bytes(head[8..12].try_into().unwrap()) as usize;
            let mut table = vec![0u8; 0x10 + 0x18 * count + names];
            f.read_exact_at(&mut table, 0)?;
            let pfs = Pfs0::parse(&table, len)?;
            println!(
                "  PFS0: {} entrées, données à 0x{:x}",
                pfs.entries.len(),
                pfs.data_start
            );
            for e in &pfs.entries {
                println!(
                    "  {:40} 0x{:>10x}  {:>12} o  {}",
                    e.name,
                    e.offset,
                    e.size,
                    if e.name.ends_with(".ncz") {
                        "NCZ"
                    } else {
                        "clair"
                    }
                );
            }
            for e in pfs.entries.iter().filter(|e| e.name.ends_with(".ncz")) {
                report(
                    &f,
                    e.offset,
                    e.size,
                    &e.name,
                    Envelope::Pfs0,
                    header_key.as_ref(),
                )?;
            }
        }
        container::Kind::Xci { root } => {
            // An `.xcz`: the `.ncz` entries of each partition's HFS0 (the `secure` one holds the game).
            let top = hfs_at(&f, root, len)?;
            for p in &top.partitions {
                let Ok(inner) = hfs_at(&f, p.offset, p.offset + p.size) else {
                    continue;
                };
                for e in inner.partitions.iter().filter(|e| e.name.ends_with(".ncz")) {
                    println!(
                        "  [{}] {:40} 0x{:>10x}  {:>12} o  NCZ",
                        p.name, e.name, e.offset, e.size
                    );
                    report(
                        &f,
                        e.offset,
                        e.size,
                        &e.name,
                        Envelope::Hfs0,
                        header_key.as_ref(),
                    )?;
                }
            }
        }
        other => println!("  rien à lire ({})", other.label()),
    }
    Ok(())
}

/// An HFS0 table at `at` whose entries cannot run past `end`.
fn hfs_at(f: &File, at: u64, end: u64) -> Result<hfs0::Hfs0, Box<dyn std::error::Error>> {
    use std::os::unix::fs::FileExt;
    let mut head = [0u8; 0x10];
    f.read_exact_at(&mut head, at)?;
    let count = u32::from_le_bytes(head[4..8].try_into().unwrap()) as usize;
    let names = u32::from_le_bytes(head[8..12].try_into().unwrap()) as usize;
    let need = 0x10 + 0x40 * count + names;
    if need > (16 << 20) {
        return Err(format!("table HFS0 de {need} octets").into());
    }
    let mut table = vec![0u8; need];
    f.read_exact_at(&mut table, at)?;
    Ok(hfs0::Hfs0::parse(&table, end, at)?)
}

fn report(
    f: &File,
    base: u64,
    size: u64,
    name: &str,
    envelope: Envelope,
    header_key: Option<&[u8; 32]>,
) -> Result<(), Box<dyn std::error::Error>> {
    // An info tool shows the layout: an `NCZBLOCK` entry of an `.xcz` is refused by default and
    // that refusal is printed; `HC_VFS_ALLOW_UNTESTED_NCZBLOCK=1` lets it go on to the sections.
    let ncz = match Ncz::open_with(
        f,
        base,
        size,
        name,
        envelope,
        hc_vfs::ncz::env_allows_untested_ncz_envelope(),
    ) {
        Ok(n) => n,
        Err(e @ hc_vfs::ncz::Error::UntestedNczBlockEnvelope { .. }) => {
            println!("\n{name}: {e}");
            return Ok(());
        }
        Err(e) => return Err(e.into()),
    };
    println!("\n{name}: NCA de {} octets, stockée en {size}", ncz.len());
    match ncz.layout() {
        Layout::Solid { stream } => {
            println!("  corps    : un flux zstd continu (solid) de {stream} octets décompressés")
        }
        Layout::Blocks { block_size, blocks } => {
            println!(
                "  corps    : NCZBLOCK, {blocks} blocs de 2^{} = {block_size} octets",
                block_size.trailing_zeros()
            )
        }
    }
    println!("  sections : {}", ncz.sections().len());
    println!(
        "     {:>10}  {:>12}  {:>12}  crypto",
        "offset", "taille", "fin"
    );
    for s in ncz.sections() {
        println!(
            "     0x{:08x}  {:>12}  0x{:08x}  {}",
            s.offset,
            s.size,
            s.offset + s.size,
            match s.crypto {
                Crypto::None => "clair".to_string(),
                other => other.label().to_string(),
            }
        );
    }
    if let Some(hk) = header_key {
        let h = hc_vfs::nca::Header::read_at(f, base, hk).map_err(|e| format!("NCA: {e}"))?;
        println!(
            "  en-tête  : {:?} {} gen {} — titre {:016X}, taille annoncée {} ({})",
            String::from_utf8_lossy(h.magic()),
            h.content.label(),
            h.generation,
            h.title_id,
            h.size,
            if h.size == ncz.len() {
                "= les sections"
            } else {
                "≠ LES SECTIONS"
            }
        );
        for s in h.sections().iter().filter(|s| s.start_block != 0) {
            println!(
                "     NCA sec {} : 0x{:08x} + 0x{:x}, fs {}, chiffrement {}",
                s.index,
                s.offset(),
                s.size(),
                if s.is_romfs() { "RomFS" } else { "PartitionFS" },
                s.encryption_type()
            );
        }
    }
    Ok(())
}
