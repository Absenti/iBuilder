//! The cover of a game that is only on a source (« Dans le cloud »), read from the head of the file without downloading it.
//!
//! * a `.nup` (Switch 2): the icon is in the package's meta block; no key is needed (`ibuilder-nup`, the same reader as a local file's);
//! * a `.nsp` / `.xci` (and `.nsz` / `.xcz` when the control NCA is stored plain, which it is in every dump seen): the icon is in the **control NCA**'s RomFS, which
//!   is AES-CTR encrypted, so `prod.keys` is needed, and only that one NCA (a few hundred KB) is decrypted: the container's table, the 0xC00-byte header of each small
//!   NCA (to find the control one), the ticket when the NCA has a rights id, then the control section. Nothing else is read.
//!
//! The bytes come through a [`Cached`] reader (aligned 16 KB blocks for the small header reads, direct reads for a big one) with a **byte budget**: past it the read
//! stops and the answer is [`Outcome::OverBudget`] (the app falls back to the generated cover). The transport is a closure `fetch(offset, len)`: SFTP random reads
//! ([`ibuilder_sftp::RemoteReader`]) or the LAN protocol's ranged `GET` ([`hc_forge_lan::Client::read_range_with_cancel`]).
//!
//! Key material is read from `prod.keys` for the call, is never printed, and appears in no result line.
//!
//! The C doors are at the end: [`ibuilder_sftp_covers`] and [`ibuilder_lan_covers`] read a batch of games in one session and write `<out_dir>/<key>.jpg`.

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::io;
use std::os::raw::{c_char, c_int};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use hc_keys::Keys;
use hc_vfs::nca::{self, Content, HEADER_LEN, Header};
use hc_vfs::{Pfs0, ctr::Ctr, hfs0, romfs, xts::Xts};
use ibuilder_nup::ReadAt;

use super::{E_BAD_ARG, E_IO, E_PANIC, cstr, fill, guard, set_error};

/// Header and small reads are served from aligned blocks of this size.
const BLOCK: u64 = 16 * 1024;
/// A read at least this big goes to the transport as asked.
const DIRECT: usize = 64 * 1024;
/// Blocks kept.
const KEEP: usize = 16;
/// A container table bigger than this is not a container.
const MAX_TABLE: u64 = 1 << 20;
/// A control NCA (or any NCA looked at for a cover) bigger than this is not one: the control one is a few hundred KB.
const MAX_CONTROL_NCA: u64 = 16 << 20;
/// The default budget per game.
pub const DEFAULT_BUDGET: u64 = 4 << 20;

/// What a pass cost: read it after the call.
#[derive(Debug, Default)]
pub struct Stats {
    pub fetched: AtomicU64,
    pub requests: AtomicU64,
    pub over_budget: AtomicBool,
}

pub type Fetch = Box<dyn FnMut(u64, usize) -> io::Result<Vec<u8>> + Send>;

struct State {
    fetch: Fetch,
    blocks: VecDeque<(u64, Arc<Vec<u8>>)>,
}

/// A [`ReadAt`] over a transport that answers `fetch(offset, len)`, with a block cache and a byte budget.
pub struct Cached {
    size: u64,
    budget: u64,
    stats: Arc<Stats>,
    state: Mutex<State>,
}

/// `size` is the file's length; `budget` the most bytes that may be fetched from the transport in all.
pub fn cached(size: u64, budget: u64, fetch: Fetch) -> (Cached, Arc<Stats>) {
    let stats = Arc::new(Stats::default());
    (
        Cached {
            size,
            budget,
            stats: stats.clone(),
            state: Mutex::new(State {
                fetch,
                blocks: VecDeque::new(),
            }),
        },
        stats,
    )
}

impl Cached {
    fn fetch_counted(&self, st: &mut State, offset: u64, len: usize) -> io::Result<Arc<Vec<u8>>> {
        if self.stats.fetched.load(Ordering::Relaxed) + len as u64 > self.budget {
            self.stats.over_budget.store(true, Ordering::Relaxed);
            return Err(io::Error::other("budget d'octets dépassé"));
        }
        let data = (st.fetch)(offset, len)?;
        self.stats
            .fetched
            .fetch_add(data.len() as u64, Ordering::Relaxed);
        self.stats.requests.fetch_add(1, Ordering::Relaxed);
        Ok(Arc::new(data))
    }
}

impl ReadAt for Cached {
    fn len(&self) -> u64 {
        self.size
    }

    fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize> {
        if offset >= self.size || buf.is_empty() {
            return Ok(0);
        }
        let want = buf.len().min((self.size - offset) as usize);
        let mut st = self
            .state
            .lock()
            .map_err(|_| io::Error::other("lecteur verrouillé"))?;
        if want >= DIRECT {
            let data = self.fetch_counted(&mut st, offset, want)?;
            let n = data.len().min(want);
            buf[..n].copy_from_slice(&data[..n]);
            return Ok(n);
        }
        let mut done = 0;
        while done < want {
            let pos = offset + done as u64;
            let index = pos / BLOCK;
            let start = index * BLOCK;
            let block = match st.blocks.iter().find(|(i, _)| *i == index) {
                Some((_, b)) => b.clone(),
                None => {
                    let len = BLOCK.min(self.size - start) as usize;
                    let b = self.fetch_counted(&mut st, start, len)?;
                    st.blocks.push_back((index, b.clone()));
                    if st.blocks.len() > KEEP {
                        st.blocks.pop_front();
                    }
                    b
                }
            };
            let inside = (pos - start) as usize;
            let n = block.len().saturating_sub(inside).min(want - done);
            if n == 0 {
                break;
            }
            buf[done..done + n].copy_from_slice(&block[inside..inside + n]);
            done += n;
        }
        Ok(done)
    }
}

/// What reading one game's cover gave.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The JPEG, and the title id the package names (0 when it does not say).
    Icon { jpeg: Vec<u8>, title_id: u64 },
    /// Read fine: the package carries no icon (or not one that can be read here), and why.
    NoIcon(String),
    /// An `.nsp` / `.xci` and no usable `prod.keys`.
    NeedsKeys,
    /// More than the byte budget would have been read.
    OverBudget,
    /// The read failed (connection, a damaged file...).
    Failed(String),
}

