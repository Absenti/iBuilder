//! A game file the app cannot use as it arrived, made usable once, beside it (`ibuilder_import_normalize`):
//!
//! * a `.zip`, `.7z` or `.rar` (multi-volume too): its game files are extracted, flat, into the archive's folder; its other
//!   files (updates packed again, mods, cheats, saves) go, with their folders, to `Autres fichiers/<archive>/` beside that
//!   folder, since the caller removes the archive once it is unpacked;
//! * a `.nsz` with solid entries, a `.xcz`, a split dump: [`hc_vfs::repack`].
//!
//! The archives are read by the system's libarchive (`/usr/lib/libarchive.2.dylib`), opened with `dlopen` at the first use: no
//! link flag in the app project, and an app without it says so instead of failing to load. An encrypted member is refused.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicI32, Ordering};

use hc_vfs::repack;

use crate::{E_BAD_ARG, E_CANCELLED, E_IO, E_PANIC, cstr, fill, guard, set_error};

/// What is taken out of an archive into the games folder (the rest goes to [`OTHERS_DIR`]).
const GAME_EXTS: [&str; 6] = ["nsp", "xci", "nsz", "xcz", "ncz", "nup"];
/// Free space kept beyond an extracted member.
const MARGIN: u64 = 256 << 20;
/// Where the other files of an archive go: beside the archive's folder (the games one), where the Files app shows it.
pub const OTHERS_DIR: &str = "Autres fichiers";

/// What [`unpack`] made of an archive.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Unpacked {
    /// The game files, in the archive's folder.
    pub made: Vec<PathBuf>,
    /// The folder the archive's other files were written to; `None` when it holds none.
    pub others: Option<PathBuf>,
    /// Why some of the other files could not be written: the archive holds the only copy, the caller keeps it.
    pub kept: Option<String>,
}

type Arch = *mut c_void;
type Entry = *mut c_void;

struct Lib {
    read_new: unsafe extern "C" fn() -> Arch,
    support_format_all: unsafe extern "C" fn(Arch) -> c_int,
    support_filter_all: unsafe extern "C" fn(Arch) -> c_int,
    open_filenames: unsafe extern "C" fn(Arch, *const *const c_char, usize) -> c_int,
    next_header: unsafe extern "C" fn(Arch, *mut Entry) -> c_int,
    read_data: unsafe extern "C" fn(Arch, *mut c_void, usize) -> isize,
    data_skip: unsafe extern "C" fn(Arch) -> c_int,
    error_string: unsafe extern "C" fn(Arch) -> *const c_char,
    read_free: unsafe extern "C" fn(Arch) -> c_int,
    entry_pathname: unsafe extern "C" fn(Entry) -> *const c_char,
    entry_size: unsafe extern "C" fn(Entry) -> i64,
    entry_size_is_set: unsafe extern "C" fn(Entry) -> c_int,
    entry_filetype: unsafe extern "C" fn(Entry) -> u16,
    entry_is_encrypted: unsafe extern "C" fn(Entry) -> c_int,
}

// libarchive's status codes
const ARCHIVE_EOF: c_int = 1;
const ARCHIVE_OK: c_int = 0;
const ARCHIVE_WARN: c_int = -20;
const AE_IFREG: u16 = 0o100000;
const AE_IFMT: u16 = 0o170000;

// `sym!` transmutes to the type of the `Lib` field it fills: the annotation is that field's declaration.
#[allow(clippy::missing_transmute_annotations)]
fn lib() -> Result<&'static Lib, String> {
    static LIB: OnceLock<Result<Lib, String>> = OnceLock::new();
    LIB.get_or_init(|| {
        // SAFETY: dlopen/dlsym with NUL-terminated names; each symbol is cast to the signature libarchive's archive.h gives it.
        unsafe {
            let h = [
                "/usr/lib/libarchive.2.dylib",
                "libarchive.2.dylib",
                "libarchive.so.13",
            ]
            .iter()
            .map(|n| CString::new(*n).unwrap())
            .map(|n| libc::dlopen(n.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL))
            .find(|h| !h.is_null())
            .ok_or_else(|| "libarchive introuvable sur cet appareil".to_string())?;
            macro_rules! sym {
                ($name:literal) => {{
                    let n = CString::new($name).unwrap();
                    let p = libc::dlsym(h, n.as_ptr());
                    if p.is_null() {
                        return Err(format!("libarchive : symbole {} absent", $name));
                    }
                    std::mem::transmute::<*mut c_void, _>(p)
                }};
            }
            Ok(Lib {
                read_new: sym!("archive_read_new"),
                support_format_all: sym!("archive_read_support_format_all"),
                support_filter_all: sym!("archive_read_support_filter_all"),
                open_filenames: sym!("archive_read_open_filenames"),
                next_header: sym!("archive_read_next_header"),
                read_data: sym!("archive_read_data"),
                data_skip: sym!("archive_read_data_skip"),
                error_string: sym!("archive_error_string"),
                read_free: sym!("archive_read_free"),
                entry_pathname: sym!("archive_entry_pathname"),
                entry_size: sym!("archive_entry_size"),
                entry_size_is_set: sym!("archive_entry_size_is_set"),
                entry_filetype: sym!("archive_entry_filetype"),
                entry_is_encrypted: sym!("archive_entry_is_encrypted"),
            })
        }
    })
    .as_ref()
    .map_err(|e| e.clone())
}

/// The volume set `path` starts, when it is an archive (its first volume): `x.zip`, `x.7z`, `x.rar` (with `x.r00`, `x.r01`…
/// when its header says it is cut that way), `x.part1.rar` (with `x.part2.rar`…), `x.7z.001` / `x.zip.001` (with `.002`…).
/// A later volume (`x.part2.rar`, `x.7z.002`) is `None`: the first one stands for the set.
pub fn archive_volumes(path: &Path) -> Option<Vec<PathBuf>> {
    let name = path.file_name()?.to_str()?;
    let lower = name.to_ascii_lowercase();
    let parent = path.parent()?;
    let here: Vec<String> = fs::read_dir(parent)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    // `Game.rar` and `GAME.rar` in one folder are two archives: each then takes only the volumes spelled as its own
    let twin = here
        .iter()
        .any(|n| n != name && n.eq_ignore_ascii_case(name));
    // `Game.Part2.RAR` beside `Game.part1.rar`: the iPhone's APFS is case-sensitive
    let volume = |stem: &str, wanted: String| {
        here.iter()
            .filter(|n| n.eq_ignore_ascii_case(&wanted) && (!twin || n.starts_with(stem)))
            .filter(|n| parent.join(n).is_file())
            .max_by_key(|n| **n == wanted)
            .map(|n| parent.join(n))
    };
    let numbered = |stem: &str, first: u32, fmt: &dyn Fn(&str, u32) -> String| {
        let mut v = Vec::new();
        for i in first.. {
            let Some(p) = volume(stem, fmt(stem, i)) else {
                break;
            };
            v.push(p);
        }
        v
    };
    // x.part1.rar / x.part01.rar
    if let Some(base) = lower.strip_suffix(".rar") {
        if let Some((stem, num)) = base.rsplit_once(".part")
            && !num.is_empty()
            && num.bytes().all(|b| b.is_ascii_digit())
        {
            let n: u32 = num.parse().ok()?;
            if n != 1 {
                return None;
            }
            let width = num.len();
            let stem = &name[..stem.len()];
            let v = numbered(stem, 1, &|s, i| format!("{s}.part{i:0width$}.rar"));
            return (!v.is_empty()).then_some(v);
        }
        // RAR's older naming, which scene releases use: x.rar, x.r00 … x.r99, x.s00 …  Only the headers tell those volumes from files that merely share the
        // name, and every file listed here is removed once unpacked: a lone x.rar takes nothing beside it, and the set ends at the volume that says no other
        // follows, so that what an earlier, longer set left behind is neither read nor removed
        let stem = &name[..base.len()];
        let mut v = vec![path.to_path_buf()];
        let mut more = old_rar_volume(path);
        for i in 0..900u32 {
            if more != Some(true) {
                break;
            }
            let letter = char::from(b'r' + (i / 100) as u8);
            let Some(next) = volume(stem, format!("{stem}.{letter}{:02}", i % 100)) else {
                break;
            };
            more = old_rar_volume(&next);
            if more.is_none() {
                break;
            }
            v.push(next);
        }
        return Some(v);
    }
    if lower.ends_with(".zip") || lower.ends_with(".7z") {
        return Some(vec![path.to_path_buf()]);
    }
    // x.7z.001 / x.zip.001
    let (base, num) = lower.rsplit_once('.')?;
    if num.len() == 3
        && num.bytes().all(|b| b.is_ascii_digit())
        && (base.ends_with(".7z") || base.ends_with(".zip"))
    {
        if num != "001" {
            return None;
        }
        let stem = &name[..base.len()];
        return Some(numbered(stem, 1, &|s, i| format!("{s}.{i:03}")));
    }
    None
}

