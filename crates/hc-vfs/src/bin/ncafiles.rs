//! `ncafiles <container> <prod.keys>`: for each NCA, decrypt its first section and list what its
//! filesystem holds — the first end-to-end proof that keys, key area, CTR counter, the section
//! table and the IVFC hash layers agree.
//!
//! A PartitionFS section is sniffed (`PFS0`); a RomFS one is **located**, never scanned: its header
//! carries no magic, but the fs-header's RomFS superblock starts with `IVFC` and its level table
//! gives the image's logical offset inside the section.  The tables are then read on demand, so a
//! multi-gigabyte section costs a few kilobytes of I/O instead of a full read.
//!
//! A PartitionFS section (the ExeFS) is also **verified**: its fs-header's `HierarchicalSha256`
//! master hash is recomputed over the hash table and every data block is checked against it
//! (`hc_vfs::hierarchical_sha256`).  A section encrypted `AesCtrSkipLayerHash` /
//! `AesCtrExSkipLayerHash` (FW 14.0.0+) is named and not read.
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

use hc_vfs::ctr::Ctr;
use hc_vfs::hierarchical_sha256::{self, HierarchicalSha256};
use hc_vfs::nca::{FS_HEADER_AT, FS_HEADER_STRIDE, HEADER_KEY, Header, Section};
use hc_vfs::{Pfs0, hfs0, romfs};

/// The title key of a ticket-based NCA: the .tik's title-key block, ECB-decrypted with the
/// `titlekek` of the NCA's master revision.
fn title_key(
    f: &mut File,
    keys: &hc_keys::Keys,
    tik: &(u64, u64),
    revision: u8,
) -> Option<[u8; 16]> {
    let kek = keys.titlekek(revision).ok()?;
    let mut block = [0u8; 16];
    f.seek(SeekFrom::Start(tik.0 + 0x180)).ok()?;
    f.read_exact(&mut block).ok()?;
    ibuilder_shadersplit::aes::Aes128::new(&kek).decrypt_block(&mut block);
    Some(block)
}

/// Reads `len` bytes at `rel` inside the section and decrypts them.  The CTR counter is derived
/// from the absolute media offset, so a read may start at any 16-byte boundary; `rel` is aligned
/// down and the leading bytes are dropped after decryption.
fn section_read(
    f: &mut File,
    nca: u64,
    section: &Section,
    key: &[u8; 16],
    upper: u64,
    rel: u64,
    len: usize,
) -> Option<Vec<u8>> {
    let size = section.size();
    if rel >= size {
        return None;
    }
    let len = (len as u64).min(size - rel) as usize;
    let align = rel & !0xF;
    let skip = (rel - align) as usize;
    let mut buf = vec![0u8; skip + len];
    f.seek(SeekFrom::Start(nca + section.offset() + align))
        .ok()?;
    f.read_exact(&mut buf).ok()?;
    match section.encryption {
        1 => {}
        3 => Ctr::decrypt(key, upper, section.offset() + align, &mut buf),
        _ => return None,
    }
    buf.drain(..skip);
    Some(buf)
}