fn io_text(e: &io::Error) -> String {
    e.to_string()
}

fn read_exact(src: &dyn ReadAt, offset: u64, len: usize) -> io::Result<Vec<u8>> {
    let mut b = vec![0u8; len];
    src.read_exact_at(&mut b, offset)?;
    Ok(b)
}

/// The kind a file name's extension says.
pub fn is_nup(ext: &str) -> bool {
    ext.eq_ignore_ascii_case("nup")
}

/// Reads the cover of the game behind `src` (`ext`: `nup`, `nsp`, `xci`, `nsz`, `xcz`). `stats` is the one [`cached`] returned with `src`.
pub fn read_cover(src: Box<dyn ReadAt>, stats: &Stats, ext: &str, keys: Option<&Keys>) -> Outcome {
    read_cover_and_arch(src, stats, ext, keys).0
}

/// Reads both the cover and (when a Program NCA ExeFS `main.npdm` is readable within budget) the CPU architecture
/// (`Some("arm32")` or `Some("arm64")`) in one pass over the container.
pub fn read_cover_and_arch(
    src: Box<dyn ReadAt>,
    stats: &Stats,
    ext: &str,
    keys: Option<&Keys>,
) -> (Outcome, Option<&'static str>) {
    let (outcome, arch, _) = read_cover_arch_and_build(src, stats, ext, keys);
    (outcome, arch)
}

/// [`read_cover_and_arch`], plus, for a 32-bit program only, the build id of its `main` NSO (32 lowercase hex digits, the form
/// `preflight::nso_build_id` gives and a game table's `build` rows hold): the app compares it with the `arch 32` profile's builds before the
/// download, to recommend the update of a version that profile does not list.
pub fn read_cover_arch_and_build(
    src: Box<dyn ReadAt>,
    stats: &Stats,
    ext: &str,
    keys: Option<&Keys>,
) -> (Outcome, Option<&'static str>, Option<String>) {
    let over = |stats: &Stats| stats.over_budget.load(Ordering::Relaxed);
    if is_nup(ext) {
        let out = match ibuilder_nup::application_icon_from(src, Path::new("(remote .nup)")) {
            Ok(c) => match c.icon {
                Some(jpeg) => Outcome::Icon {
                    jpeg,
                    title_id: c.title_id.unwrap_or(0),
                },
                None => Outcome::NoIcon("le paquet ne contient pas d'icône".into()),
            },
            Err(_) if over(stats) => Outcome::OverBudget,
            Err(e) => Outcome::Failed(e.to_string()),
        };
        return (out, None, None);
    }
    let Some(keys) = keys else {
        return (Outcome::NeedsKeys, None, None);
    };
    match nx_cover_and_arch(&*src, keys) {
        Ok(triple) => triple,
        Err(_) if over(stats) => (Outcome::OverBudget, None, None),
        Err(e) => (Outcome::Failed(e), None, None),
    }
}

/// One entry of a container: its name and where its bytes are.
struct Part {
    name: String,
    offset: u64,
    size: u64,
}

/// The table of a PFS0 / HFS0 at `at`, read whole (bounded).
fn table(src: &dyn ReadAt, at: u64, entry: u64) -> Result<Vec<u8>, String> {
    let head = read_exact(src, at, 0x10).map_err(|e| io_text(&e))?;
    let count = u32::from_le_bytes(head[4..8].try_into().unwrap()) as u64;
    let names = u32::from_le_bytes(head[8..12].try_into().unwrap()) as u64;
    let need = 0x10 + entry * count + names;
    if need > MAX_TABLE {
        return Err(format!("table de {need} octets refusée"));
    }
    read_exact(src, at, need as usize).map_err(|e| io_text(&e))
}

/// The files of an `.nsp` (a PFS0 at the start) or of the `secure` partition of an `.xci`.
fn parts(src: &dyn ReadAt) -> Result<Vec<Part>, String> {
    let len = src.len();
    let head = read_exact(src, 0, 0x200.min(len as usize)).map_err(|e| io_text(&e))?;
    if let Some(root) = hfs0::xci_root_offset(&head) {
        let rt = table(src, root, 0x40)?;
        let root_t = hfs0::Hfs0::parse(&rt, len, root).map_err(|e| e.to_string())?;
        let secure = root_t
            .find(hfs0::secure_partition_name())
            .ok_or("XCI sans partition secure")?;
        let st = table(src, secure.offset, 0x40)?;
        let secure_end = secure
            .offset
            .checked_add(secure.size)
            .ok_or("XCI secure partition size overflows")?;
        let inner = hfs0::Hfs0::parse(&st, secure_end, secure.offset).map_err(|e| e.to_string())?;
        return Ok(inner
            .partitions
            .into_iter()
            .map(|p| Part {
                name: p.name,
                offset: p.offset,
                size: p.size,
            })
            .collect());
    }
    let t = table(src, 0, 0x18)?;
    let pfs = Pfs0::parse(&t, len).map_err(|e| e.to_string())?;
    Ok(pfs
        .entries
        .into_iter()
        .map(|e| Part {
            name: e.name,
            offset: e.offset,
            size: e.size,
        })
        .collect())
}

/// The header of the NCA at `offset`, decrypted with `header_key`; `None` when it is not an NCA under this key.
fn nca_header(src: &dyn ReadAt, offset: u64, xts: &Xts) -> io::Result<Option<Header>> {
    let mut raw = read_exact(src, offset, HEADER_LEN)?;
    xts.decrypt(0, &mut raw);
    let magic = &raw[0x200..0x204];
    if magic != b"NCA3" && magic != b"NCA2" && magic != b"NCA0" {
        return Ok(None);
    }
    Ok(Some(Header {
        content: Content::from_byte(raw[0x205]),
        generation: raw[0x206],
        kaek_index: raw[0x207],
        size: u64::from_le_bytes(raw[0x208..0x210].try_into().unwrap()),
        title_id: u64::from_le_bytes(raw[0x210..0x218].try_into().unwrap()),
        context_id: u64::from_le_bytes(raw[0x218..0x220].try_into().unwrap()),
        raw,
    }))
}

