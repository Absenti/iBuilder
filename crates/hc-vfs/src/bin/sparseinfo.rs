//! `sparseinfo <container> <prod.keys> [nca-name-substring]`: for every NCA of a `.nsp` (or `.xci`),
//! dump what the section table and FS headers really say — and, for every section whose
//! `SparseInfo.generation != 0`, decode the `BKTR` table and print its ranges.
//!
//! This is the measuring instrument behind `crate::sparse`: the table's counter, its absolute
//! position and the virtual/physical meaning of its entries are printed as measured bytes, and the
//! alternative counter hypotheses are tried so the one that yields a real RomFS says so.
//!
//! ```text
//! cargo run -p hc-vfs --release --bin sparseinfo -- game.nsp prod.keys
//! ```
//!
//! Read-only: nothing is written, no section is extracted.
use std::fs::File;
use std::os::unix::fs::FileExt;

use hc_vfs::ctr::Ctr;
use hc_vfs::ctr_ex::{self, SparseInfo};
use hc_vfs::nca::{FS_HEADER_AT, FS_HEADER_STRIDE, HEADER_KEY, Header};
use hc_vfs::sparse::{SparseMap, SparseSource};
use hc_vfs::{Pfs0, container, hfs0, romfs};
use ibuilder_shadersplit::aes::Aes128;

const SPARSE_RAW_AT: usize = ctr_ex::SPARSE_INFO_AT;
const SPARSE_RAW_LEN: usize = 0x30;
const COMPRESSION_AT: usize = 0x178;
const COMPRESSION_LEN: usize = 0x28;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn le32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}

fn le64(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}

fn printable(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| {
            if b.is_ascii_graphic() {
                *b as char
            } else {
                '.'
            }
        })
        .collect()
}

struct NcaRef {
    name: String,
    offset: u64,
    size: u64,
}

/// The `.tik` entry of the container, if any: `(offset, size)`.
type Ticket = (u64, u64);

fn read_at(f: &File, offset: u64, len: usize) -> std::io::Result<Vec<u8>> {
    let mut buf = vec![0u8; len];
    f.read_exact_at(&mut buf, offset)?;
    Ok(buf)
}

/// The title key of a rights-id NCA: the ticket's title-key block, ECB-decrypted with `titlekek`.
fn title_key(f: &File, keys: &hc_keys::Keys, tik: Ticket, revision: u8) -> Option<[u8; 16]> {
    let kek = keys.titlekek(revision).ok()?;
    let mut block: [u8; 16] = read_at(f, tik.0 + 0x180, 16).ok()?.try_into().ok()?;
    Aes128::new(&kek).decrypt_block(&mut block);
    Some(block)
}

fn section_key(
    f: &File,
    keys: &hc_keys::Keys,
    header: &Header,
    ticket: Option<Ticket>,
) -> Option<[u8; 16]> {
    if let Some(k) = header.content_key(keys, 2) {
        return Some(k);
    }
    let tik = ticket?;
    title_key(f, keys, tik, header.master_revision())
}

/// XORs `raw` with the CTR keystream at `media` — which must be 16-byte aligned — and returns the
/// candidate table, or an error string when the `BKTR` walk refuses it.
fn try_table(
    label: &str,
    raw: &[u8],
    key: &[u8; 16],
    upper: u64,
    media: u64,
    header: &ctr_ex::BucketTreeHeader,
) -> Option<SparseMap> {
    if !media.is_multiple_of(0x10) {
        println!("     [{label}] offset média 0x{media:x} non aligné, sauté");
        return None;
    }
    let mut table = raw.to_vec();
    Ctr::decrypt(key, upper, media, &mut table);
    let head = &table[..16.min(table.len())];
    match SparseMap::parse(header, &table) {
        Ok(map) => {
            println!(
                "     [{label}] OK  upper=0x{upper:016x} media=0x{media:x}  -> {} entrées, fin 0x{:x}",
                map.entries().len(),
                map.end()
            );
            Some(map)
        }
        Err(e) => {
            println!(
                "     [{label}] KO  upper=0x{upper:016x} media=0x{media:x}  tête {} ({})  {e}",
                hex(head),
                printable(head)
            );
            None
        }
    }
}

/// Reads `len` bytes of the sparse image at virtual `virt`, returns `(stored raw, phys, is_zero)`.
fn stored_bytes(
    f: &File,
    nca: u64,
    info: &SparseInfo,
    map: &SparseMap,
    virt: u64,
    len: usize,
) -> Option<(Vec<u8>, u64, bool)> {
    let (_, start, _) = map.cover(virt)?;
    let i = map.cover(virt)?.0;
    let entry = map.entries()[i];
    if entry.is_zero {
        return Some((Vec::new(), 0, true));
    }
    let phys = entry.physical_offset + (virt - start);
    let raw = read_at(f, nca + info.physical_offset + phys, len).ok()?;
    Some((raw, phys, false))
}

