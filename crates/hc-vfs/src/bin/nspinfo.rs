//! `nspinfo <file> [prod.keys]`: what a container holds — `.nsp`, `.xci`, or a compressed variant.
//! For an NSP: its PFS0 and the decrypted header of each NCA.  For an XCI: the root HFS0 chain, then
//! the PFS0 of each partition with the same NCA headers.
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

use hc_vfs::nca::{Content, HEADER_KEY, Header};
use hc_vfs::{Pfs0, container, hfs0};

fn key32(path: Option<&String>) -> Option<[u8; 32]> {
    let text = std::fs::read_to_string(path?).ok()?;
    let keys = hc_keys::Keys::parse(&text).ok()?;
    keys.get(HEADER_KEY).and_then(|k| k.as32()).copied()
}

fn read_at(f: &mut File, offset: u64, len: usize) -> std::io::Result<Vec<u8>> {
    f.seek(SeekFrom::Start(offset))?;
    let mut b = vec![0u8; len];
    let n = f.read(&mut b)?;
    b.truncate(n);
    Ok(b)
}

fn nca_line(f: &mut File, name: &str, size: u64, offset: u64, hk: Option<[u8; 32]>) -> String {
    let mut line = format!("  {size:>12}  {name}");
    if name.ends_with(".nca") {
        match hk.map(|k| Header::read(f, offset, &k)).transpose() {
            Ok(Some(h)) => {
                let byte = match h.content {
                    Content::Program => 0,
                    Content::Meta => 1,
                    Content::Control => 2,
                    Content::Manual => 3,
                    Content::Data => 4,
                    Content::PublicData => 5,
                    Content::Other(b) => b,
                };
                line.push_str(&format!(
                    "  {} · gen {} · kaek {} · {:016X}",
                    Content::from_byte(byte).label(),
                    h.generation,
                    h.kaek_index,
                    h.title_id
                ));
            }
            Ok(None) => line.push_str("  (pas de prod.keys)"),
            Err(e) => line.push_str(&format!("  ({e})")),
        }
    }
    line
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args()
        .nth(1)
        .ok_or("usage: nspinfo <file> [prod.keys]")?;
    let keys_path = std::env::args().nth(2);
    let hk = key32(keys_path.as_ref());

    let mut f = File::open(&path)?;
    let len = f.metadata()?.len();
    let kind = container::detect(&mut f, len)?;
    println!("{path}\n  {:.2} Go · {}", len as f64 / 1e9, kind.label());

    match kind {
        container::Kind::Nsp | container::Kind::Nsz { .. } => {
            let head = read_at(&mut f, 0, 0x4000)?;
            let pfs = Pfs0::parse(&head, len)?;
            for e in &pfs.entries {
                println!("{}", nca_line(&mut f, &e.name, e.size, e.offset, hk));
            }
        }
        container::Kind::Xci { root } => {
            let head = read_at(&mut f, root, 0x4000)?;
            let hfs = hfs0::Hfs0::parse(&head, len, root)?;
            println!(
                "  partitions : {}",
                hfs.partitions
                    .iter()
                    .map(|p| p.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            for part in &hfs.partitions {
                // In an XCI every partition is itself an HFS0 (the NSP's PFS0 has no equivalent here).
                let ph = read_at(&mut f, part.offset, 0x4000)?;
                match hfs0::Hfs0::parse(&ph, part.offset + part.size, part.offset) {
                    Ok(inner) => {
                        println!("  [{}] {} fichiers", part.name, inner.partitions.len());
                        for e in &inner.partitions {
                            println!("{}", nca_line(&mut f, &e.name, e.size, e.offset, hk));
                        }
                    }
                    Err(err) => println!("  [{}] {err}", part.name),
                }
            }
        }
        container::Kind::Unknown => println!("  rien à lire"),
        container::Kind::Ncz => println!("  une seule NCA compressée : voir `nczinfo`"),
    }
    Ok(())
}