/// The icon the build uses: the American English one, else any `icon_*.dat`, else `/icon.jpg`.
fn pick_icon(entries: &[romfs::Entry]) -> Option<&romfs::Entry> {
    let base = |e: &&romfs::Entry| e.path.rsplit('/').next().unwrap_or("").to_ascii_lowercase();
    entries
        .iter()
        .find(|e| base(e) == "icon_americanenglish.dat")
        .or_else(|| {
            entries
                .iter()
                .find(|e| base(e).starts_with("icon_") && base(e).ends_with(".dat"))
        })
        .or_else(|| entries.iter().find(|e| base(e) == "icon.jpg"))
}

/// Selects the `.tik` entry matching `rights_id` (`<32-hex>.tik`, case-insensitive).
/// Falls back to the single `.tik` entry only when the container holds exactly one ticket;
/// in a multi-ticket container (base + update + DLC), an unmatched rights id returns `None`
/// instead of silently picking an unrelated title key.
fn find_ticket<'a>(all: &'a [Part], rights_id: &[u8; 16]) -> Option<&'a Part> {
    let mut want = String::with_capacity(36);
    for b in rights_id {
        let _ = write!(&mut want, "{b:02x}");
    }
    want.push_str(".tik");

    let mut single: Option<&Part> = None;
    let mut tik_count = 0usize;
    for p in all {
        if p.size < 0x190 {
            continue;
        }
        let base = p.name.rsplit('/').next().unwrap_or(&p.name);
        if !base.to_ascii_lowercase().ends_with(".tik") {
            continue;
        }
        if base.eq_ignore_ascii_case(&want) {
            return Some(p);
        }
        tik_count += 1;
        if tik_count == 1 {
            single = Some(p);
        } else {
            single = None;
        }
    }
    single
}

enum TicketError {
    Personalized,
    Other(String),
}

/// Reads and decrypts the 16-byte title key from a common ticket (`t[0x141] == 0`).
/// Personalized tickets (`t[0x141] != 0`, console-bound RSA) are refused explicitly.
fn decrypt_title_key(
    src: &dyn ReadAt,
    tik: &Part,
    keys: &Keys,
    master_rev: u8,
) -> Result<[u8; 16], TicketError> {
    let t = read_exact(src, tik.offset, 0x190).map_err(|e| TicketError::Other(io_text(&e)))?;
    // a personalised ticket carries a title key wrapped for one console (RSA): not readable here
    if t[0x141] != 0 {
        return Err(TicketError::Personalized);
    }
    let kek = keys
        .titlekek(master_rev)
        .map_err(|_| TicketError::Other("prod.keys sans titlekek pour cette génération".into()))?;
    let block: [u8; 16] = t[0x180..0x190].try_into().unwrap();
    // AES-128-ECB decrypt of the title key block with the titlekek
    Ok(hc_keys::aes_kek(&kek, &block))
}

fn nx_cover_and_arch(
    src: &dyn ReadAt,
    keys: &Keys,
) -> Result<(Outcome, Option<&'static str>, Option<String>), String> {
    let header_key = keys
        .get(nca::HEADER_KEY)
        .and_then(|k| k.as32())
        .ok_or("prod.keys sans header_key")?;
    let xts = Xts::new(header_key);
    let all = parts(src)?;
    let outcome = nx_cover_parts(src, &all, &xts, keys)?;
    let (arch, main_build) = probe_program_arch_parts(src, &all, &xts, keys).unzip();
    Ok((outcome, arch, main_build.flatten()))
}

/// Inspects the Program NCA's ExeFS `main.npdm` (16 bytes) to tell `"arm32"` from `"arm64"` before downloading the full file, and for a
/// 32-bit program the build id of `main` (its NSO header's 16 first module id bytes, one more small read).
/// Best-effort: returns `None` on any error or budget limit without affecting the cover result.
fn probe_program_arch_parts(
    src: &dyn ReadAt,
    all: &[Part],
    xts: &Xts,
    keys: &Keys,
) -> Option<(&'static str, Option<String>)> {
    type Best<'p> = ((bool, u8, u8, u64, u64), &'p Part, Header, nca::Section);
    let mut best: Option<Best> = None;
    for p in all
        .iter()
        .filter(|p| p.name.to_ascii_lowercase().ends_with(".nca"))
    {
        if let Ok(Some(h)) = nca_header(src, p.offset, xts)
            && h.content == Content::Program
        {
            let Some(exefs) = h
                .sections()
                .into_iter()
                .find(|s| s.start_block != 0 && s.is_partition_fs() && s.size() > 0)
            else {
                continue;
            };
            let key_ok = exefs.encryption == 1
                || !h.has_rights_id()
                || find_ticket(all, &h.rights_id()).is_some();
            let is_patch = u8::from(
                h.romfs_section().is_some_and(|s| s.encryption == 4)
                    || (h.title_id & 0xFFF) == 0x800,
            );
            let rank = (
                key_ok,
                is_patch,
                h.proper_generation(),
                exefs.size(),
                p.size,
            );
            if best.as_ref().is_none_or(|(r, _, _, _)| rank > *r) {
                best = Some((rank, p, h, exefs));
            }
        }
    }
    let (_, part, h, exefs) = best?;
    let upper = exefs.upper_counter(&h);
    let sec_key = match exefs.encryption {
        1 => None,
        3 => if h.has_rights_id() {
            let tik = find_ticket(all, &h.rights_id())?;
            decrypt_title_key(src, tik, keys, h.master_revision()).ok()?
        } else {
            h.content_key(keys, 2)?
        }
        .into(),
        _ => return None,
    };
    let read_sec = |rel: u64, len: usize| -> Option<Vec<u8>> {
        let base = rel - (rel % 0x10);
        let skip = (rel - base) as usize;
        let span = skip.checked_add(len)?.div_ceil(16) * 16;
        let off = part.offset.checked_add(exefs.offset())?.checked_add(base)?;
        let mut raw = read_exact(src, off, span).ok()?;
        if let Some(k) = &sec_key {
            Ctr::decrypt(k, upper, exefs.offset() + base, &mut raw);
        }
        Some(raw[skip..skip + len].to_vec())
    };
    let sniff_len = exefs.size().min(64 * 1024) as usize;
    let window = read_sec(0, sniff_len)?;
    let at = window.windows(4).position(|w| w == b"PFS0")?;
    let pfs = Pfs0::parse(&window[at..], exefs.size() - at as u64).ok()?;
    let entry = pfs
        .entries
        .iter()
        .find(|e| e.name.eq_ignore_ascii_case("main.npdm"))?;
    if entry.size < 0x10 {
        return None;
    }
    let rel_npdm = (at as u64).checked_add(entry.offset)?;
    let npdm = if rel_npdm + 0x10 <= window.len() as u64 {
        window[rel_npdm as usize..rel_npdm as usize + 0x10].to_vec()
    } else {
        read_sec(rel_npdm, 0x10)?
    };
    if &npdm[0..4] != b"META" {
        return None;
    }
    let is_64 = (npdm[0x0C] & 1) != 0;
    if !is_64
        && all
            .iter()
            .any(|p| p.name.to_ascii_lowercase().ends_with(".ncz"))
    {
        // A combined container with a compressed `.ncz` entry may carry a 64-bit update patch we did not inspect here.
        return None;
    }
    if is_64 {
        return Some(("arm64", None));
    }
    let main_build = pfs
        .entries
        .iter()
        .find(|e| e.name == "main" && e.size >= 0x50)
        .and_then(|e| read_sec((at as u64).checked_add(e.offset)?, 0x50))
        .filter(|nso| &nso[..4] == b"NSO0")
        .map(|nso| nso[0x40..0x50].iter().map(|b| format!("{b:02x}")).collect());
    Some(("arm32", main_build))
}