/// A RomFS section: the image start comes from the fs-header's `IVFC` levels, the header and the
/// tables are then fetched by offset.
fn romfs_list(
    f: &mut File,
    nca: u64,
    header: &Header,
    section: &Section,
    key: &[u8; 16],
    name: &str,
) {
    let at = FS_HEADER_AT + section.index * FS_HEADER_STRIDE;
    let superblock = &header.raw[at + 8..at + 8 + romfs::IVFC_SUPERBLOCK_LEN];
    let Some(ivfc) = romfs::Ivfc::parse(superblock) else {
        let magic = &superblock[0..4];
        println!(
            "  {name}: fs-header sans IVFC ({:?}), pas une image RomFS",
            String::from_utf8_lossy(magic)
        );
        return;
    };
    let start = ivfc.data_start() as u64;
    let upper = section.upper_counter(header);

    let Some(head) = section_read(f, nca, section, key, upper, start, romfs::HEADER_LEN) else {
        println!("  {name}: image RomFS à +0x{start:x} hors de la section");
        return;
    };
    let header = match romfs::Header::parse(&head) {
        Ok(h) => h,
        Err(e) => {
            println!("  {name}: image à +0x{start:x} mais {e}");
            return;
        }
    };

    let (from, to) = header.tables();
    let want = (to.saturating_sub(from)).min(64 << 20) as usize;
    let Some(window) = section_read(f, nca, section, key, upper, start + from, want) else {
        println!(
            "  {name}: tables RomFS (+0x{:x}) hors de la section",
            start + from
        );
        return;
    };
    let romfs = match romfs::RomFs::from_tables(&header, &window, from) {
        Ok(r) => r,
        Err(e) => {
            println!("  {name}: {e}");
            return;
        }
    };
    println!(
        "  {name}: RomFS à +0x{start:x} ({} octets, {} niveaux IVFC), {} fichiers",
        ivfc.data_len(),
        ivfc.levels.len(),
        romfs.entries.len()
    );
    for e in romfs.entries.iter().take(16) {
        println!("     {:>10}  {}", e.size, e.path);
    }
    if romfs.entries.len() > 16 {
        println!("     … {} de plus", romfs.entries.len() - 16);
    }
}

fn nca_list(f: &mut File, keys: &hc_keys::Keys, offset: u64, name: &str, tik: Option<(u64, u64)>) {
    let Some(hk) = keys.get(HEADER_KEY).and_then(|k| k.as32()).copied() else {
        return;
    };
    let header = match Header::read(f, offset, &hk) {
        Ok(h) => h,
        Err(e) => {
            println!("  {name}: {e}");
            return;
        }
    };
    let Some(section) = header.sections().into_iter().find(|s| s.start_block != 0) else {
        return;
    };
    // A sparse section is a map, not a contiguous run: this tool reads sections linearly, so say
    // what it is instead of failing on the read.  `sparseinfo` dumps the table, `extract-with-update`
    // reads it (the base's is_zero spans are the update's).
    {
        let fs = &header.raw[FS_HEADER_AT + section.index * FS_HEADER_STRIDE..][..0x200];
        if let Ok(generation) = hc_vfs::ctr_ex::sparse_generation(fs)
            && generation != 0
        {
            println!(
                "  {name}: section {} sparse de génération {generation} — voir `sparseinfo` / `extract-with-update`",
                section.index
            );
            return;
        }
    }
    let key = match header.content_key(keys, 2) {
        Some(k) => k,
        None => match tik.and_then(|t| title_key(f, keys, &t, header.master_revision())) {
            Some(k) => k,
            None => {
                println!("  {name}: pas de clé de contenu (rights id sans ticket)");
                return;
            }
        },
    };
    match section.encryption {
        1 | 3 => {}
        _ => {
            let kind = section.encryption_type();
            if kind.is_skip_layer_hash() {
                println!(
                    "  {name}: section {} chiffrée en {kind} [14.0.0+] — refusée (non prise en charge)",
                    section.index
                );
            } else {
                println!("  {name}: chiffrement {kind} non pris en charge par cet outil");
            }
            return;
        }
    }
    if section.fs_type == 0 {
        romfs_list(f, offset, &header, &section, &key, name);
        return;
    }

    let mut buf = vec![0u8; section.size().min(8 << 20) as usize];
    if f.seek(SeekFrom::Start(offset + section.offset())).is_err()
        || f.read_exact(&mut buf).is_err()
    {
        println!("  {name}: section illisible");
        return;
    }
    if section.encryption == 3 {
        Ctr::decrypt(
            &key,
            section.upper_counter(&header),
            section.offset(),
            &mut buf,
        );
    }
    match buf.windows(4).position(|w| w == b"PFS0") {
        Some(at) => match Pfs0::parse(&buf[at..], section.size()) {
            Ok(pfs) => {
                println!("  {name}: {} fichiers dans la section 0", pfs.entries.len());
                for e in pfs.entries.iter().take(8) {
                    println!("     {:>10}  {}", e.size, e.name);
                }
            }
            Err(e) => println!("  {name}: PFS0 à +0x{at:x} mais {e}"),
        },
        None => println!(
            "  {name}: aucun PFS0 dans la section 0 ({} octets)",
            buf.len()
        ),
    }
    exefs_check(f, offset, &header, &section, &key, name);
}