/// Tries the payload counter hypotheses for a 16-byte-aligned window and reports which ones give a
/// plausible RomFS header (`u64 header_len == 0x50` at byte 0).
#[allow(clippy::too_many_arguments)]
fn payload_candidates(
    f: &File,
    nca: u64,
    section: &hc_vfs::nca::Section,
    info: &SparseInfo,
    map: &SparseMap,
    key: Option<[u8; 16]>,
    virt: u64,
    upper: u64,
) {
    let Some((raw, phys, is_zero)) = stored_bytes(f, nca, info, map, virt, 0x50) else {
        println!("     image à +0x{virt:x}: aucune entrée sparse ne la couvre");
        return;
    };
    if is_zero {
        println!("     image à +0x{virt:x}: entrée sparse is_zero=1 (aucun octet stocké)");
        return;
    }
    println!(
        "     image à +0x{virt:x}: stockée, physique 0x{phys:x} (absolu NCA 0x{:x})",
        nca + info.physical_offset + phys
    );
    println!("       brut         : {}", hex(&raw[..32.min(raw.len())]));
    let Some(key) = key else {
        println!("     (clé de section absente : pas de test de compteur)");
        return;
    };
    let mut candidates: Vec<(&str, u64, u64)> = vec![
        ("virt = S+virt (crate)", upper, section.offset() + virt),
        ("phys = S+phys        ", upper, section.offset() + phys),
        ("absolu virt          ", upper, virt),
        ("phys = P+phys        ", upper, info.physical_offset + phys),
        (
            "virt + gen<<16       ",
            info.table_upper(upper),
            section.offset() + virt,
        ),
        (
            "phys + gen<<16       ",
            info.table_upper(upper),
            section.offset() + phys,
        ),
    ];
    for (label, upper, media) in candidates.drain(..) {
        if !media.is_multiple_of(0x10) {
            println!("       {label}: média 0x{media:x} non aligné, sauté");
            continue;
        }
        let mut buf = raw.clone();
        Ctr::decrypt(&key, upper, media, &mut buf);
        let head64 = le64(&buf, 0);
        let romfs = match romfs::Header::parse(&buf) {
            Ok(_) => "RomFS OK",
            Err(_) => "RomFS KO",
        };
        println!(
            "       {label}: {}  (u64[0]=0x{head64:x}, {romfs})",
            hex(&buf[..32.min(buf.len())])
        );
    }
}