fn nx_cover_parts(
    src: &dyn ReadAt,
    all: &[Part],
    xts: &Xts,
    keys: &Keys,
) -> Result<Outcome, String> {
    // the small NCAs, smallest first: the control one is among them, and the program one (gigabytes) is never touched
    let mut cands: Vec<&Part> = all
        .iter()
        .filter(|p| {
            (p.name.ends_with(".nca") || p.name.ends_with(".ncz")) && p.size <= MAX_CONTROL_NCA
        })
        .collect();
    cands.sort_by_key(|p| p.size);
    let mut readable = 0;
    let mut found: Option<(&Part, Header)> = None;
    for p in cands {
        match nca_header(src, p.offset, xts) {
            Ok(Some(h)) => {
                readable += 1;
                if h.content == Content::Control {
                    found = Some((p, h));
                    break;
                }
            }
            Ok(None) => {}
            Err(e) => return Err(io_text(&e)),
        }
    }
    let Some((part, h)) = found else {
        return Ok(if readable == 0 {
            Outcome::Failed("aucune NCA lisible avec cette prod.keys (header_key ne correspond pas, ou fichier illisible)".into())
        } else {
            Outcome::NoIcon("aucune NCA de type control dans le fichier".into())
        });
    };
    if part.name.ends_with(".ncz") {
        return Ok(Outcome::NoIcon(
            "NCA du control compressée (.ncz) : non lue avant le téléchargement".into(),
        ));
    }
    let section = h
        .romfs_section()
        .ok_or("la NCA du control n'a pas de RomFS")?;
    if section.encryption_type().is_skip_layer_hash()
        || !(section.encryption == 1 || section.encryption == 3)
    {
        return Ok(Outcome::NoIcon(format!(
            "section du control chiffrée en {} : non prise en charge",
            section.encryption_type()
        )));
    }
    let fs_at = nca::FS_HEADER_AT + section.index * nca::FS_HEADER_STRIDE;
    let fs = &h.raw[fs_at..fs_at + 0x200];
    let ivfc = romfs::Ivfc::parse(&fs[8..8 + romfs::IVFC_SUPERBLOCK_LEN])
        .ok_or("section du control sans superbloc IVFC")?;
    let (base, dlen) = (ivfc.data_start() as u64, ivfc.data_len());
    let want = base
        .checked_add(dlen)
        .filter(|w| {
            section
                .offset()
                .checked_add(*w)
                .is_some_and(|end| end <= part.size)
                && *w <= MAX_CONTROL_NCA
        })
        .ok_or("RomFS du control hors de sa NCA")?;
    // the key: the NCA's own key area, else (a rights id) the ticket matching its rights id
    let key = if section.encryption == 1 {
        None
    } else if let Some(k) = h.content_key(keys, 2) {
        Some(k)
    } else {
        let Some(tik) = find_ticket(all, &h.rights_id()) else {
            return Ok(Outcome::NoIcon(
                "NCA du control à rights id, sans ticket correspondant dans le fichier".into(),
            ));
        };
        match decrypt_title_key(src, tik, keys, h.master_revision()) {
            Ok(k) => Some(k),
            Err(TicketError::Personalized) => {
                return Ok(Outcome::NoIcon(
                    "ticket personnalisé : la clé du titre n'est pas lisible hors de la console"
                        .into(),
                ));
            }
            Err(TicketError::Other(msg)) => return Err(msg),
        }
    };
    let control_off = part
        .offset
        .checked_add(section.offset())
        .ok_or("RomFS du control : décalage hors limites")?;
    let mut buf = read_exact(src, control_off, want as usize).map_err(|e| io_text(&e))?;
    if let Some(key) = key {
        Ctr::decrypt(&key, section.upper_counter(&h), section.offset(), &mut buf);
    }
    let image = &buf[base as usize..];
    let tree = romfs::RomFs::parse(image).map_err(|e| {
        format!("RomFS du control illisible ({e}) : la clé ne correspond sans doute pas")
    })?;
    let Some(entry) = pick_icon(&tree.entries) else {
        return Ok(Outcome::NoIcon(
            "aucune icône dans la NCA du control".into(),
        ));
    };
    let end = entry
        .offset
        .checked_add(entry.size)
        .filter(|e| *e <= image.len() as u64)
        .ok_or("icône hors du RomFS")?;
    let jpeg = image[entry.offset as usize..end as usize].to_vec();
    if jpeg.len() < 4 || jpeg[..2] != [0xFF, 0xD8] {
        return Ok(Outcome::NoIcon("l'icône n'est pas une image JPEG".into()));
    }
    Ok(Outcome::Icon {
        jpeg,
        title_id: h.title_id,
    })
}