/// What the headers of a RAR 4 volume with the older naming say: `None` when `path` is not one (another format, an archive in
/// one file, `.partN` naming), else whether another volume follows it.
fn old_rar_volume(path: &Path) -> Option<bool> {
    const SIGNATURE: &[u8] = b"Rar!\x1a\x07\x00";
    const VOLUME: u16 = 0x0001;
    const NEW_NAMING: u16 = 0x0010;
    const ENCRYPTED_HEADERS: u16 = 0x0080;
    let mut f = fs::File::open(path).ok()?;
    let mut head = [0u8; 14];
    f.read_exact(&mut head).ok()?;
    let le16 = |b: &[u8]| u16::from_le_bytes([b[0], b[1]]);
    let le32 = |b: &[u8]| u64::from(u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    // the archive's own header follows the signature: CRC, type 0x73, flags, size
    let (flags, size) = (le16(&head[10..]), le16(&head[12..]));
    if !head.starts_with(SIGNATURE)
        || head[9] != 0x73
        || flags & VOLUME == 0
        || flags & NEW_NAMING != 0
    {
        return None;
    }
    if flags & ENCRYPTED_HEADERS != 0 {
        return Some(true);
    }
    // block by block to the end-of-archive one, whose first flag says that the set goes on.  A volume without it (very old
    // archives, a cut file) may be followed
    let mut at = SIGNATURE.len() as u64 + u64::from(size);
    loop {
        let mut block = [0u8; 7];
        if f.seek(SeekFrom::Start(at)).is_err() || f.read_exact(&mut block).is_err() {
            return Some(true);
        }
        let (kind, flags, size) = (block[2], le16(&block[3..]), le16(&block[5..]));
        if kind == 0x7b {
            return Some(flags & 1 != 0);
        }
        if size < 7 {
            return Some(true);
        }
        // data after the header: a file's or a sub-block's packed size (64 bits for a large one), else the long-block size
        let mut data = 0;
        if flags & 0x8000 != 0 || kind == 0x74 || kind == 0x7a {
            let mut low = [0u8; 4];
            if f.read_exact(&mut low).is_err() {
                return Some(true);
            }
            data = le32(&low);
            if (kind == 0x74 || kind == 0x7a) && flags & 0x0100 != 0 {
                let mut high = [0u8; 4];
                if f.seek(SeekFrom::Start(at + 32)).is_err() || f.read_exact(&mut high).is_err() {
                    return Some(true);
                }
                data |= le32(&high) << 32;
            }
        }
        let Some(next) = at
            .checked_add(u64::from(size))
            .and_then(|n| n.checked_add(data))
        else {
            return Some(true);
        };
        at = next;
    }
}

/// Whether `name` is a member worth taking out of an archive: a game container or a part of a split one.
fn wanted(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let ext = Path::new(&lower)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("");
    if GAME_EXTS.contains(&ext) {
        return true;
    }
    // .xc0 .xc1 … / .ns0 … / game.xci.00 …
    if (ext.starts_with("xc") || ext.starts_with("ns"))
        && ext.len() > 2
        && ext[2..].bytes().all(|b| b.is_ascii_digit())
    {
        return true;
    }
    ext.len() >= 2
        && ext.bytes().all(|b| b.is_ascii_digit())
        && Path::new(
            Path::new(&lower)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(""),
        )
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| GAME_EXTS.contains(&e))
}

/// The name a member of an archive is written under: its own, without the folders. A dump split for FAT32 as a folder (`Game.nsp/00`, `Game.nsp/01`) keeps the folder's name in its parts'
/// (`Game.nsp.00`, the other form of the same split, joined afterwards): by its own name alone a part is nothing, and was left out, then lost with the archive when another game came out of it.
fn member_name(path: &str) -> String {
    let mut parts = path.rsplit(['/', '\\']);
    let file = parts.next().unwrap_or("");
    if (2..=3).contains(&file.len())
        && file.bytes().all(|b| b.is_ascii_digit())
        && let Some(folder) = parts.next()
        && [".nsp", ".xci"]
            .iter()
            .any(|e| folder.len() > e.len() && folder.to_ascii_lowercase().ends_with(e))
    {
        return format!("{folder}.{file}");
    }
    file.to_string()
}

/// The room the app counts on everywhere, what iOS clears on demand included (`ibuilder_pipeline::sys::free_bytes`): by `statvfs` alone, a file that fits was refused on a phone whose Settings
/// say 100 GB free. `None` when it cannot be told: no refusal then.
fn free_bytes(dir: &Path) -> Option<u64> {
    u64::try_from(ibuilder_pipeline::sys::free_bytes(dir)).ok()
}

/// A name not taken yet in `dir`: `name`, else `name (2)`…
fn free_name(dir: &Path, name: &str) -> PathBuf {
    let p = dir.join(name);
    if !p.exists() {
        return p;
    }
    let (stem, ext) = split_stem_suffix(name);
    (2..)
        .map(|i| dir.join(format!("{stem} ({i}){ext}")))
        .find(|p| !p.exists())
        .unwrap()
}

/// `name` cut where ` (n)` goes: before a split/volume suffix kept whole (`Game.nsp.00`, `Game.7z.001`,
/// `Game.part2.rar`), else before the last extension; no extension gives an empty suffix (same rule as
/// `GamesFolder.splitStemAndSuffix`).
fn split_stem_suffix(name: &str) -> (&str, &str) {
    let Some(dot) = name.rfind('.') else {
        return (name, "");
    };
    let (stem, ext) = (&name[..dot], name[dot + 1..].to_ascii_lowercase());
    if let Some(dot2) = stem.rfind('.') {
        let prev = stem[dot2 + 1..].to_ascii_lowercase();
        let numeric = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        let split =
            ["nsp", "xci", "nsz", "xcz", "7z", "zip"].contains(&prev.as_str()) && numeric(&ext);
        let rar = ext == "rar" && prev.len() > 4 && prev.starts_with("part") && numeric(&prev[4..]);
        if split || rar {
            return (&name[..dot2], &name[dot2..]);
        }
    }
    (stem, &name[dot..])
}

/// What a computer leaves in an archive and nobody misses.
fn left_out(path: &str) -> bool {
    let mut parts = path.rsplit(['/', '\\']);
    let name = parts.next().unwrap_or("").to_ascii_lowercase();
    path.split(['/', '\\']).any(|s| s == "__MACOSX")
        || name.starts_with("._")
        || [".ds_store", "thumbs.db", "desktop.ini"].contains(&name.as_str())
        || [".url", ".nfo", ".sfv"].iter().any(|e| name.ends_with(e))
}

/// One name of a member's path made safe to create: no control character, nothing that leaves the folder (`None`), short enough for the file system
/// (the extension kept).
fn safe_segment(s: &str) -> Option<String> {
    let s: String = s
        .chars()
        .map(|c| if c.is_control() || c == ':' { '_' } else { c })
        .collect();
    if s.is_empty() || s == "." || s == ".." {
        return None;
    }
    if s.len() <= 240 {
        return Some(s);
    }
    let ext = s
        .rfind('.')
        .map(|i| &s[i..])
        .filter(|e| e.len() <= 16)
        .unwrap_or("");
    let mut cut = 240 - ext.len();
    while !s.is_char_boundary(cut) {
        cut -= 1;
    }
    Some(format!("{}{ext}", &s[..cut]))
}

/// A folder name not taken yet in `dir`: `name<suffix>`, else `name (2)<suffix>`… (a folder's name has no extension to keep).
fn free_folder(dir: &Path, name: &str, suffix: &str) -> PathBuf {
    let p = dir.join(format!("{name}{suffix}"));
    if !p.exists() {
        return p;
    }
    (2..)
        .map(|i| dir.join(format!("{name} ({i}){suffix}")))
        .find(|p| !p.exists())
        .unwrap()
}

struct Reader<'a> {
    l: &'a Lib,
    a: Arch,
}