fn print_section(
    f: &File,
    keys: &hc_keys::Keys,
    nca: &NcaRef,
    header: &Header,
    section: &hc_vfs::nca::Section,
    ticket: Option<Ticket>,
) {
    let at = FS_HEADER_AT + section.index * FS_HEADER_STRIDE;
    let fs = &header.raw[at..at + 0x200];
    let generation = ctr_ex::sparse_generation(fs).unwrap_or(0);
    let upper = ctr_ex::section_upper_counter(fs).unwrap_or(0);
    println!(
        "   s{}  blocs 0x{:x}..0x{:x}  offset 0x{:x} (= S)  taille 0x{:x} ({} o)  fs_type {}  enc {}",
        section.index,
        section.start_block,
        section.end_block,
        section.offset(),
        section.size(),
        section.size(),
        fs[2],
        fs[4]
    );
    // Measured FS-header head: hash_type/version/fs_type/encryption live in the first bytes.  Both
    // readings are printed rather than assumed: the offsets are the ones the task names, and the
    // bytes are the file's.
    println!(
        "       fs[0x000..0x010] = {}  (hash_type@3=0x{:02x}, version@1=0x{:02x}, fs_type@2=0x{:02x}, enc@4=0x{:02x})",
        hex(&fs[..0x10]),
        fs[3],
        fs[1],
        fs[2],
        fs[4]
    );
    println!(
        "       upper counter 0x{upper:016x} (generation u32 @0x140 = 0x{:08x}, secure value @0x144 = 0x{:08x})",
        le32(fs, ctr_ex::UPPER_IV_AT),
        le32(fs, ctr_ex::UPPER_IV_AT + 4)
    );
    let sparse_raw = &fs[SPARSE_RAW_AT..SPARSE_RAW_AT + SPARSE_RAW_LEN];
    println!("       sparse   @0x148 = {}", hex(sparse_raw));
    let comp_raw = &fs[COMPRESSION_AT..COMPRESSION_AT + COMPRESSION_LEN];
    println!(
        "       compress @0x178 = {} (offset=0x{:x}, size=0x{:x}, {} @+0x10)",
        hex(comp_raw),
        le64(comp_raw, 0),
        le64(comp_raw, 8),
        printable(&comp_raw[0x10..0x14])
    );

    let superblock = &fs[0x8..0x8 + romfs::IVFC_SUPERBLOCK_LEN];
    let ivfc = romfs::Ivfc::parse(superblock);

    let patch_raw = &fs[ctr_ex::PATCH_INFO_AT..ctr_ex::PATCH_INFO_AT + 0x40];
    println!("       patch    @0x100 = {}", hex(patch_raw));
    match ctr_ex::PatchInfo::parse(fs) {
        Ok(patch) => {
            println!(
                "       patch: indirect {}/0x{:x}/{} entrées  ctr_ex {}/0x{:x}/{} entrées",
                patch.indirect.offset,
                patch.indirect.size,
                patch.indirect.header.entry_count,
                patch.aes_ctr_ex.offset,
                patch.aes_ctr_ex.size,
                patch.aes_ctr_ex.header.entry_count
            );
            if patch.indirect.size > 0
                && patch.indirect.size <= 64 << 20
                && section.encryption == ctr_ex::ENCRYPTION_AES_CTR_EX
                && let Some(key) = section_key(f, keys, header, ticket)
            {
                let table_at = section.offset() + patch.indirect.offset;
                match read_at(f, nca.offset + table_at, patch.indirect.size as usize) {
                    Ok(raw) => match ctr_ex::IndirectTable::from_patch_info(
                        &key,
                        upper,
                        section.offset(),
                        &patch,
                        &raw,
                    ) {
                        Ok(table) => {
                            println!(
                                "       indirect: {} entrées, fin 0x{:x}, base 0x{:x} o, update 0x{:x} o",
                                table.entries().len(),
                                table.end(),
                                table.bytes(ctr_ex::IndirectSource::Base),
                                table.bytes(ctr_ex::IndirectSource::Update)
                            );
                            for (i, e) in table.entries().iter().enumerate() {
                                if i >= 5 && std::env::var("SPARSEINFO_ALL").is_err() {
                                    continue;
                                }
                                let (start, end) = table.span(i);
                                println!(
                                    "         #{i} virt 0x{start:x}..0x{end:x}  phys 0x{:x}  source {:?}",
                                    e.physical_offset, e.source
                                );
                            }
                            if let Some(ivfc) = &ivfc {
                                let d = ivfc.data_start() as u64;
                                match table.cover(d) {
                                    Some((i, s, _)) => println!(
                                        "       RomFS 0x{d:x}: indirect #{i} (0x{s:x}..), source {:?}, phys 0x{:x}",
                                        table.entries()[i].source,
                                        table.entries()[i].physical_offset
                                    ),
                                    None => {
                                        println!("       RomFS 0x{d:x}: hors de la table indirecte")
                                    }
                                }
                            }
                        }
                        Err(e) => println!("       indirect: table illisible: {e}"),
                    },
                    Err(e) => println!(
                        "       indirect: lecture 0x{table_at:x}+0x{:x} impossible: {e}",
                        patch.indirect.size
                    ),
                }
            }
        }
        Err(e) => println!("       patch: aucun BKTR ({e})"),
    }

    let superblock = &fs[0x8..0x8 + romfs::IVFC_SUPERBLOCK_LEN];
    let ivfc = romfs::Ivfc::parse(superblock);
    match &ivfc {
        Some(ivfc) => {
            println!(
                "       IVFC @0x008 = {} ver {}, {} niveaux, data_start=0x{:x}, data_len=0x{:x}, master {} o",
                printable(&superblock[..4]),
                le32(superblock, 4),
                ivfc.levels.len(),
                ivfc.data_start(),
                ivfc.data_len(),
                ivfc.master_hash.len()
            );
            for (i, level) in ivfc.levels.iter().enumerate() {
                println!(
                    "         niveau {i}: logical 0x{:x}, hash_data 0x{:x}, blocs 2^{}",
                    level.logical_offset, level.hash_data_size, level.block_size_log2
                );
            }
            println!("         master hash: {}", hex(&ivfc.master_hash));
        }
        None => println!(
            "       IVFC @0x008 = {} (pas de superblock RomFS)",
            hex(&superblock[..16.min(superblock.len())])
        ),
    }

    if generation == 0 {
        println!("       sparse: generation 0 (pas de couche sparse)");
        return;
    }
    let info = match SparseInfo::parse_sparse_layer(fs) {
        Ok(Some(info)) => info,
        Ok(None) => {
            println!("       sparse: generation {generation} mais aucun SparseInfo");
            return;
        }
        Err(e) => {
            println!("       sparse: generation {generation}, SparseInfo illisible: {e}");
            return;
        }
    };
    println!(
        "       sparse: generation {}  table_offset=0x{:x}  table_size=0x{:x}  magie={} ver={} entry_count={}  physical_offset=0x{:x}",
        info.generation,
        info.table.offset,
        info.table.size,
        printable(&info.table.header.magic),
        info.table.header.version,
        info.table.header.entry_count,
        info.physical_offset
    );
    println!(
        "       P (physical_offset @0x168) = 0x{:x}   S (début de section, virtuel) = 0x{:x}   {}",
        info.physical_offset,
        section.offset(),
        if info.physical_offset == section.offset() {
            "P == S"
        } else {
            "P != S : toute lecture physique se fait à P, jamais à S"
        }
    );
    println!(
        "       table absolue NCA = 0x{:x} (P + table_offset){}",
        info.table_offset(),
        if info.physical_offset == section.offset() {
            String::new()
        } else {
            format!(
                " ; à S + table_offset ce serait 0x{:x}",
                section.offset() + info.table.offset
            )
        }
    );

    if info.table.header.entry_count == 0 {
        println!("       table: 0 entrée -> section entièrement zéro (forme courte du format)");
        return;
    }
    if info.table.size == 0 || info.table.size > 64 << 20 {
        println!("       table: taille 0x{:x} refusée", info.table.size);
        return;
    }
    let Some(raw) = read_at(
        f,
        nca.offset + info.table_offset(),
        info.table.size as usize,
    )
    .ok() else {
        println!("       table: hors de la NCA");
        return;
    };
    println!(
        "       table brute (chiffrée) tête: {}",
        hex(&raw[..16.min(raw.len())])
    );
    let key = section_key(f, keys, header, ticket);
    let Some(key) = key else {
        println!("       (clé de section absente : table non déchiffrable)");
        return;
    };

    let mut map: Option<SparseMap> = None;
    if section.encryption == 1 {
        map = try_table(
            "table en clair",
            &raw,
            &key,
            0,
            info.table_offset(),
            &info.table.header,
        );
    } else {
        // The four counter shapes a sparse table could use.  The first is what the crate does.
        for (label, upper, media) in [
            ("gen<<16, abs", info.table_upper(upper), info.table_offset()),
            (
                "gen<<16, section+off",
                info.table_upper(upper),
                section.offset() + info.table.offset,
            ),
            ("upper, abs", upper, info.table_offset()),
            (
                "upper, section+off",
                upper,
                section.offset() + info.table.offset,
            ),
        ] {
            if let Some(m) = try_table(label, &raw, &key, upper, media, &info.table.header)
                && map.is_none()
            {
                map = Some(m);
            }
        }
    }
    let Some(map) = map else {
        println!("       table: aucune hypothèse de compteur ne donne un BKTR");
        return;
    };

    let first = map.entries()[0].virtual_offset;
    let last = map.entries().last().unwrap().virtual_offset;
    let phys_min = map
        .entries()
        .iter()
        .filter(|e| !e.is_zero)
        .map(|e| e.physical_offset)
        .min();
    let phys_max = map
        .entries()
        .iter()
        .filter(|e| !e.is_zero)
        .map(|e| e.physical_offset)
        .max();
    println!(
        "       table: {} entrées, virt 0x{first:x}..0x{:x} (fin 0x{:x}), phys {}..{}, stocké 0x{:x} o, zéro 0x{:x} o",
        map.entries().len(),
        last,
        map.end(),
        phys_min
            .map(|p| format!("0x{p:x}"))
            .unwrap_or_else(|| "-".into()),
        phys_max
            .map(|p| format!("0x{p:x}"))
            .unwrap_or_else(|| "-".into()),
        map.stored_bytes(),
        map.zero_bytes()
    );
    for (i, e) in map.entries().iter().enumerate() {
        let (start, end) = map.span(i);
        let show_all = std::env::var("SPARSEINFO_ALL").is_ok_and(|v| v == "1");
        if i >= 5 && !show_all {
            continue;
        }
        println!(
            "         #{i} virt 0x{start:x}..0x{end:x} (0x{:x} o)  phys 0x{:x}  is_zero={}",
            end - start,
            e.physical_offset,
            e.is_zero as u8
        );
    }
    if map.entries().len() > 5 && std::env::var("SPARSEINFO_ALL").is_err() {
        println!(
            "         … {} entrées de plus (SPARSEINFO_ALL=1 pour tout)",
            map.entries().len() - 5
        );
    }

    // Where the fs-header's IVFC data level falls in the table: the RomFS image's first byte.
    if let Some(ivfc) = &ivfc {
        let start = ivfc.data_start() as u64;
        match map.cover(start) {
            Some((i, span_start, span_end)) => {
                let e = map.entries()[i];
                println!(
                    "       RomFS à 0x{start:x}: entrée #{i} (0x{span_start:x}..0x{span_end:x}), is_zero={}",
                    e.is_zero as u8
                );
                println!("         source crate = {:?}", image_source(&map, start));
            }
            None => println!("       RomFS à 0x{start:x}: AUCUNE entrée ne le couvre"),
        }
        payload_candidates(f, nca.offset, section, &info, &map, Some(key), start, upper);
    }
}