// ---- a batch, one session --------------------------------------------------------------------------------------------------------------------------

/// One game to look at: `key` names the cover file, `remote` is where the transport finds it, `ext` its kind.
#[derive(Debug, Clone)]
pub struct Item {
    pub key: String,
    pub remote: String,
    pub size: u64,
    pub ext: String,
}

/// `key TAB remote TAB size TAB ext` per line.
pub fn parse_items(text: &str) -> Vec<Item> {
    text.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            (f.len() >= 4
                && !f[0].is_empty()
                && !f[0].contains(['/', '\\'])
                && !f[0].starts_with('.'))
            .then(|| Item {
                key: f[0].to_string(),
                remote: f[1].to_string(),
                size: f[2].parse().unwrap_or(0),
                ext: f[3].to_ascii_lowercase(),
            })
        })
        .collect()
}

fn clean(s: &str) -> String {
    s.replace(['\t', '\n', '\r'], " ")
}

/// Reads every item and returns the result text, one line each: `key TAB status TAB bytes TAB requests TAB title id TAB message`, status being `icon` (the JPEG is
/// Result of fetching only the Program ExeFS from a remote `.nsp`/`.xci` via range reads
/// (so stages 1-3 can start before the multi-GB RomFS finishes downloading).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteExeFsReport {
    pub title_id: u64,
    pub files: Vec<String>,
    pub bytes_fetched: u64,
}

/// Downloads only the Program NCA's ExeFS files into `<out_dir>/ExeFS/` using bounded range reads.
pub fn fetch_remote_exefs(
    size: u64,
    _kind: &str,
    keys: &Keys,
    out_dir: &Path,
    budget: u64,
    fetch: Fetch,
) -> Result<RemoteExeFsReport, String> {
    let (rf, stats) = cached(size, budget, fetch);
    let header_key = keys
        .get(nca::HEADER_KEY)
        .and_then(|k| k.as32())
        .ok_or("prod.keys sans header_key")?;
    let xts = Xts::new(header_key);
    let all = parts(&rf)?;
    let mut saw_program = false;
    // (rank key, part, header, section) of the best program NCA so far
    type Best<'p> = ((bool, u8, u8, u64, u64), &'p Part, Header, nca::Section);
    let mut best: Option<Best> = None;
    for p in all
        .iter()
        .filter(|p| p.name.to_ascii_lowercase().ends_with(".nca"))
    {
        if let Ok(Some(h)) = nca_header(&rf, p.offset, &xts)
            && h.content == Content::Program
        {
            saw_program = true;
            let Some(exefs) = h
                .sections()
                .into_iter()
                .find(|s| s.start_block != 0 && s.is_partition_fs() && s.size() > 0)
            else {
                continue;
            };
            let key_ok = exefs.encryption == 1
                || !h.has_rights_id()
                || find_ticket(&all, &h.rights_id()).is_some();
            let is_patch = u8::from(
                h.romfs_section().is_some_and(|s| s.encryption == 4)
                    || (h.title_id & 0xFFF) == 0x800,
            );
            let rank = (
                key_ok,
                is_patch,
                h.proper_generation(),
                exefs.size(),
                p.size,
            );
            if best.as_ref().is_none_or(|(r, _, _, _)| rank > *r) {
                best = Some((rank, p, h, exefs));
            }
        }
    }
    let Some((_, part, h, exefs)) = best else {
        return Err(if saw_program {
            "aucune section ExeFS lisible dans la NCA programme".into()
        } else {
            "aucune NCA programme dans le conteneur distant".into()
        });
    };
    let upper = exefs.upper_counter(&h);
    let sec_key = match exefs.encryption {
        1 => None,
        3 => {
            if h.has_rights_id() {
                let tik = find_ticket(&all, &h.rights_id()).ok_or(
                    "NCA programme à rights id, sans ticket correspondant dans le fichier",
                )?;
                match decrypt_title_key(&rf, tik, keys, h.master_revision()) {
                    Ok(k) => Some(k),
                    Err(TicketError::Personalized) => {
                        return Err(
                            "ticket personnalisé : la clé du titre n'est pas lisible hors de la console"
                                .into(),
                        );
                    }
                    Err(TicketError::Other(msg)) => return Err(msg),
                }
            } else {
                Some(
                    h.content_key(keys, 2)
                        .ok_or("clé de contenu ExeFS absente de prod.keys")?,
                )
            }
        }
        other => {
            return Err(format!(
                "chiffrement ExeFS non supporté à distance ({other})"
            ));
        }
    };
    let read_sec = |rel: u64, len: usize| -> Result<Vec<u8>, String> {
        let align = 0x10u64;
        let base = rel - rel % align;
        let skip = (rel - base) as usize;
        let span = skip
            .checked_add(len)
            .map(|n| n.div_ceil(16) * 16)
            .filter(|&s| (s as u64) <= budget)
            .ok_or_else(|| format!("ExeFS lecture trop grande ({len} octets)"))?;
        let off = part
            .offset
            .checked_add(exefs.offset())
            .and_then(|o| o.checked_add(base))
            .ok_or("ExeFS décalage hors limites")?;
        let mut raw = read_exact(&rf, off, span).map_err(|e| io_text(&e))?;
        if let Some(k) = &sec_key {
            Ctr::decrypt(k, upper, exefs.offset() + base, &mut raw);
        }
        Ok(raw[skip..skip + len].to_vec())
    };
    let sniff_len = exefs.size().min(64 * 1024) as usize;
    let mut window = read_sec(0, sniff_len)?;
    let at = window
        .windows(4)
        .position(|w| w == b"PFS0")
        .ok_or("en-tête PFS0 ExeFS introuvable")?;
    let pfs = match Pfs0::parse(&window[at..], exefs.size() - at as u64) {
        Ok(p) => p,
        Err(hc_vfs::Error::TooShort(_)) if window.len() < exefs.size().min(MAX_TABLE) as usize => {
            let full_len = exefs.size().min(MAX_TABLE) as usize;
            window = read_sec(0, full_len)?;
            Pfs0::parse(&window[at..], exefs.size() - at as u64).map_err(|e| e.to_string())?
        }
        Err(e) => return Err(e.to_string()),
    };
    let dest = out_dir.join("ExeFS");
    std::fs::create_dir_all(&dest).map_err(|e| e.to_string())?;
    let mut written = Vec::new();
    for e in &pfs.entries {
        let name = e.name.trim();
        if name.is_empty() || name.starts_with('.') || name.contains('/') || name.contains('\\') {
            continue;
        }
        let rel = (at as u64)
            .checked_add(e.offset)
            .ok_or("ExeFS décalage d'entrée hors limites")?;
        let len = usize::try_from(e.size).map_err(|_| "ExeFS taille d'entrée hors limites")?;
        let data = read_sec(rel, len)?;
        std::fs::write(dest.join(name), &data).map_err(|err| err.to_string())?;
        written.push(name.to_string());
    }
    Ok(RemoteExeFsReport {
        title_id: h.title_id,
        files: written,
        bytes_fetched: stats.fetched.load(Ordering::Relaxed),
    })
}

