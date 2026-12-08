//! `romfsck <RomFS.img> [chemin...]`: re-reads an image the extraction wrote and counts what its
//! tables hold.
//!
//! The image has no magic, so `ncafiles` cannot be pointed at it: this walks it the way the NCA
//! reader does — header at 0, then the four tables — and reports two counts: the entries reachable
//! from the **first MiB alone**, and the entries in the whole table window.  A `RomFS.img` is only
//! good if the second is > 0 and the two agree on everything inside the first MiB.
//!
//! Each path after the image is then located in the tables and its **first 16 bytes** printed: the
//! cheapest way to show that what the extraction wrote is the game's own data and not zeros.
//!
//! ```text
//! cargo run -p hc-vfs --release --bin romfsck -- /tmp/ex_grizzy/RomFS.img /config.ini
//! ```
use std::os::unix::fs::FileExt;
use std::path::Path;

use hc_vfs::romfs::{self, RomFs};

const FIRST: usize = 1 << 20;
const MAX_TABLE: u64 = 512 << 20;

fn main() {
    let mut args = std::env::args().skip(1);
    let Some(path) = args.next() else {
        eprintln!("usage: romfsck <RomFS.img> [chemin...]");
        std::process::exit(2);
    };
    let wanted: Vec<String> = args.collect();
    match run(Path::new(&path), &wanted) {
        Ok(entries) => {
            if entries == 0 {
                eprintln!("romfsck: aucune entrée : image inutilisable");
                std::process::exit(1);
            }
        }
        Err(e) => {
            eprintln!("romfsck: {e}");
            std::process::exit(1);
        }
    }
}

fn run(path: &Path, wanted: &[String]) -> Result<usize, Box<dyn std::error::Error>> {
    let file = std::fs::File::open(path)?;
    let len = file.metadata()?.len();
    println!("{}: {len} octets", path.display());

    // 1. The first MiB alone, as asked: the header and whatever tables fit in it.
    let first_len = (len as usize).min(FIRST);
    let mut first = vec![0u8; first_len];
    file.read_exact_at(&mut first, 0)?;
    let partial = RomFs::parse(&first);
    match &partial {
        Ok(r) => println!(
            "  premier Mio ({first_len} octets) : {} entrées atteignables",
            r.entries.len()
        ),
        Err(e) => println!("  premier Mio ({first_len} octets) : {e}"),
    }

    // 2. The whole table window, read from the file by extent (the tables may sit after the data).
    let head = {
        let mut b = vec![0u8; romfs::HEADER_LEN];
        file.read_exact_at(&mut b, 0)?;
        romfs::Header::parse(&b)?
    };
    println!(
        "  image : dir-meta 0x{:x}+0x{:x}, file-meta 0x{:x}+0x{:x}, data 0x{:x}",
        head.dir_meta.0, head.dir_meta.1, head.file_meta.0, head.file_meta.1, head.data
    );
    let (from, to) = head.tables();
    let want = to.saturating_sub(from);
    if want > MAX_TABLE {
        return Err(format!("tables de {want} octets, refusées").into());
    }
    let mut window = vec![0u8; want as usize];
    file.read_exact_at(&mut window, from)?;
    let romfs = RomFs::from_tables(&head, &window, from)?;
    println!(
        "  tables (0x{from:x}..0x{to:x}, {want} octets) : {} entrées, {} octets de fichiers",
        romfs.entries.len(),
        romfs.total_size()
    );
    for e in romfs.entries.iter().take(8) {
        println!("     {:>12}  {}", e.size, e.path);
    }
    if romfs.entries.len() > 8 {
        println!("     … {} de plus", romfs.entries.len() - 8);
    }
    // A file whose data lies inside the first MiB must have been listed by the partial parse --
    // only when the tables themselves are in that window (on a real image they sit after the data,
    // often gigabytes in, so the partial parse sees nothing and that is expected).
    if to <= first_len as u64
        && let Ok(p) = partial
    {
        let in_first: Vec<&str> = romfs
            .entries
            .iter()
            .filter(|e| e.offset < first_len as u64)
            .map(|e| e.path.as_str())
            .collect();
        let listed: Vec<&str> = p.entries.iter().map(|e| e.path.as_str()).collect();
        let missing = in_first.iter().filter(|p| !listed.contains(p)).count();
        println!(
            "  cohérence : {} entrées dans le premier Mio, {missing} manquante(s) au parse partiel",
            in_first.len()
        );
        if missing > 0 {
            return Err("le parse partiel contredit le parse complet".into());
        }
    } else {
        println!(
            "  cohérence : les tables sont au-delà du premier Mio (elles suivent les données) ; le parse partiel ne peut rien lister"
        );
    }

    // Each named path: located in the tables, then its first bytes read straight from the image.
    for want in wanted {
        let key = want.trim_start_matches('/');
        let Some(e) = romfs.find(key) else {
            println!("  {want}: absent des tables");
            continue;
        };
        if e.offset + 16 > len {
            println!("  {want}: {} octets, hors de l'image", e.size);
            continue;
        }
        let mut b = [0u8; 16];
        file.read_exact_at(&mut b, e.offset)?;
        println!(
            "  {:<44} {:>12} o  0x{:08x}  {:02x?}  {:?}",
            e.path,
            e.size,
            e.offset,
            b,
            String::from_utf8_lossy(&b)
        );
    }
    Ok(romfs.entries.len())
}