fn image_source(map: &SparseMap, virt: u64) -> Option<SparseSource> {
    let (i, _, _) = map.cover(virt)?;
    Some(if map.entries()[i].is_zero {
        SparseSource::Zero
    } else {
        SparseSource::Stored
    })
}

fn dump_nca(f: &File, keys: &hc_keys::Keys, e: &NcaRef, ticket: Option<Ticket>) {
    let Some(hk) = keys.get(HEADER_KEY).and_then(|k| k.as32()).copied() else {
        return;
    };
    let header = match Header::read_at(f, e.offset, &hk) {
        Ok(h) => h,
        Err(err) => {
            println!("{}: {err}", e.name);
            return;
        }
    };
    println!(
        "\n== {}  {} o  {}  gen {}  kaek {}  titre {:016X}  rights_id {}",
        e.name,
        e.size,
        header.content.label(),
        header.generation,
        header.kaek_index,
        header.title_id,
        if header.has_rights_id() { "oui" } else { "non" }
    );
    for section in header.sections() {
        if section.start_block == 0 || section.end_block == 0 {
            continue;
        }
        print_section(f, keys, e, &header, &section, ticket);
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let (Some(container), Some(keys_path)) = (args.next(), args.next()) else {
        eprintln!("usage: sparseinfo <nsp|xci> <prod.keys> [nca-name-substring]");
        std::process::exit(2);
    };
    let filter = args.next();
    let keys = hc_keys::Keys::parse(&std::fs::read_to_string(&keys_path)?)?;
    let mut f = File::open(&container)?;
    let len = f.metadata()?.len();
    let kind = container::detect(&mut f, len)?;
    println!(
        "{container}\n  {:.2} Go · {}",
        len as f64 / 1e9,
        kind.label()
    );

    let mut ncas: Vec<NcaRef> = Vec::new();
    let mut ticket: Option<Ticket> = None;
    match kind {
        container::Kind::Nsp | container::Kind::Nsz { .. } => {
            let head = read_at(&f, 0, 0x4000)?;
            let pfs = Pfs0::parse(&head, len)?;
            for e in &pfs.entries {
                if e.name.ends_with(".tik") {
                    ticket = Some((e.offset, e.size));
                }
                if e.name.ends_with(".nca") {
                    ncas.push(NcaRef {
                        name: e.name.clone(),
                        offset: e.offset,
                        size: e.size,
                    });
                }
            }
        }
        container::Kind::Xci { root } => {
            let head = read_at(&f, root, 0x4000)?;
            let top = hfs0::Hfs0::parse(&head, len, root)?;
            for part in &top.partitions {
                let ph = read_at(&f, part.offset, 0x4000)?;
                let Ok(inner) = hfs0::Hfs0::parse(&ph, part.offset + part.size, part.offset) else {
                    continue;
                };
                for e in &inner.partitions {
                    if e.name.ends_with(".tik") && ticket.is_none() {
                        ticket = Some((e.offset, e.size));
                    }
                    if e.name.ends_with(".nca") {
                        ncas.push(NcaRef {
                            name: e.name.clone(),
                            offset: e.offset,
                            size: e.size,
                        });
                    }
                }
            }
        }
        _ => {
            println!("  pas un conteneur NSP/XCI");
            return Ok(());
        }
    }

    for e in &ncas {
        if let Some(f) = &filter
            && !e.name.contains(f.as_str())
        {
            continue;
        }
        dump_nca(&f, &keys, e, ticket);
    }
    Ok(())
}