/// Result returned by a remote batch item opener.
pub type OpenResult = Result<(Fetch, u64), String>;

/// Run a cover-fetch pass over `items`, returning a TSV log line per item.
/// `<status>` is `icon` (wrote `<out>/<key>.jpg`), `none`, `keys`, `budget` or `failed`. `open` gives the transport of one item and the file's size as the server has it; an error there is that item's failure.
///
/// `cancelled` is looked at before each game and once a game's read has failed: a failure that came with the cancel (the transport stopped mid-read, see
/// [`until_cancelled`] and [`hc_forge_lan::Client::read_range_with_cancel`]) is not that game's answer, so the pass stops there WITHOUT a line for it (the caller reads
/// it again later, as a game the cancel came before). The lines and covers of the games finished before the cancel are kept.
pub fn run_batch(
    items: &[Item],
    keys: Option<&Keys>,
    out: &Path,
    budget: u64,
    cancelled: &dyn Fn() -> bool,
    open: &mut dyn FnMut(&Item) -> OpenResult,
) -> String {
    let mut text = String::new();
    let _ = std::fs::create_dir_all(out);
    for it in items {
        if cancelled() {
            break;
        }
        let line = |status: &str,
                    stats: Option<&Stats>,
                    title: u64,
                    msg: &str,
                    arch: Option<&str>,
                    build: Option<&str>| {
            let (b, r) = stats
                .map(|s| {
                    (
                        s.fetched.load(Ordering::Relaxed),
                        s.requests.load(Ordering::Relaxed),
                    )
                })
                .unwrap_or((0, 0));
            format!(
                "{}\t{status}\t{b}\t{r}\t{title:016X}\t{}\t{}\t{}\n",
                clean(&it.key),
                clean(msg),
                arch.unwrap_or(""),
                build.unwrap_or("")
            )
        };
        if !is_nup(&it.ext) && keys.is_none() {
            text.push_str(&line(
                "keys",
                None,
                0,
                "prod.keys absent : la couverture d'un .nsp, .xci ou .nsz se lit avec",
                None,
                None,
            ));
            continue;
        }
        let (fetch, size) = match open(it) {
            Ok(f) => f,
            Err(e) => {
                text.push_str(&line("failed", None, 0, &e, None, None));
                continue;
            }
        };
        let (reader, stats) = cached(size, budget, fetch);
        let (outcome, arch, build) =
            read_cover_arch_and_build(Box::new(reader), &stats, &it.ext, keys);
        let build = build.as_deref();
        if matches!(outcome, Outcome::Failed(_)) && cancelled() {
            break;
        }
        let l = match outcome {
            Outcome::Icon { jpeg, title_id } => {
                let tmp = out.join(format!("{}.jpg.tmp", it.key));
                let dest = out.join(format!("{}.jpg", it.key));
                match std::fs::write(&tmp, &jpeg).and_then(|_| std::fs::rename(&tmp, &dest)) {
                    Ok(()) => line("icon", Some(&stats), title_id, "", arch, build),
                    Err(e) => {
                        let _ = std::fs::remove_file(&tmp);
                        line(
                            "failed",
                            Some(&stats),
                            title_id,
                            &format!("couverture non écrite : {e}"),
                            arch,
                            build,
                        )
                    }
                }
            }
            Outcome::NoIcon(why) => line("none", Some(&stats), 0, &why, arch, build),
            Outcome::NeedsKeys => line("keys", Some(&stats), 0, "prod.keys requis", None, None),
            Outcome::OverBudget => line(
                "budget",
                Some(&stats),
                0,
                &format!("plus de {budget} octets à lire : couverture générée à la place"),
                None,
                None,
            ),
            Outcome::Failed(why) => line("failed", Some(&stats), 0, &why, None, None),
        };
        text.push_str(&l);
    }
    text
}

/// The error a transport gives for a range it did not read because of the cancel. NOT `ErrorKind::Interrupted`: `read_exact_at` retries that kind, forever here.
fn cancelled_io() -> io::Error {
    io::Error::other("lecture annulée")
}