/// The PartitionFS section's `HierarchicalSha256` chain, end to end: the master hash over the hash
/// table, then every data block against its entry.
fn exefs_check(
    f: &mut File,
    nca: u64,
    header: &Header,
    section: &Section,
    key: &[u8; 16],
    name: &str,
) {
    let fs = &header.raw[FS_HEADER_AT + section.index * FS_HEADER_STRIDE..][..0x200];
    let h = match HierarchicalSha256::parse(fs) {
        Ok(h) => h,
        Err(e) => {
            println!("  {name}: {e}");
            return;
        }
    };
    let upper = section.upper_counter(header);
    let mut read = |off: u64, buf: &mut [u8]| -> Result<(), String> {
        let got = section_read(f, nca, section, key, upper, off, buf.len())
            .filter(|g| g.len() == buf.len())
            .ok_or_else(|| "lecture de section impossible".to_string())?;
        buf.copy_from_slice(&got);
        Ok(())
    };
    match hierarchical_sha256::verify(&h, section.size(), &mut read) {
        Ok(r) => println!(
            "  {name}: HierarchicalSha256 vérifié — {} blocs de 0x{:x}, table 0x{:x}+0x{:x}, données 0x{:x}+0x{:x}, master {}",
            r.blocks,
            r.block_size,
            r.table.offset,
            r.table.size,
            r.data.offset,
            r.data.size,
            r.master
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        ),
        Err(e) => println!("  {name}: ExeFS INVALIDE — {e}"),
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args()
        .nth(1)
        .ok_or("usage: ncafiles <nsp|xci> <prod.keys>")?;
    let keys_path = std::env::args()
        .nth(2)
        .ok_or("usage: ncafiles <nsp|xci> <prod.keys>")?;
    let keys = hc_keys::Keys::parse(&std::fs::read_to_string(keys_path)?)?;
    let mut f = File::open(&path)?;
    let len = f.metadata()?.len();

    let mut head = vec![0u8; 0x4000];
    let n = f.read(&mut head)?;
    head.truncate(n);

    if let Some(root) = hfs0::xci_root_offset(&head) {
        let mut rh = vec![0u8; 0x4000];
        f.seek(SeekFrom::Start(root))?;
        let got = f.read(&mut rh)?;
        rh.truncate(got);
        let hfs = hfs0::Hfs0::parse(&rh, len, root)?;
        let secure = hfs.find("secure").ok_or("pas de partition secure")?;
        let mut sh = vec![0u8; 0x4000];
        f.seek(SeekFrom::Start(secure.offset))?;
        let got = f.read(&mut sh)?;
        sh.truncate(got);
        let sec = hfs0::Hfs0::parse(&sh, secure.offset + secure.size, secure.offset)?;
        for p in sec.partitions.iter().filter(|p| p.name.ends_with(".nca")) {
            nca_list(&mut f, &keys, p.offset, &p.name, None);
        }
    } else {
        let pfs = Pfs0::parse(&head, len)?;
        let tik = pfs
            .entries
            .iter()
            .find(|e| e.name.ends_with(".tik"))
            .map(|e| (e.offset, e.size));
        for e in pfs.ncas() {
            nca_list(&mut f, &keys, e.offset, &e.name, tik);
        }
    }
    Ok(())
}