impl Drop for Reader<'_> {
    fn drop(&mut self) {
        // SAFETY: `a` came from archive_read_new and is freed once.
        unsafe { (self.l.read_free)(self.a) };
    }
}

impl Reader<'_> {
    fn err(&self, what: &str) -> String {
        // SAFETY: the handle is live; the string is libarchive's own, copied at once.
        let p = unsafe { (self.l.error_string)(self.a) };
        let why = if p.is_null() {
            "erreur inconnue".into()
        } else {
            unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
        };
        format!("{what} : {why}")
    }
}

/// Extracts the game members of the archive whose volumes are `volumes` into `dest` (flat), and its other files into
/// [`OTHERS_DIR`]. Everything is written to `.part` names and renamed once whole. `progress(done, total)` returns
/// `false` to cancel. On cancel or error everything written so far is removed again. A failure of the other files
/// alone leaves the games out and says so ([`Unpacked::kept`]).
pub fn unpack(
    volumes: &[PathBuf],
    dest: &Path,
    progress: &mut dyn FnMut(u64, u64) -> bool,
) -> Result<Unpacked, String> {
    match pass(volumes, dest, progress, true) {
        Ok(done) => Ok(done),
        // the other files may be the cause (they took the room a later game needed, or reading a damaged one broke the archive's
        // reading): the games once more on their own, the archive staying. Only then: a second reading of a game that is damaged by
        // itself takes as long as the first and ends the same way
        Err((why, true)) if why != CANCELLED && why != NO_GAME => {
            let mut done = pass(volumes, dest, progress, false).map_err(|(e, _)| e)?;
            done.kept = Some(why);
            Ok(done)
        }
        Err((why, _)) => Err(why),
    }
}

/// The other files of one archive, written into a `.part` folder of `dest` made at the first of them.
#[derive(Default)]
struct Others {
    stage: Option<PathBuf>,
    /// bytes of room left at the last look, less what was written since: a mod is thousands of small files
    room: Option<u64>,
    /// bytes written so far
    written: u64,
    /// why they stay in the archive (none is written from then on)
    failed: Option<String>,
}

impl Others {
    fn give_up(&mut self, why: String) {
        if let Some(stage) = self.stage.take() {
            let _ = fs::remove_dir_all(stage);
        }
        self.failed = Some(why);
    }