/// `fetch` that refuses to start a range once `flag` is set: a cancel then costs at most the range under way (and none on the LAN, whose ranged read stops on the
/// flag by itself). The game being read ends as a failure that [`run_batch`] does not report.
fn until_cancelled(
    flag: Arc<AtomicBool>,
    mut fetch: impl FnMut(u64, usize) -> io::Result<Vec<u8>> + Send + 'static,
) -> Fetch {
    Box::new(move |off, len| {
        if flag.load(Ordering::Relaxed) {
            return Err(cancelled_io());
        }
        fetch(off, len)
    })
}

fn load_keys(path: Option<&str>) -> Option<Keys> {
    let p = path.filter(|p| !p.is_empty())?;
    let text = std::fs::read_to_string(p).ok()?;
    Keys::parse(&text).ok().filter(|k| k.has(nca::HEADER_KEY))
}

fn budget_of(b: i64) -> u64 {
    if b <= 0 { DEFAULT_BUDGET } else { b as u64 }
}

/// The caller's cancel flag (an `int` it sets from another thread), read between games (the transports watch it through a [`crate::lan::CancelBridge`]).
///
/// # Safety
/// `cancel` is NULL or points to an `int` that stays valid for the call.
unsafe fn cancel_fn<'a>(cancel: *mut c_int) -> impl Fn() -> bool + 'a {
    let flag = (!cancel.is_null()).then(|| {
        // SAFETY: valid for the call by contract; read atomically.
        unsafe { AtomicI32::from_ptr(cancel) }
    });
    move || flag.is_some_and(|f| f.load(Ordering::Relaxed) != 0)
}

/// Covers of games on a NAS, read in ONE SFTP session (the host key is checked before the password or the key is used, as everywhere in `ibuilder-sftp`).
/// `items` is `key TAB remote path TAB size TAB ext` per line; `keys_path` is the `prod.keys` file or NULL; each cover found is written to `<out_dir>/<key>.jpg`;
/// `budget` is the most bytes read per game (0 or less: 4 MiB). `buf` gets the result lines (see [`run_batch`]); the return value is the length the whole text needs,
/// or `IBUILDER_E_SFTP_HOSTKEY` / `IBUILDER_E_SFTP_AUTH` / `IBUILDER_E_IO` when the session itself could not be opened.
///
/// # Safety
/// The strings are NUL-terminated (`passphrase` and `keys_path` may be NULL); `cancel` is NULL or points to an `int` valid for the call; `buf` is NULL or valid for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_sftp_covers(
    host: *const c_char,
    port: c_int,
    user: *const c_char,
    auth_kind: *const c_char,
    secret: *const c_char,
    passphrase: *const c_char,
    pinned: *const c_char,
    items: *const c_char,
    keys_path: *const c_char,
    out_dir: *const c_char,
    budget: i64,
    cancel: *mut c_int,
    buf: *mut c_char,
    cap: c_int,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: NUL-terminated by contract.
        let (
            Some(host),
            Some(user),
            Some(kind),
            Some(secret),
            Some(pinned),
            Some(items),
            Some(out),
        ) = (
            unsafe { cstr(host) },
            unsafe { cstr(user) },
            unsafe { cstr(auth_kind) },
            unsafe { cstr(secret) },
            unsafe { cstr(pinned) },
            unsafe { cstr(items) },
            unsafe { cstr(out_dir) },
        )
        else {
            return E_BAD_ARG;
        };
        // SAFETY: NULL or NUL-terminated by contract.
        let (passphrase, keys_path) = unsafe { (cstr(passphrase), cstr(keys_path)) };
        let Some(port) = u16::try_from(port).ok().filter(|p| *p != 0) else {
            return E_BAD_ARG;
        };
        let auth = match kind.as_str() {
            "password" => ibuilder_sftp::Auth::password(&secret),
            "key" => ibuilder_sftp::Auth::key(&secret, passphrase.as_deref()),
            _ => return E_BAD_ARG,
        };
        if cap < 0 || (buf.is_null() && cap > 0) {
            return E_BAD_ARG;
        }
        let items = parse_items(&items);
        let keys = load_keys(keys_path.as_deref());
        // SAFETY: `cancel` is valid for the call by contract.
        let cancelled = unsafe { cancel_fn(cancel) };
        let login = ibuilder_sftp::Login {
            host: &host,
            port,
            user: &user,
            auth: &auth,
            pinned: &pinned,
        };
        // nothing to connect for when no game needs the transport
        let needs_session = items.iter().any(|i| is_nup(&i.ext) || keys.is_some());
        let conn = if needs_session && !items.is_empty() {
            match ibuilder_sftp::Connection::open(&login) {
                Ok(c) => Some(c),
                Err(e) => {
                    set_error(format!("NAS {host} : {e}"));
                    return match e {
                        ibuilder_sftp::Error::HostKeyChanged { .. } => super::sftp::E_SFTP_HOSTKEY,
                        ibuilder_sftp::Error::AuthFailed => super::sftp::E_SFTP_AUTH,
                        _ => E_IO,
                    };
                }
            }
        } else {
            None
        };
        let budget = budget_of(budget);
        // SAFETY: `cancel` is valid for the call by contract; the bridge lives until the end of the call, after the last read.
        let bridge = unsafe { crate::lan::CancelBridge::new(cancel) };
        let mut open = |it: &Item| -> Result<(Fetch, u64), String> {
            let conn = conn.as_ref().ok_or("pas de session")?;
            // the transport has no budget of its own: the caching reader counts
            let mut reader = conn
                .reader(&it.remote, u64::MAX)
                .map_err(|e| e.to_string())?;
            let size = reader.size();
            Ok((
                until_cancelled(bridge.shared(), move |off: u64, len: usize| {
                    reader.read_range(off, len).map_err(io::Error::other)
                }),
                size,
            ))
        };
        let text = run_batch(
            &items,
            keys.as_ref(),
            Path::new(&out),
            budget,
            &cancelled,
            &mut open,
        );
        // SAFETY: `buf` is valid for `cap` bytes by contract.
        unsafe { fill(buf, cap, &text) }
    })
}

