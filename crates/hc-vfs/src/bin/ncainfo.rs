//! `ncainfo <file.nsp> <prod.keys>`: decrypts each NCA's header with `header_key` and reports what it
//! finds.  A probe, not the reader: it prints the layout so the offsets can be checked on a real file.
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

use hc_vfs::xts::Xts;

const HEADER_LEN: usize = 0xC00;

fn main() {
    let nsp = std::env::args()
        .nth(1)
        .expect("usage: ncainfo <file.nsp> <prod.keys>");
    let keys_path = std::env::args()
        .nth(2)
        .expect("usage: ncainfo <file.nsp> <prod.keys>");

    let text = std::fs::read_to_string(&keys_path).expect("prod.keys");
    let keys = hc_keys::Keys::parse(&text).expect("prod.keys invalide");
    println!("clés : {} entrées", keys.len());
    let header_key: [u8; 32] = keys
        .get("header_key")
        .and_then(|k| k.as32())
        .copied()
        .expect("header_key");
    let xts = Xts::new(&header_key);

    let mut f = File::open(&nsp).expect("nsp");
    let len = f.metadata().unwrap().len();
    let mut table = vec![0u8; 4096];
    let n = f.read(&mut table).unwrap();
    table.truncate(n);
    let pfs = hc_vfs::Pfs0::parse(&table, len).expect("PFS0");

    for e in pfs.ncas() {
        let mut hdr = vec![0u8; HEADER_LEN];
        f.seek(SeekFrom::Start(e.offset)).unwrap();
        if f.read_exact(&mut hdr).is_err() {
            println!("{}: tronqué", e.name);
            continue;
        }
        // Sectors 0 and 1 are the encrypted part of the header.
        xts.decrypt(0, &mut hdr[..0x400]);
        let magic_at =
            |b: &[u8], m: &[u8]| -> Option<usize> { b.windows(m.len()).position(|w| w == m) };
        println!("{}  {:>12} o", e.name, e.size);
        println!(
            "   magie NCA3 à {:?}, NCA2 à {:?}",
            magic_at(&hdr[..0x400], b"NCA3"),
            magic_at(&hdr[..0x400], b"NCA2")
        );
        println!(
            "   premiers octets déchiffrés: {}",
            hdr[..0x40]
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        );
        if let Some(off) =
            magic_at(&hdr[..0x400], b"NCA3").or_else(|| magic_at(&hdr[..0x400], b"NCA2"))
        {
            println!(
                "   à 0x{off:x}: distribution {} type {} crypto {} kaek {}",
                hdr[off + 4],
                hdr[off + 5],
                hdr[off + 6],
                hdr[off + 7]
            );
            println!(
                "   size {}",
                u64::from_le_bytes(hdr[off + 8..off + 16].try_into().unwrap())
            );
            let tid = u64::from_le_bytes(hdr[off + 16..off + 24].try_into().unwrap());
            println!("   title id {:016X}", tid);
        }
        // The section table, named: filesystem, hash scheme (`FsHeader + 0x3`) and encryption
        // (`FsHeader + 0x4`, with the 14.0.0+ skip-layer-hash kinds called out: they are refused).
        if let Ok(h) = hc_vfs::nca::Header::read_at(&f, e.offset, &header_key) {
            for s in h.sections().iter().filter(|s| s.start_block != 0) {
                let fs = &h.raw
                    [hc_vfs::nca::FS_HEADER_AT + s.index * hc_vfs::nca::FS_HEADER_STRIDE..]
                    [..0x200];
                let kind = s.encryption_type();
                println!(
                    "   section {}: {}, hash {} ({}), chiffrement {}{}",
                    s.index,
                    if s.is_romfs() {
                        "RomFS"
                    } else if s.is_partition_fs() {
                        "PartitionFS"
                    } else {
                        "fs ?"
                    },
                    fs[hc_vfs::hierarchical_sha256::HASH_TYPE_AT],
                    hc_vfs::hierarchical_sha256::hash_type_name(
                        fs[hc_vfs::hierarchical_sha256::HASH_TYPE_AT]
                    ),
                    kind,
                    if kind.is_skip_layer_hash() {
                        " [14.0.0+] — refusé par hc-vfs"
                    } else {
                        ""
                    }
                );
            }
        }
    }
}