    /// Writes the member libarchive is on, under its own folders.  `Err` only for a cancel: any other failure is kept in `failed`.
    #[allow(clippy::too_many_arguments)]
    fn take(
        &mut self,
        r: &Reader,
        e: Entry,
        path: &str,
        dest: &Path,
        name: &str,
        buf: &mut [u8],
        count: &mut dyn FnMut(u64) -> bool,
    ) -> Result<(), String> {
        match self.write(r, e, path, dest, name, buf, count) {
            Err(why) if why == CANCELLED => Err(why),
            Err(why) => {
                self.give_up(why);
                Ok(())
            }
            Ok(()) => Ok(()),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn write(
        &mut self,
        r: &Reader,
        e: Entry,
        path: &str,
        dest: &Path,
        name: &str,
        buf: &mut [u8],
        count: &mut dyn FnMut(u64) -> bool,
    ) -> Result<(), String> {
        let l = r.l;
        let mut names: Vec<String> = path.split(['/', '\\']).filter_map(safe_segment).collect();
        let Some(file) = names.pop() else {
            return Err("un fichier au nom illisible".into());
        };
        // SAFETY: `e` is the live entry of the last header.
        if unsafe { (l.entry_is_encrypted)(e) } > 0 {
            return Err(format!("{file} : membre chiffré (mot de passe)"));
        }
        // SAFETY: as above.
        let expected = (unsafe { (l.entry_size_is_set)(e) } != 0)
            .then(|| unsafe { (l.entry_size)(e) }.max(0) as u64);
        let size = expected.unwrap_or(0);
        if self.room.is_none_or(|room| size + MARGIN > room) {
            self.room = free_bytes(dest);
            if let Some(free) = self.room
                && size + MARGIN > free
            {
                return Err(format!(
                    "{file} : {} Go nécessaires, {} Go libres",
                    (size + MARGIN).div_ceil(1 << 30),
                    free >> 30
                ));
            }
        }
        let fail = |e: std::io::Error| format!("{file} : {e}");
        let mut dir = match &self.stage {
            Some(stage) => stage.clone(),
            None => {
                let stage = free_folder(dest, name, ".autres.part");
                fs::create_dir(&stage).map_err(fail)?;
                self.stage = Some(stage.clone());
                stage
            }
        };
        dir.extend(&names);
        fs::create_dir_all(&dir).map_err(fail)?;
        let mut f = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(free_name(&dir, &file))
            .map_err(fail)?;
        let mut written: u64 = 0;
        loop {
            // SAFETY: `buf` is valid for its length; libarchive writes at most that many bytes.
            let n = unsafe { (l.read_data)(r.a, buf.as_mut_ptr() as *mut c_void, buf.len()) };
            if n == 0 {
                break;
            }
            if n < 0 {
                return Err(r.err(&file));
            }
            f.write_all(&buf[..n as usize]).map_err(fail)?;
            written += n as u64;
            if !count(n as u64) {
                return Err(CANCELLED.into());
            }
        }
        check_entry_size(&file, expected, written)?;
        // plain fsync: a full one (`sync_all`) for each of thousands of files takes minutes; the one at the end flushes the drive
        // SAFETY: the descriptor of the open `f`.
        if unsafe { libc::fsync(std::os::fd::AsRawFd::as_raw_fd(&f)) } != 0 {
            return Err(fail(std::io::Error::last_os_error()));
        }
        self.room = self.room.map(|room| room.saturating_sub(written));
        self.written += written.div_ceil(4096) * 4096; // what it takes of the drive: a mod is thousands of small files
        Ok(())
    }

    /// Renames the staging folder to its place; the folder made, `None` when there is none (or it could not be moved).
    fn publish(&mut self, dest: &Path, name: &str) -> Option<PathBuf> {
        let stage = self.stage.clone()?;
        let moved = (|| {
            let root = dest
                .parent()
                .ok_or_else(|| std::io::Error::other("dossier inconnu"))?
                .join(OTHERS_DIR);
            fs::create_dir_all(&root)?;
            fs::File::open(&stage)?.sync_all()?;
            let out = free_folder(&root, name, "");
            fs::rename(&stage, &out)?;
            Ok::<_, std::io::Error>(out)
        })();
        match moved {
            Ok(out) => {
                self.stage = None;
                Some(out)
            }
            Err(e) => {
                self.give_up(format!("{OTHERS_DIR} : {e}"));
                None
            }
        }
    }
}

impl Drop for Others {
    /// What was not published (an error, a cancel) leaves nothing behind.
    fn drop(&mut self) {
        if let Some(stage) = self.stage.take() {
            let _ = fs::remove_dir_all(stage);
        }
    }
}

/// A write that found no room left: the bytes that were still to come. `None`: another error.
fn no_room_left(e: &std::io::Error, to_come: u64) -> Option<u64> {
    (e.raw_os_error() == Some(libc::ENOSPC)).then_some(to_come)
}

/// One reading of the archive; the error says whether the other files can be its cause.
fn pass(
    volumes: &[PathBuf],
    dest: &Path,
    progress: &mut dyn FnMut(u64, u64) -> bool,
    take_others: bool,
) -> Result<Unpacked, (String, bool)> {
    let mut others = Others::default();
    let mut short = None;
    read(
        volumes,
        dest,
        progress,
        take_others,
        &mut others,
        &mut short,
    )
    .map_err(|why| {
        // one of them could not be read or written (libarchive's reading can be lost with it), or those written took the room that lacked: a readme beside a game that is too big did not
        let blame = others.failed.is_some()
            || short.is_some_and(|bytes| others.written > 0 && others.written >= bytes);
        (why, blame)
    })
}

fn read(
    volumes: &[PathBuf],
    dest: &Path,
    progress: &mut dyn FnMut(u64, u64) -> bool,
    take_others: bool,
    others: &mut Others,
    short: &mut Option<u64>,
) -> Result<Unpacked, String> {
    let l = lib()?;
    // the archive's name without its extension or volume suffix: what its other files are filed under
    let name = volumes
        .first()
        .and_then(|v| v.file_name()?.to_str())
        .map(|n| split_stem_suffix(n).0)
        .and_then(safe_segment)
        .unwrap_or_else(|| "archive".into());
    let total: u64 = volumes
        .iter()
        .filter_map(|v| fs::metadata(v).ok())
        .map(|m| m.len())
        .sum();
    let names: Vec<CString> = volumes
        .iter()
        .map(|v| {
            CString::new(v.as_os_str().as_encoded_bytes())
                .map_err(|_| "nom de fichier invalide".to_string())
        })
        .collect::<Result<_, _>>()?;
    let mut ptrs: Vec<*const c_char> = names.iter().map(|c| c.as_ptr()).collect();
    ptrs.push(std::ptr::null());
    // SAFETY: libarchive's documented sequence: new, enable readers, open, then headers and data; freed by Reader's drop.
    let r = Reader {
        l,
        a: unsafe { (l.read_new)() },
    };
    if r.a.is_null() {
        return Err("libarchive : archive_read_new a échoué".into());
    }
    unsafe {
        (l.support_format_all)(r.a);
        (l.support_filter_all)(r.a);
        if (l.open_filenames)(r.a, ptrs.as_ptr(), 1 << 20) != ARCHIVE_OK {
            return Err(r.err("ouverture de l'archive"));
        }
    }
    let mut made: Vec<PathBuf> = Vec::new();
    let cleanup_made = |made: &[PathBuf]| {
        for p in made {
            let _ = fs::remove_file(p);
        }
    };
    // Stage every member as `.part` until the entire archive finishes cleanly, then rename them
    // all at the end (C2-C-2.14: a SIGKILL partway through a multi-file archive must not leave
    // earlier members already renamed, which would create `… (2).nsp` duplicates on retry).
    let mut staged: Vec<(PathBuf, PathBuf)> = Vec::new();
    let cleanup_staged = |items: &[(PathBuf, PathBuf)]| {
        for (part, _) in items {
            let _ = fs::remove_file(part);
        }
    };
    let mut buf = vec![0u8; 4 << 20];
    let mut done = 0u64;
    loop {
        let mut e: Entry = std::ptr::null_mut();
        // SAFETY: live handle; `e` is owned by libarchive until the next header.
        let rc = unsafe { (l.next_header)(r.a, &mut e) };
        if rc == ARCHIVE_EOF {
            break;
        }
        if rc != ARCHIVE_OK && rc != ARCHIVE_WARN {
            cleanup_staged(&staged);
            return Err(r.err("lecture de l'archive"));
        }
        let path = unsafe { (l.entry_pathname)(e) };
        let path = if path.is_null() {
            String::new()
        } else {
            unsafe { CStr::from_ptr(path) }
                .to_string_lossy()
                .into_owned()
        };
        let file = member_name(&path);
        let regular = unsafe { (l.entry_filetype)(e) } & AE_IFMT == AE_IFREG;
        if !regular {
            unsafe { (l.data_skip)(r.a) };
            continue;
        }
        if file.is_empty() || file.starts_with("._") || !wanted(&file) {
            if take_others && others.failed.is_none() && !left_out(&path) {
                let mut count = |n: u64| {
                    done = (done + n).min(total.max(1));
                    progress(done, total.max(1))
                };
                if let Err(msg) = others.take(&r, e, &path, dest, &name, &mut buf, &mut count) {
                    cleanup_staged(&staged);
                    return Err(msg);
                }
            } else {
                unsafe { (l.data_skip)(r.a) };
            }
            continue;
        }
        if unsafe { (l.entry_is_encrypted)(e) } > 0 {
            cleanup_staged(&staged);
            return Err(format!(
                "{file} : membre chiffré (mot de passe), non pris en charge"
            ));
        }
        let expected_size = if unsafe { (l.entry_size_is_set)(e) } != 0 {
            let size = unsafe { (l.entry_size)(e) }.max(0) as u64;
            if let Some(free) = free_bytes(dest)
                && size + MARGIN > free
            {
                *short = Some(size + MARGIN - free);
                cleanup_staged(&staged);
                return Err(format!(
                    "{file} : {} Go nécessaires, {} Go libres",
                    (size + MARGIN).div_ceil(1 << 30),
                    free >> 30
                ));
            }
            Some(size)
        } else {
            None
        };
        let out = {
            let mut candidate = free_name(dest, &file);
            if staged.iter().any(|(_, o)| o == &candidate) {
                let (stem, ext) = split_stem_suffix(&file);
                if let Some(p) = (2..)
                    .map(|n| dest.join(format!("{stem} ({n}){ext}")))
                    .find(|p| !p.exists() && !staged.iter().any(|(_, o)| o == p))
                {
                    candidate = p;
                }
            }
            candidate
        };
        let mut part_name = out.as_os_str().to_owned();
        part_name.push(".part");
        let part = PathBuf::from(part_name);
        let mut f = match OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&part)
        {
            Ok(f) => f,
            Err(e) => {
                *short = no_room_left(&e, expected_size.unwrap_or(0));
                cleanup_staged(&staged);
                return Err(format!("{file} : {e}"));
            }
        };
        let fail = |msg: String, items: &[(PathBuf, PathBuf)]| {
            let _ = fs::remove_file(&part);
            cleanup_staged(items);
            msg
        };
        let mut written: u64 = 0;
        loop {
            // SAFETY: `buf` is valid for its length; libarchive writes at most that many bytes.
            let n = unsafe { (l.read_data)(r.a, buf.as_mut_ptr() as *mut c_void, buf.len()) };
            if n == 0 {
                break;
            }
            if n < 0 {
                return Err(fail(r.err(&file), &staged));
            }
            if let Err(e) = f.write_all(&buf[..n as usize]) {
                *short = no_room_left(&e, expected_size.unwrap_or(0).saturating_sub(written));
                return Err(fail(format!("{file} : {e}"), &staged));
            }
            written += n as u64;
            // the compressed side is what `total` measures: a member's share of it is unknown, the bar moves by output
            done = (done + n as u64).min(total.max(1));
            if !progress(done, total.max(1)) {
                drop(f);
                return Err(fail(CANCELLED.into(), &staged));
            }
        }
        if let Err(msg) = check_entry_size(&file, expected_size, written) {
            drop(f);
            return Err(fail(msg, &staged));
        }
        if let Err(e) = f.sync_all() {
            *short = no_room_left(&e, 0);
            return Err(fail(format!("{file} : {e}"), &staged));
        }
        drop(f);
        staged.push((part, out));
    }
    if staged.is_empty() {
        return Err(NO_GAME.into());
    }
    let published = others.publish(dest, &name);
    for (idx, (part, out)) in staged.iter().enumerate() {
        if let Err(e) = fs::rename(part, out) {
            cleanup_staged(&staged[idx..]);
            cleanup_made(&made);
            if let Some(dir) = &published {
                let _ = fs::remove_dir_all(dir);
            }
            return Err(format!(
                "{} : {e}",
                out.file_name().unwrap_or_default().to_string_lossy()
            ));
        }
        made.push(out.clone());
    }
    Ok(Unpacked {
        made,
        others: published,
        kept: others.failed.take(),
    })
}

const CANCELLED: &str = "annulé";
const NO_GAME: &str = "aucun jeu (.nsp, .xci, .nsz, .xcz, .nup) dans cette archive";

/// Refuses a truncated archive entry when libarchive knows its expected size (e.g. a multi-volume RAR missing its
/// trailing volume, where `archive_read_data` returns `0` before the member finishes).
fn check_entry_size(file: &str, expected: Option<u64>, written: u64) -> Result<(), String> {
    if let Some(exp) = expected
        && written != exp
    {
        return Err(format!(
            "{file} : archive incomplète ({written} octets extraits sur {exp}, volume manquant ou fichier tronqué)"
        ));
    }
    Ok(())
}

/// What `path` needs, carried out: the files made (empty: nothing to do) and the sources they replace (every volume, every
/// part, or the split folder itself), which the caller may remove once it accepts the output, unless [`Unpacked::kept`] says why not.
pub fn normalize(
    path: &Path,
    progress: &mut dyn FnMut(u64, u64) -> bool,
) -> Result<(Unpacked, Vec<PathBuf>), String> {
    if path.is_file()
        && let Some(vols) = archive_volumes(path)
    {
        let dest = path.parent().ok_or("dossier inconnu")?;
        return unpack(&vols, dest, progress).map(|done| (done, vols));
    }
    let plan = repack::plan(path).map_err(|e| e.to_string())?;
    let Some(out) = repack::output_path(path, &plan) else {
        return Ok((Unpacked::default(), Vec::new()));
    };
    if out.exists() {
        return Err(format!("{} existe déjà", out.display()));
    }
    let sources = match &plan {
        repack::Plan::Join { parts, .. } if path.is_file() => parts.clone(),
        _ => vec![path.to_path_buf()],
    };
    // the output is about the size of what it replaces (a joined dump exactly, a re-cut .nsz within a few %)
    let need: u64 = match &plan {
        repack::Plan::Join { parts, .. } => parts
            .iter()
            .filter_map(|p| fs::metadata(p).ok())
            .map(|m| m.len())
            .sum(),
        repack::Plan::PackNcaDir { files, .. } => files
            .iter()
            .filter_map(|p| fs::metadata(p).ok())
            .map(|m| m.len())
            .sum(),
        _ => fs::metadata(path).map(|m| m.len()).unwrap_or(0),
    };
    let dir = out.parent().ok_or("dossier inconnu")?;
    if let Some(free) = free_bytes(dir)
        && free < need + MARGIN
    {
        return Err(format!(
            "espace insuffisant : {} Mo nécessaires, {} Mo libres",
            (need + MARGIN) >> 20,
            free >> 20
        ));
    }
    let mut p = |d: u64, t: u64| progress(d, t);
    match repack::run(path, &plan, &out, &mut p) {
        Ok(_) => Ok((
            Unpacked {
                made: vec![out],
                ..Unpacked::default()
            },
            sources,
        )),
        Err(repack::Error::Cancelled) => Err(CANCELLED.into()),
        Err(e) => Err(e.to_string()),
    }
}

/// Progress callback of `ibuilder_import_normalize`: `fraction` in 0..1.
pub type ProgressFn = unsafe extern "C" fn(user: *mut c_void, fraction: f64);

/// `ibuilder_import_normalize`: see ibuilder.h.
///
/// # Safety
/// `path` is NUL-terminated; `cancel` is NULL or a 4-byte aligned `int` valid for the call; `progress` NULL or callable
/// with `user`; `buf` NULL or valid for `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ibuilder_import_normalize(
    path: *const c_char,
    cancel: *mut c_int,
    progress: Option<ProgressFn>,
    user: *mut c_void,
    buf: *mut c_char,
    cap: c_int,
) -> c_int {
    guard(E_PANIC, || {
        // SAFETY: NUL-terminated by contract.
        let Some(path) = (unsafe { cstr(path) }) else {
            return E_BAD_ARG;
        };
        if cap < 0 || (buf.is_null() && cap > 0) {
            return E_BAD_ARG;
        }
        let user = user as usize;
        let mut last = -1.0f64;
        let mut tick = |done: u64, total: u64| {
            // SAFETY: valid and aligned by contract; written by the caller from another thread.
            if !cancel.is_null()
                && unsafe { AtomicI32::from_ptr(cancel) }.load(Ordering::Relaxed) != 0
            {
                return false;
            }
            if let Some(cb) = progress {
                let f = if total == 0 {
                    0.0
                } else {
                    done as f64 / total as f64
                };
                if f - last >= 0.005 || f >= 1.0 {
                    last = f;
                    // SAFETY: the caller's callback and its own pointer.
                    unsafe { cb(user as *mut c_void, f.clamp(0.0, 1.0)) };
                }
            }
            true
        };
        match normalize(Path::new(&path), &mut tick) {
            Ok((done, sources)) => {
                let Unpacked { made, others, kept } = done;
                let undo = || {
                    for p in &made {
                        let _ = fs::remove_file(p);
                    }
                    if let Some(dir) = &others {
                        let _ = fs::remove_dir_all(dir);
                    }
                };
                // one path per line: a name holding a line break would forge a `- <path>` line Swift deletes
                if made
                    .iter()
                    .chain(&sources)
                    .chain(&others)
                    .any(|p| p.as_os_str().as_encoded_bytes().contains(&b'\n'))
                {
                    undo();
                    let msg =
                        "nom de fichier avec un retour à la ligne : import refusé".to_string();
                    set_error(format!("import : {msg}"));
                    // SAFETY: `buf` valid for `cap` bytes by contract.
                    unsafe { fill(buf, cap, &msg) };
                    return E_IO;
                }
                let text: String = made
                    .iter()
                    .map(|p| format!("+ {}\n", p.display()))
                    .chain(sources.iter().map(|p| format!("- {}\n", p.display())))
                    .chain(others.iter().map(|p| format!("* {}\n", p.display())))
                    .chain(
                        kept.iter()
                            .map(|why| format!("! {}\n", why.replace(['\n', '\r'], " "))),
                    )
                    .collect();
                if cap <= 0 || text.len() >= cap as usize {
                    undo();
                    let msg = format!(
                        "rapport d'import trop long ({} octets, tampon {cap})",
                        text.len()
                    );
                    set_error(format!("import : {msg}"));
                    // SAFETY: `buf` valid for `cap` bytes by contract.
                    unsafe { fill(buf, cap, &msg) };
                    return E_IO;
                }
                // SAFETY: `buf` valid for `cap` bytes by contract.
                unsafe { fill(buf, cap, &text) };
                made.len() as c_int
            }
            Err(e) if e == CANCELLED => E_CANCELLED,
            Err(e) => {
                set_error(format!("import : {e}"));
                // SAFETY: as above.
                unsafe { fill(buf, cap, &e) };
                E_IO
            }
        }
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn free_name_keeps_volume_suffixes_whole() {
        use super::split_stem_suffix as f;
        assert_eq!(f("Game.nsp.00"), ("Game", ".nsp.00"));
        assert_eq!(f("Game.7z.001"), ("Game", ".7z.001"));
        assert_eq!(f("Game.part2.rar"), ("Game", ".part2.rar"));
        assert_eq!(f("Game.v1.nsp"), ("Game.v1", ".nsp"));
        assert_eq!(f("Game.rar"), ("Game", ".rar"));
        assert_eq!(f("Game"), ("Game", ""));
        let d = std::env::temp_dir().join(format!("free_name_{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("Game.nsp.00"), b"x").unwrap();
        assert_eq!(
            super::free_name(&d, "Game.nsp.00"),
            d.join("Game (2).nsp.00")
        );
        std::fs::remove_dir_all(&d).unwrap();
    }

    use super::*;
    use std::process::Command;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ffi-unpack-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn volumes_and_members_are_recognised() {
        let d = tmp("names");
        for n in [
            "a.part1.rar",
            "a.part2.rar",
            "b.7z.001",
            "b.7z.002",
            "c.zip",
            "d.rar",
            "F.part1.rar",
            "F.PART2.RAR",
        ] {
            fs::write(d.join(n), b"x").unwrap();
        }
        assert_eq!(archive_volumes(&d.join("a.part1.rar")).unwrap().len(), 2);
        assert!(archive_volumes(&d.join("a.part2.rar")).is_none());
        assert_eq!(archive_volumes(&d.join("b.7z.001")).unwrap().len(), 2);
        assert!(archive_volumes(&d.join("b.7z.002")).is_none());
        assert_eq!(archive_volumes(&d.join("c.zip")).unwrap().len(), 1);
        assert_eq!(archive_volumes(&d.join("d.rar")).unwrap().len(), 1);
        assert!(archive_volumes(&d.join("e.nsp")).is_none());
        // the later volume in another case is found, under its real name
        let f = archive_volumes(&d.join("F.part1.rar")).unwrap();
        assert_eq!(f.len(), 2);
        assert_eq!(f[1].file_name().unwrap(), "F.PART2.RAR");
        assert!(
            wanted("Game [0100][v0].NSP")
                && wanted("g.xcz")
                && wanted("g.xc0")
                && wanted("g.ns12")
                && wanted("g.xci.00")
        );
        assert!(
            !wanted("readme.txt") && !wanted("cover.jpg") && !wanted("g.nfo") && !wanted("v1.02")
        );
        let _ = fs::remove_dir_all(&d);
    }

    fn crc32(data: &[u8]) -> u32 {
        !data.iter().fold(!0u32, |c, b| {
            (0..8).fold(c ^ u32::from(*b), |c, _| {
                (c >> 1) ^ (0xEDB8_8320 & 0u32.wrapping_sub(c & 1))
            })
        })
    }

    /// One block of a RAR 4 archive.
    fn rar_block(kind: u8, flags: u16, body: &[u8]) -> Vec<u8> {
        let mut h = vec![kind];
        h.extend_from_slice(&flags.to_le_bytes());
        h.extend_from_slice(&(7 + body.len() as u16).to_le_bytes());
        h.extend_from_slice(body);
        let mut out = (crc32(&h) as u16).to_le_bytes().to_vec();
        out.extend(h);
        out
    }

    /// `data` stored as `member` in the RAR 4 volumes `names` of the older naming, cut into as many parts.
    fn rar_set(dir: &Path, names: &[&str], member: &str, data: &[u8]) {
        let n = names.len();
        let parts: Vec<&[u8]> = (0..n)
            .map(|i| &data[data.len() * i / n..data.len() * (i + 1) / n])
            .collect();
        for (i, (name, part)) in names.iter().zip(&parts).enumerate() {
            let (first, last) = (i == 0, i + 1 == parts.len());
            let volume = names.len() > 1;
            let main = rar_block(
                0x73,
                u16::from(volume) | if volume && first { 0x0100 } else { 0 },
                &[0; 6],
            );
            let flags = 0x8000 | if first { 0 } else { 1 } | if last { 0 } else { 2 };
            let crc = crc32(if last { data } else { part });
            let mut body = Vec::new();
            body.extend_from_slice(&(part.len() as u32).to_le_bytes());
            body.extend_from_slice(&(data.len() as u32).to_le_bytes());
            body.push(3);
            body.extend_from_slice(&crc.to_le_bytes());
            body.extend_from_slice(&0x5a21_0000u32.to_le_bytes());
            body.extend_from_slice(&[29, 0x30]);
            body.extend_from_slice(&(member.len() as u16).to_le_bytes());
            body.extend_from_slice(&0o100644u32.to_le_bytes());
            body.extend_from_slice(member.as_bytes());
            let mut out = b"Rar!\x1a\x07\x00".to_vec();
            out.extend(main);
            out.extend(rar_block(0x74, flags, &body));
            out.extend_from_slice(part);
            out.extend(rar_block(0x7b, 0x4000 | u16::from(!last), &[]));
            fs::write(dir.join(name), out).unwrap();
        }
    }

    /// `x.rar`, `x.r00`, `x.r01`…: every volume is read and listed, whatever the case of its name, and nothing that only
    /// shares the name is.
    #[test]
    fn rar_volumes_of_the_older_naming_are_all_found() {
        let d = tmp("rar-old");
        let data: Vec<u8> = (0..3000u32).map(|i| (i * 7 + 3) as u8).collect();
        let names = |v: Vec<PathBuf>| -> Vec<String> {
            v.iter()
                .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
                .collect()
        };
        rar_set(&d, &["g.RAR", "g.R00", "G.r01"], "Game.xci", &data);
        // left by an earlier, longer set of the same name: a volume, but the set has ended
        fs::copy(d.join("g.R00"), d.join("g.r02")).unwrap();
        assert_eq!(
            names(archive_volumes(&d.join("g.RAR")).unwrap()),
            ["g.RAR", "g.R00", "G.r01"]
        );
        // a lone archive takes nothing beside it: not its namesake's volumes, not a file that is none
        rar_set(&d, &["one.rar"], "Game.xci", &data);
        fs::copy(d.join("g.R00"), d.join("one.r00")).unwrap();
        assert_eq!(
            names(archive_volumes(&d.join("one.rar")).unwrap()),
            ["one.rar"]
        );
        rar_set(&d, &["two.rar", "two.r00"], "Game.xci", &data);
        fs::write(d.join("two.r01"), b"not a volume").unwrap();
        assert_eq!(
            names(archive_volumes(&d.join("two.rar")).unwrap()),
            ["two.rar", "two.r00"]
        );
        // past .r99 the letter goes on
        let many: Vec<String> = std::iter::once("m.rar".to_string())
            .chain((0..102).map(|i| format!("m.{}{:02}", char::from(b'r' + i / 100), i % 100)))
            .collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        rar_set(&d, &many, "Game.xci", &data);
        assert_eq!(names(archive_volumes(&d.join("m.rar")).unwrap()), many);
        if lib().is_ok() {
            let out = d.join("out");
            fs::create_dir_all(&out).unwrap();
            let (done, sources) = normalize(&d.join("g.RAR"), &mut |_, _| true).unwrap();
            assert_eq!(fs::read(&done.made[0]).unwrap(), data);
            assert_eq!(names(sources), ["g.RAR", "g.R00", "G.r01"]);
        }
        let _ = fs::remove_dir_all(&d);
    }

    /// A dump split as a folder comes out whole, beside another game of the same archive
    #[test]
    fn a_split_folder_in_an_archive_keeps_its_parts() {
        for (path, name) in [
            ("a/b/Game.nsp", "Game.nsp"),
            ("Update [0100].nsp/00", "Update [0100].nsp.00"),
            ("x\\Game.XCI\\01", "Game.XCI.01"),
            ("Game.nsp/readme", "readme"),
            ("2024/01", "01"),
            (".nsp/00", "00"),
            ("Game.nsp/1234", "1234"),
        ] {
            assert_eq!(member_name(path), name, "{path}");
        }
        if lib().is_err() {
            eprintln!("libarchive absent: skipped");
            return;
        }
        let d = tmp("split-folder");
        let src = d.join("src");
        fs::create_dir_all(src.join("Up.nsp")).unwrap();
        fs::write(src.join("Game.nsp"), b"game").unwrap();
        fs::write(src.join("Up.nsp/00"), b"first").unwrap();
        fs::write(src.join("Up.nsp/01"), b"second").unwrap();
        let ok = Command::new("bsdtar")
            .args(["--format", "zip", "-cf"])
            .arg(d.join("pack.zip"))
            .arg("-C")
            .arg(&src)
            .args(["Game.nsp", "Up.nsp"])
            .status()
            .is_ok_and(|s| s.success());
        if ok {
            let out = d.join("out");
            fs::create_dir_all(&out).unwrap();
            unpack(
                &archive_volumes(&d.join("pack.zip")).unwrap(),
                &out,
                &mut |_, _| true,
            )
            .unwrap();
            assert_eq!(fs::read(out.join("Game.nsp")).unwrap(), b"game");
            assert_eq!(fs::read(out.join("Up.nsp.00")).unwrap(), b"first");
            assert_eq!(fs::read(out.join("Up.nsp.01")).unwrap(), b"second");
        }
        let _ = fs::remove_dir_all(&d);
    }

    /// zip and 7z written by the Mac's own bsdtar (libarchive), read back through the dlopen'd library; a member that is
    /// not a game is left in the archive, a folder inside it is flattened.
    #[test]
    fn zip_and_7z_members_are_extracted() {
        if lib().is_err() {
            eprintln!("libarchive absent: skipped");
            return;
        }
        let d = tmp("arch");
        let src = d.join("src");
        fs::create_dir_all(src.join("sub")).unwrap();
        let game: Vec<u8> = (0..5_000_000u32).map(|i| (i % 253) as u8).collect();
        fs::write(src.join("sub/Game [0100000000010000][v0].nsp"), &game).unwrap();
        fs::write(src.join("readme.txt"), b"hello").unwrap();
        for (fmt, name) in [("zip", "pack.zip"), ("7zip", "pack.7z")] {
            let ok = Command::new("bsdtar")
                .args(["--format", fmt, "-cf"])
                .arg(d.join(name))
                .arg("-C")
                .arg(&src)
                .args(["sub", "readme.txt"])
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if !ok {
                eprintln!("bsdtar --format {fmt} unavailable: skipped");
                continue;
            }
            let out = d.join(format!("out-{fmt}"));
            fs::create_dir_all(&out).unwrap();
            let made = unpack(
                &archive_volumes(&d.join(name)).unwrap(),
                &out,
                &mut |_, _| true,
            )
            .unwrap();
            assert_eq!(made.made, vec![out.join("Game [0100000000010000][v0].nsp")]);
            assert_eq!(fs::read(&made.made[0]).unwrap(), game);
            assert!(!out.join("readme.txt").exists());
            assert_eq!(made.kept, None);
            assert_eq!(
                fs::read(made.others.unwrap().join("readme.txt")).unwrap(),
                b"hello"
            );
            // a second extraction does not overwrite: it takes the next free name
            let again = unpack(
                &archive_volumes(&d.join(name)).unwrap(),
                &out,
                &mut |_, _| true,
            )
            .unwrap();
            assert_eq!(
                again.made,
                vec![out.join("Game [0100000000010000][v0] (2).nsp")]
            );
            // cancel: no part left
            let out2 = d.join(format!("cancel-{fmt}"));
            fs::create_dir_all(&out2).unwrap();
            assert_eq!(
                unpack(
                    &archive_volumes(&d.join(name)).unwrap(),
                    &out2,
                    &mut |_, _| false
                )
                .unwrap_err(),
                CANCELLED
            );
            assert_eq!(fs::read_dir(&out2).unwrap().count(), 0);
        }
        let _ = fs::remove_dir_all(&d);
    }

    /// A split dump goes through the C entry: "+ joined" then "- part" for every part, and the parts are left to the caller.
    #[test]
    fn a_split_dump_is_joined_through_the_c_entry() {
        let d = tmp("split");
        let whole = hc_vfs::testgen::pfs0(&[("a.nca", vec![0xA5u8; 0x5000])]);
        let (a, b) = whole.split_at(whole.len() / 2);
        fs::write(d.join("g.nsp.00"), a).unwrap();
        fs::write(d.join("g.nsp.01"), b).unwrap();
        let path = std::ffi::CString::new(d.join("g.nsp.00").to_str().unwrap()).unwrap();
        let mut buf = vec![0 as c_char; 4096];
        // SAFETY: valid pointers for the call.
        let n = unsafe {
            ibuilder_import_normalize(
                path.as_ptr(),
                std::ptr::null_mut(),
                None,
                std::ptr::null_mut(),
                buf.as_mut_ptr(),
                buf.len() as c_int,
            )
        };
        assert_eq!(n, 1);
        // SAFETY: NUL-terminated by `fill`.
        let text = unsafe { std::ffi::CStr::from_ptr(buf.as_ptr()) }
            .to_string_lossy()
            .into_owned();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], format!("+ {}", d.join("g.nsp").display()));
        assert_eq!(
            &lines[1..],
            [
                format!("- {}", d.join("g.nsp.00").display()),
                format!("- {}", d.join("g.nsp.01").display())
            ]
        );
        assert_eq!(fs::read(d.join("g.nsp")).unwrap(), whole);
        assert!(d.join("g.nsp.01").exists());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn an_archive_without_a_game_is_refused() {
        if lib().is_err() {
            return;
        }
        let d = tmp("nogame");
        fs::write(d.join("readme.txt"), b"hello").unwrap();
        let ok = Command::new("bsdtar")
            .args(["--format", "zip", "-cf"])
            .arg(d.join("x.zip"))
            .arg("-C")
            .arg(&d)
            .arg("readme.txt")
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if ok {
            let e = normalize(&d.join("x.zip"), &mut |_, _| true).unwrap_err();
            assert!(e.contains("aucun jeu"), "{e}");
        }
        let _ = fs::remove_dir_all(&d);
    }

    fn files_under(dir: &Path) -> Vec<String> {
        fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) {
            for e in fs::read_dir(dir).into_iter().flatten().flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(root, &p, out);
                } else {
                    out.push(p.strip_prefix(root).unwrap().to_string_lossy().into_owned());
                }
            }
        }
        let mut out = Vec::new();
        walk(dir, dir, &mut out);
        out.sort();
        out
    }

    fn zip(from: &Path, to: &Path, args: &[&str]) -> bool {
        Command::new("zip")
            .arg("-qr0")
            .args(args)
            .current_dir(from)
            .arg(to)
            .arg(".")
            .status()
            .is_ok_and(|s| s.success())
    }

    /// The other files of a game's archive come out beside the games folder, with their folders; junk is left behind.
    #[test]
    fn the_other_files_of_an_archive_are_not_lost() {
        if lib().is_err() {
            eprintln!("libarchive absent: skipped");
            return;
        }
        let d = tmp("others");
        let src = d.join("src");
        let others = [
            "cheats/0102030405060708.txt",
            "mod/romfs/data/réglages.bin",
            "saves/slot0",
            "update.zip",
            "vide.txt",
        ];
        let junk = [
            ".DS_Store",
            "mod/Thumbs.db",
            "desktop.ini",
            "site.url",
            "release.NFO",
            "Game.sfv",
        ];
        for name in others.iter().chain(&junk).chain(&["base/Game.nsp"]) {
            fs::create_dir_all(src.join(name).parent().unwrap()).unwrap();
            let body: &[u8] = if *name == "vide.txt" {
                b""
            } else {
                name.as_bytes()
            };
            fs::write(src.join(name), body).unwrap();
        }
        if !zip(&src, &d.join("Pack v1.02.zip"), &[]) {
            eprintln!("zip unavailable: skipped");
            return;
        }
        let games = d.join("games");
        fs::create_dir_all(&games).unwrap();
        let vols = vec![d.join("Pack v1.02.zip")];

        // a cancel during the other files leaves nothing at all
        let e = unpack(&vols, &games, &mut |_, _| false).unwrap_err();
        assert_eq!(e, CANCELLED);
        assert_eq!(fs::read_dir(&games).unwrap().count(), 0);
        assert!(!d.join(OTHERS_DIR).exists());

        let done = unpack(&vols, &games, &mut |_, _| true).unwrap();
        assert_eq!(done.made, vec![games.join("Game.nsp")]);
        assert_eq!(done.kept, None);
        let out = done.others.unwrap();
        assert_eq!(out, d.join(OTHERS_DIR).join("Pack v1.02"));
        assert_eq!(files_under(&out), others);
        assert_eq!(fs::read(out.join("update.zip")).unwrap(), b"update.zip");
        assert_eq!(files_under(&games), ["Game.nsp"]);
        // the folder is taken: the next free name, nothing written over
        let again = unpack(&vols, &games, &mut |_, _| true).unwrap();
        assert_eq!(
            again.others,
            Some(d.join(OTHERS_DIR).join("Pack v1.02 (2)"))
        );

        // the other files cannot be put in place: the game comes out, the caller is told to keep the archive
        fs::remove_dir_all(d.join(OTHERS_DIR)).unwrap();
        fs::write(d.join(OTHERS_DIR), b"in the way").unwrap();
        let games2 = d.join("games2");
        fs::create_dir_all(&games2).unwrap();
        let done = unpack(&vols, &games2, &mut |_, _| true).unwrap();
        assert_eq!(done.made, vec![games2.join("Game.nsp")]);
        assert_eq!(done.others, None);
        assert!(done.kept.unwrap().contains(OTHERS_DIR));
        assert_eq!(fs::read_dir(&games2).unwrap().count(), 1);
        let _ = fs::remove_dir_all(&d);
    }

    /// An encrypted or damaged member among the other files: the game comes out, the archive is to be kept, through the C entry.
    #[test]
    fn unreadable_other_files_keep_the_archive() {
        if lib().is_err() {
            return;
        }
        let d = tmp("others-bad");
        let (plain, secret) = (d.join("plain"), d.join("secret"));
        fs::create_dir_all(&plain).unwrap();
        fs::create_dir_all(&secret).unwrap();
        fs::write(plain.join("Game.nsp"), b"the game").unwrap();
        fs::write(plain.join("a.txt"), b"CHECKSUMMED CONTENT").unwrap();
        fs::write(secret.join("z.txt"), b"hidden").unwrap();
        let games = d.join("games");
        fs::create_dir_all(&games).unwrap();
        let call = |archive: &Path| {
            let path = std::ffi::CString::new(archive.to_str().unwrap()).unwrap();
            let mut buf = vec![0 as c_char; 4096];
            // SAFETY: valid pointers for the call.
            let n = unsafe {
                ibuilder_import_normalize(
                    path.as_ptr(),
                    std::ptr::null_mut(),
                    None,
                    std::ptr::null_mut(),
                    buf.as_mut_ptr(),
                    buf.len() as c_int,
                )
            };
            // SAFETY: NUL-terminated by `fill`.
            let text = unsafe { std::ffi::CStr::from_ptr(buf.as_ptr()) };
            (n, text.to_string_lossy().into_owned())
        };
        let locked = games.join("locked.zip");
        if !(zip(&plain, &locked, &[]) && zip(&secret, &locked, &["-P", "x"])) {
            eprintln!("zip unavailable: skipped");
            return;
        }
        let (n, text) = call(&locked);
        assert_eq!(n, 1, "{text}");
        assert!(text.contains("! z.txt : membre chiffré"), "{text}");
        assert!(
            text.contains(&format!("- {}\n", locked.display())),
            "{text}"
        );
        assert!(!text.contains("* "), "{text}");
        assert_eq!(files_under(&games), ["Game.nsp", "locked.zip"]);
        assert!(!d.join(OTHERS_DIR).exists());

        let broken = games.join("broken.zip");
        assert!(zip(&plain, &broken, &[]));
        let mut bytes = fs::read(&broken).unwrap();
        let at = bytes.windows(11).position(|w| w == b"CHECKSUMMED").unwrap();
        bytes[at] ^= 1;
        fs::write(&broken, bytes).unwrap();
        let (n, text) = call(&broken);
        assert_eq!(n, 1, "{text}");
        assert!(text.contains("! a.txt"), "{text}");
        assert!(!text.contains("* "), "{text}");
        assert!(!d.join(OTHERS_DIR).exists());

        // readable ones: where they went is reported
        let whole = games.join("whole.zip");
        assert!(zip(&plain, &whole, &[]));
        let (n, text) = call(&whole);
        assert_eq!(n, 1, "{text}");
        assert!(
            text.contains(&format!(
                "* {}\n",
                d.join(OTHERS_DIR).join("whole").display()
            )),
            "{text}"
        );
        assert!(!text.contains("! "), "{text}");

        // an encrypted game after other files: refused as before, nothing left behind
        let alone = d.join("alone");
        fs::create_dir_all(&alone).unwrap();
        fs::write(alone.join("Other.nsp"), b"second game").unwrap();
        let refused = games.join("refused.zip");
        assert!(zip(&plain, &refused, &[]) && zip(&alone, &refused, &["-P", "x"]));
        let before = files_under(&d);
        let (n, text) = call(&refused);
        assert_eq!(n, E_IO, "{text}");
        assert_eq!(files_under(&d), before);
        let _ = fs::remove_dir_all(&d);
    }

    /// How many times the bar went back to the start while `zip` was unpacked into `out`: once a reading after the first.
    fn readings(zip: &Path, out: &Path) -> (Result<Unpacked, String>, usize) {
        let (mut last, mut again) = (0, 0);
        let r = unpack(&[zip.to_path_buf()], out, &mut |done, _| {
            again += usize::from(done < last);
            last = done;
            true
        });
        (r, again)
    }

    #[test]
    fn a_game_damaged_by_itself_is_read_once() {
        if lib().is_err() {
            return;
        }
        let d = tmp("damaged-game");
        let (src, out) = (d.join("src"), d.join("out"));
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&out).unwrap();
        fs::write(src.join("a.txt"), b"a readme").unwrap();
        fs::write(src.join("Game.nsp"), vec![0x5Au8; 9 << 20]).unwrap();
        let archive = d.join("game.zip");
        // the readme first: it is written before the game fails
        if !["a.txt", "Game.nsp"].iter().all(|f| {
            Command::new("zip")
                .args(["-qX0"])
                .arg(&archive)
                .arg(f)
                .current_dir(&src)
                .status()
                .is_ok_and(|s| s.success())
        }) {
            eprintln!("zip unavailable: skipped");
            return;
        }
        let mut bytes = fs::read(&archive).unwrap();
        let at = bytes.windows(64).position(|w| w == [0x5A; 64]).unwrap();
        bytes[at + (5 << 20)] ^= 1;
        fs::write(&archive, bytes).unwrap();
        let (r, again) = readings(&archive, &out);
        assert!(r.unwrap_err().contains("Game.nsp"));
        assert_eq!(again, 0, "read once");
        assert_eq!(fs::read_dir(&out).unwrap().count(), 0);
        let _ = fs::remove_dir_all(&d);
    }

    /// A volume of its own, so that it can be filled; detached however the test ends.
    #[cfg(target_os = "macos")]
    struct Volume(PathBuf);
    #[cfg(target_os = "macos")]
    impl Drop for Volume {
        fn drop(&mut self) {
            let _ = Command::new("hdiutil")
                .args(["detach", "-quiet", "-force"])
                .arg(&self.0)
                .status();
        }
    }

    /// The other files took the room the game needed: the game comes out on a second reading, on its own.
    #[cfg(target_os = "macos")]
    #[test]
    fn other_files_that_took_the_room_give_the_game_a_second_reading() {
        if lib().is_err() {
            return;
        }
        let d = tmp("no-room");
        let (image, mount, src) = (d.join("v.sparseimage"), d.join("mount"), d.join("src"));
        fs::create_dir_all(&mount).unwrap();
        fs::create_dir_all(&src).unwrap();
        let hdiutil = |args: &[&str], path: &Path| {
            Command::new("hdiutil")
                .args(args)
                .arg(path)
                .status()
                .is_ok_and(|s| s.success())
        };
        let created = hdiutil(
            &[
                "create", "-quiet", "-size", "420m", "-fs", "APFS", "-type", "SPARSE",
            ],
            &image,
        );
        let attached = created
            && Command::new("hdiutil")
                .args(["attach", "-quiet", "-nobrowse", "-mountpoint"])
                .arg(&mount)
                .arg(&image)
                .status()
                .is_ok_and(|s| s.success());
        if !attached {
            eprintln!("hdiutil unavailable: skipped");
            return;
        }
        let volume = Volume(mount);
        // each fits with the margin, the two together do not
        let size = (free_bytes(&volume.0).unwrap() - MARGIN) * 2 / 3;
        for name in ["a.bin", "Game.nsp"] {
            fs::File::create(src.join(name))
                .unwrap()
                .set_len(size)
                .unwrap();
        }
        let archive = d.join("x.zip");
        if !["a.bin", "Game.nsp"].iter().all(|f| {
            Command::new("zip")
                .args(["-qX1"])
                .arg(&archive)
                .arg(f)
                .current_dir(&src)
                .status()
                .is_ok_and(|s| s.success())
        }) {
            eprintln!("zip unavailable: skipped");
            return;
        }
        let games = volume.0.join("games");
        fs::create_dir_all(&games).unwrap();
        let (r, _) = readings(&archive, &games);
        let done = r.unwrap();
        assert_eq!(done.made, vec![games.join("Game.nsp")]);
        assert_eq!(done.others, None);
        assert!(done.kept.unwrap().contains("Go nécessaires"));
        assert_eq!(fs::metadata(&done.made[0]).unwrap().len(), size);

        // a readme beside a game that does not fit: the room it took is not what lacks, so one reading is enough
        fs::remove_file(&done.made[0]).unwrap();
        fs::write(src.join("a.txt"), b"a readme").unwrap();
        // bytes that do not compress: the bar counts in the archive's size
        let mut x = 1u32;
        let noise: Vec<u8> = std::iter::repeat_with(|| {
            x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (x >> 24) as u8
        })
        .take(9 << 20)
        .collect();
        fs::write(src.join("Game.nsp"), noise).unwrap();
        fs::File::create(src.join("Big.nsp"))
            .unwrap()
            .set_len(free_bytes(&volume.0).unwrap())
            .unwrap();
        let archive = d.join("y.zip");
        for f in ["a.txt", "Game.nsp", "Big.nsp"] {
            let made = Command::new("zip")
                .args(["-qX1"])
                .arg(&archive)
                .arg(f)
                .current_dir(&src)
                .status()
                .unwrap();
            assert!(made.success());
        }
        let (r, again) = readings(&archive, &games);
        assert!(r.unwrap_err().contains("Go nécessaires"));
        assert_eq!(again, 0, "read once");
        drop(volume);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn names_of_other_files_stay_inside() {
        assert_eq!(safe_segment(".."), None);
        assert_eq!(safe_segment("."), None);
        assert_eq!(safe_segment(""), None);
        assert_eq!(safe_segment("a\nb\u{7}:c.txt"), Some("a_b__c.txt".into()));
        let long = safe_segment(&format!("{}.pchtxt", "é".repeat(300))).unwrap();
        assert!(long.len() <= 240 && long.ends_with(".pchtxt"), "{long}");
        assert!(!left_out("mod/readme.txt") && !left_out("a.url.zip"));
        assert!(left_out("x/__MACOSX/y") && left_out("A\\THUMBS.DB"));
    }

    #[test]
    fn check_entry_size_refuses_truncated_member() {
        assert!(check_entry_size("game.nsp", Some(102_400), 102_400).is_ok());
        assert!(check_entry_size("game.nsp", None, 80_000).is_ok());
        let err = check_entry_size("game.nsp", Some(102_400), 80_000).unwrap_err();
        assert!(err.contains("80000") && err.contains("102400"), "{err}");
    }
}