/// Covers of games on a HyperForge LAN server: `items` is `key TAB title id TAB size TAB ext` per line (the ranged `GET` of the protocol; no login, the protocol has none).
/// Same results as [`ibuilder_sftp_covers`].
///
/// # Safety
/// The strings are NUL-terminated (`keys_path` may be NULL); `cancel` is NULL or points to an `int` valid for the call; `buf` is NULL or valid for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_lan_covers(
    addr: *const c_char,
    items: *const c_char,
    keys_path: *const c_char,
    out_dir: *const c_char,
    budget: i64,
    cancel: *mut c_int,
    buf: *mut c_char,
    cap: c_int,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: NUL-terminated by contract.
        let (Some(addr), Some(items), Some(out)) =
            (unsafe { cstr(addr) }, unsafe { cstr(items) }, unsafe {
                cstr(out_dir)
            })
        else {
            return E_BAD_ARG;
        };
        // SAFETY: NULL or NUL-terminated by contract.
        let keys_path = unsafe { cstr(keys_path) };
        if cap < 0 || (buf.is_null() && cap > 0) {
            return E_BAD_ARG;
        }
        let items = parse_items(&items);
        let keys = load_keys(keys_path.as_deref());
        // SAFETY: `cancel` is valid for the call by contract.
        let cancelled = unsafe { cancel_fn(cancel) };
        let needs_session = items.iter().any(|i| is_nup(&i.ext) || keys.is_some());
        // SAFETY: `cancel` is valid for the call by contract; the bridge lives until the end of the call, after the last read.
        let bridge = unsafe { crate::lan::CancelBridge::new(cancel) };
        let client = if needs_session && !items.is_empty() {
            // the connect (name, TCP, HELLO) stops on the cancel flag as the LAN download's does; a cancelled connect leaves no session, and `run_batch`, which
            // looks at the flag before the first game, returns the empty list
            match hc_forge_lan::Client::connect_with_cancel(
                &addr,
                &hc_forge_lan::ClientOptions::default(),
                bridge.flag(),
            ) {
                Ok(c) => Some(Arc::new(Mutex::new(c))),
                Err(hc_forge_lan::Error::Cancelled) => None,
                Err(e) => {
                    set_error(format!("réseau local {addr}: {e}"));
                    return E_IO;
                }
            }
        } else {
            None
        };
        let mut open = |it: &Item| -> Result<(Fetch, u64), String> {
            let client = client.clone().ok_or("pas de session")?;
            let id = it.remote.clone();
            let flag = bridge.shared();
            Ok((
                until_cancelled(bridge.shared(), move |off: u64, len: usize| {
                    let mut c = client
                        .lock()
                        .map_err(|_| io::Error::other("client verrouillé"))?;
                    // every ranged GET stops on the flag, a DATA frame half received included (the socket is shut down under the read): the session ends there
                    match c.read_range_with_cancel(&id, off, len as u64, &flag) {
                        Ok(b) => Ok(b),
                        Err(hc_forge_lan::Error::Cancelled) => Err(cancelled_io()),
                        Err(e) => Err(io::Error::other(e)),
                    }
                }),
                it.size,
            ))
        };
        let text = run_batch(
            &items,
            keys.as_ref(),
            Path::new(&out),
            budget_of(budget),
            &cancelled,
            &mut open,
        );
        // SAFETY: `buf` is valid for `cap` bytes by contract.
        unsafe { fill(buf, cap, &text) }
    })
}

/// Covers of game files that are in a folder the app can read but that are not copied yet (a share the Files app mounted, an iCloud folder whose file is already on the
/// device): the same reader over positioned reads of the file itself, so only the head is touched (a network share is not copied to be looked at). `items` is
/// `key TAB absolute path TAB size TAB ext` per line; results as [`ibuilder_sftp_covers`]. The caller holds any security scope for the call.
///
/// # Safety
/// The strings are NUL-terminated (`keys_path` may be NULL); `cancel` is NULL or points to an `int` valid for the call; `buf` is NULL or valid for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_local_covers(
    items: *const c_char,
    keys_path: *const c_char,
    out_dir: *const c_char,
    budget: i64,
    cancel: *mut c_int,
    buf: *mut c_char,
    cap: c_int,
) -> c_int {
    use std::os::unix::fs::FileExt;
    guard(E_PANIC, || {
        // SAFETY: NUL-terminated by contract.
        let (Some(items), Some(out)) = (unsafe { cstr(items) }, unsafe { cstr(out_dir) }) else {
            return E_BAD_ARG;
        };
        // SAFETY: NULL or NUL-terminated by contract.
        let keys_path = unsafe { cstr(keys_path) };
        if cap < 0 || (buf.is_null() && cap > 0) {
            return E_BAD_ARG;
        }
        let items = parse_items(&items);
        let keys = load_keys(keys_path.as_deref());
        // SAFETY: `cancel` is valid for the call by contract.
        let cancelled = unsafe { cancel_fn(cancel) };
        // SAFETY: `cancel` is valid for the call by contract; the bridge lives until the end of the call, after the last read.
        let bridge = unsafe { crate::lan::CancelBridge::new(cancel) };
        let mut open = |it: &Item| -> Result<(Fetch, u64), String> {
            let file =
                std::fs::File::open(&it.remote).map_err(|e| format!("lecture impossible : {e}"))?;
            let size = file.metadata().map_err(|e| e.to_string())?.len();
            Ok((
                until_cancelled(bridge.shared(), move |off: u64, len: usize| {
                    let mut b = vec![0u8; len];
                    let mut got = 0;
                    while got < len {
                        let n = file.read_at(&mut b[got..], off + got as u64)?;
                        if n == 0 {
                            break;
                        }
                        got += n;
                    }
                    b.truncate(got);
                    Ok(b)
                }),
                size,
            ))
        };
        let text = run_batch(
            &items,
            keys.as_ref(),
            Path::new(&out),
            budget_of(budget),
            &cancelled,
            &mut open,
        );
        // SAFETY: `buf` is valid for `cap` bytes by contract.
        unsafe { fill(buf, cap, &text) }
    })
}
