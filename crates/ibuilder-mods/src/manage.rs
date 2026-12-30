//! The app's side of mods and cheats: what the game sheet lists, switches and imports, over the same canonical store the chain reads (see the crate docs).
//! Nothing here applies a mod.
//!
//! The layouts the importer recognises (a folder in a path is matched without regard to case):
//!
//! ```text
//! Atmosphere    [atmosphere/]contents/<title id>/romfs/..., .../exefs/<build id>.ips, .../cheats/<build id>.txt
//!               [atmosphere/]exefs_patches/<name>/<build id>.ips (or .pchtxt)
//! Ryujinx/yuzu  mods/contents/<title id>/<mod name>/romfs|exefs|cheats/..., load/<title id>/<mod name>/romfs|exefs|cheats/...
//! loose         <mod name>/romfs|exefs|cheats/... at any depth, a .pchtxt or .ips anywhere, <build id>.txt under a cheats folder
//! ```
//!
//! Files that name no mod but come from several folders (`30fps/atmosphere/...`, `60fps/atmosphere/...`) make one mod a folder; of alternatives, one is
//! switched on.
//!
//! A title id in the path keeps the entry only for this game (its base id, or its update's: base + 0x800). Once the game has been built (`build_ids.txt`), an
//! .ips, a cheat file or a .pchtxt that names none of its build ids belongs to another version and is left out (and said).

use crate::patch::{bid_hex_matches, parse_pchtxt, stem_bid};
use crate::pyfmt;
use crate::store::{
    ModState, exefs_signature, files, game_dir, list_mods, mods_dir, normalize_applied_signature,
    read_state, state_path,
};
use crate::zip::Zip;
use crate::{APPLIED_NAME, BUILD_IDS_NAME, cheat_sections, is_module_name};
use hc_core::path::{remove_dir_all_under, single_normal_component};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Refused above this much unpacked data in one import (a zip's declared sizes are checked before anything is written).
pub const IMPORT_CAP: u64 = 4 << 30;
/// Refused above this many files in one folder import: a part of them would replace the whole mod.
const FOLDER_CAP: usize = 200_000;

/// One stored mod, as the sheet lists it. `patches` are the `.pchtxt` blocks (name, on now, in the file's own order), `cheats` the `[sections]` of its cheat
/// files (name, on now).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModInfo {
    pub name: String,
    pub enabled: bool,
    pub romfs_files: usize,
    pub exefs_files: usize,
    pub cheat_files: usize,
    pub patches: Vec<(String, bool)>,
    pub cheats: Vec<(String, bool)>,
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportReport {
    pub mods: Vec<String>,
    pub kept: usize,
    pub notes: Vec<String>,
}

// ---- the state ------------------------------------------------------------------------------------------------------------------------------------

/// `WriteState`: sorted, atomic (unique temp, fsync, rename, dir fsync): the boot reads it.
pub fn write_state(docs: &Path, tid: &str, s: &ModState) -> io::Result<()> {
    let mut out = String::new();
    for (m, on) in &s.mods {
        out.push_str(&format!("mod\t{m}\t{}\n", *on as u8));
    }
    for ((m, n), on) in &s.patch {
        out.push_str(&format!("patch\t{m}\t{n}\t{}\n", *on as u8));
    }
    for ((m, n), on) in &s.cheat {
        out.push_str(&format!("cheat\t{m}\t{n}\t{}\n", *on as u8));
    }
    let path = state_path(docs, tid);
    hc_core::util::write_atomic(&path, out.as_bytes())
        .map_err(|hc_core::Error::Io { source, .. }| source)
}

fn plain(s: &str) -> bool {
    is_module_name(s) && single_normal_component(s) && !s.contains(['\t', '\n', '\r'])
}

fn state_of(docs: &Path, tid: &str) -> Result<ModState, String> {
    read_state(&state_path(docs, tid)).map_err(|e| format!("mods.tsv illisible : {e}"))
}

/// `SetMod` / `SetPatch` / `SetCheat`: `kind` is `mod`, `patch` or `cheat` (`name` is the block or section; `None` for a mod).
pub fn set(
    docs: &Path,
    tid: &str,
    kind: &str,
    module: &str,
    name: Option<&str>,
    on: bool,
) -> Result<(), String> {
    if !plain(module) {
        return Err("nom de mod invalide".into());
    }
    let mut s = state_of(docs, tid)?;
    match (kind, name) {
        ("mod", _) => {
            s.mods.insert(module.to_string(), on);
        }
        ("patch", Some(n)) if !n.contains(['\t', '\n', '\r']) => {
            s.patch.insert((module.to_string(), n.to_string()), on);
        }
        ("cheat", Some(n)) if !n.contains(['\t', '\n', '\r']) => {
            s.cheat.insert((module.to_string(), n.to_string()), on);
        }
        _ => return Err("réglage de mod invalide".into()),
    }
    write_state(docs, tid, &s).map_err(|e| format!("mods.tsv non écrit : {e}"))
}

/// `Delete`: the mod's folder and every row of `mods.tsv` that names it.
pub fn delete(docs: &Path, tid: &str, module: &str) -> Result<(), String> {
    if !plain(module) {
        return Err("nom de mod invalide".into());
    }
    let root = mods_dir(docs, tid);
    let dir = root.join(module);
    if dir.is_dir() {
        // confined to the game's mods folder: a `mods` or game folder that is a link elsewhere is refused, not emptied
        remove_dir_all_under(&root, &dir).map_err(|e| format!("{module} : {e}"))?;
    }
    let mut s = state_of(docs, tid)?;
    s.mods.remove(module);
    s.patch.retain(|(m, _), _| m != module);
    s.cheat.retain(|(m, _), _| m != module);
    write_state(docs, tid, &s).map_err(|e| format!("mods.tsv non écrit : {e}"))?;
    // C2-C-1.19: once no mods and no hand-placed cheats remain, reclaim `mods-ref/` (up to 2 copies of `main`).
    let gdir = game_dir(docs, tid);
    if !crate::chain::game_has_mods_or_cheats(&gdir) {
        let ref_dir = gdir.join(crate::MODS_REF_DIR);
        if ref_dir.is_dir() {
            let _ = fs::remove_dir_all(&ref_dir);
        }
    }
    Ok(())
}

// ---- reading ---------------------------------------------------------------------------------------------------------------------------------------

fn hex(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The build ids the chain recorded (the NSOs of this game's ExeFS), full upper-case hex; empty before the first build.
pub fn build_ids(docs: &Path, tid: &str) -> Vec<String> {
    recorded_ids(docs, tid, |_| true)
}

/// Those of them the rows `keep` takes by their module (`main`, `sdk`, a collection's `program/<n>/main`).
fn recorded_ids(docs: &Path, tid: &str, keep: impl Fn(&str) -> bool) -> Vec<String> {
    let Ok(text) = fs::read_to_string(game_dir(docs, tid).join(BUILD_IDS_NAME)) else {
        return vec![];
    };
    text.lines()
        .filter_map(|l| {
            let mut cols = l.split('\t');
            let module = cols.next()?;
            keep(module).then(|| cols.next()).flatten()
        })
        .map(str::trim)
        .filter(|b| hex(b))
        .map(|b| b.to_uppercase())
        .collect()
}

/// The build ids a code patch can apply to: the modules of the first program, the only ones the chain patches.
fn patched_ids(docs: &Path, tid: &str) -> Vec<String> {
    recorded_ids(docs, tid, |m| !m.starts_with("program/"))
}

fn matches_any(wanted: &str, known: &[String]) -> bool {
    known.iter().any(|k| bid_hex_matches(wanted, k))
}

fn text_of(path: &Path) -> String {
    fs::read(path)
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default()
}

/// `List`: the stored mods by name; the first in this order wins a RomFS file two mods both carry.
pub fn list(docs: &Path, tid: &str) -> Vec<ModInfo> {
    let state = read_state(&state_path(docs, tid)).unwrap_or_default();
    let known = patched_ids(docs, tid);
    let root = mods_dir(docs, tid);
    let mut out = Vec::new();
    for name in list_mods(docs, tid) {
        let dir = root.join(&name);
        let rom = files(&dir.join("romfs"));
        // RomFS files too, of a DLC (`aoc/<index>/...`)
        let aoc = files(&dir.join("aoc"));
        let exe = files(&dir.join("exefs"));
        let chf = files(&dir.join("cheats"));
        let mut patches: Vec<(String, bool)> = Vec::new();
        for rel in &exe {
            if !rel.to_lowercase().ends_with(".pchtxt") {
                continue;
            }
            let Ok(found) = parse_pchtxt(&text_of(&dir.join("exefs").join(rel)), &name, rel) else {
                continue;
            };
            for p in found {
                if known.is_empty() || matches_any(&p.bid, &known) {
                    let on = state
                        .patch
                        .get(&(name.clone(), p.name.clone()))
                        .copied()
                        .unwrap_or(p.on);
                    patches.push((p.name, on));
                }
            }
        }
        let mut cheats: Vec<(String, bool)> = Vec::new();
        for rel in &chf {
            for c in cheat_sections(&text_of(&dir.join("cheats").join(rel))) {
                if !cheats.iter().any(|(n, _)| *n == c) {
                    let on = state
                        .cheat
                        .get(&(name.clone(), c.clone()))
                        .copied()
                        .unwrap_or(false);
                    cheats.push((c, on));
                }
            }
        }
        let size = |sub: &str, v: &[String]| -> u64 {
            v.iter()
                .map(|r| {
                    fs::metadata(dir.join(sub).join(r))
                        .map(|m| m.len())
                        .unwrap_or(0)
                })
                .sum()
        };
        out.push(ModInfo {
            enabled: state.mods.get(&name).copied().unwrap_or(false),
            romfs_files: rom.len() + aoc.len(),
            exefs_files: exe.len(),
            cheat_files: chf.len(),
            bytes: size("romfs", &rom)
                + size("aoc", &aoc)
                + size("exefs", &exe)
                + size("cheats", &chf),
            patches,
            cheats,
            name,
        });
    }
    out
}

fn clean(s: &str) -> String {
    s.replace(['\t', '\n', '\r'], " ")
}

/// What `ibuilder_mods_list` returns: `mod TAB name TAB on TAB romfs TAB exefs TAB cheat files TAB bytes`, then that mod's
/// `patch TAB mod TAB name TAB on` and `cheat TAB mod TAB name TAB on` rows.
pub fn list_tsv(docs: &Path, tid: &str) -> String {
    let mut out = String::new();
    for m in list(docs, tid) {
        out.push_str(&format!(
            "mod\t{}\t{}\t{}\t{}\t{}\t{}\n",
            clean(&m.name),
            m.enabled as u8,
            m.romfs_files,
            m.exefs_files,
            m.cheat_files,
            m.bytes
        ));
        for (n, on) in &m.patches {
            out.push_str(&format!(
                "patch\t{}\t{}\t{}\n",
                clean(&m.name),
                clean(n),
                *on as u8
            ));
        }
        for (n, on) in &m.cheats {
            out.push_str(&format!(
                "cheat\t{}\t{}\t{}\n",
                clean(&m.name),
                clean(n),
                *on as u8
            ));
        }
    }
    out
}

/// `ExefsChangedSinceBuild`: the enabled mods' exefs patches or code-cheat files differ from what the last rewrite applied (`mods.applied`): the game has to be rebuilt for them.
pub fn rebuild_needed(docs: &Path, tid: &str) -> bool {
    let applied = fs::read_to_string(game_dir(docs, tid).join(APPLIED_NAME)).unwrap_or_default();
    match exefs_signature(docs, tid) {
        Ok(sig) => normalize_applied_signature(docs, tid, &applied) != sig,
        Err(_) => true,
    }
}

// ---- importing -------------------------------------------------------------------------------------------------------------------------------------

const GENERIC: [&str; 7] = [
    "atmosphere",
    "contents",
    "mods",
    "load",
    "mod",
    "exefs_patches",
    "titles",
];

fn is_title_seg(s: &str) -> bool {
    s.len() == 16 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// `SafeName`: a mod's folder name made safe: no path separators, no control characters, not empty, not hidden, not `.`/`..`, at most 64 characters.
pub fn safe_name(name: &str) -> String {
    let mapped: String = name
        .chars()
        .map(|c| {
            if c.is_control() || "/\\:*?\"<>|".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    let s = mapped
        .trim_start_matches(|c: char| c == '.' || c.is_whitespace())
        .trim_end();
    let s: String = if s.chars().count() > 64 {
        s.chars().take(64).collect::<String>().trim().to_string()
    } else {
        s.to_string()
    };
    if s.is_empty() || s == "." || s == ".." || !single_normal_component(&s) {
        "Mod".to_string()
    } else {
        s
    }
}

struct Class {
    module: Option<String>,
    /// the folders above the generic / title-id chain: where `module` was read, or, with none, what tells two variants apart
    folder: String,
    kind: &'static str,
    rel: String,
    tid: Option<String>,
}

fn ends(file: &str, ext: &str) -> bool {
    file.to_lowercase().ends_with(ext)
}

/// Whether a folder can name a mod: not a title id, not one of the layouts' own.
fn named(seg: &str) -> bool {
    !is_title_seg(seg) && !GENERIC.contains(&seg.to_lowercase().as_str())
}

/// `dirs` without the generic / title-id folders at its end.
fn above(dirs: &[&str]) -> String {
    let n = dirs.iter().rposition(|s| named(s)).map_or(0, |i| i + 1);
    dirs[..n].join("/")
}

/// What a path is: the mod's name (`None`: "the source's name"), the kind (`romfs`, `exefs`, `cheats`), the path inside the kind's folder and a title id in
/// the path; `None` when the layouts above do not recognise it.
fn classify(path: &str) -> Option<Class> {
    let seg: Vec<&str> = path.split('/').collect();
    let (file, dirs) = seg.split_last()?;
    let tid = dirs
        .iter()
        .find(|s| is_title_seg(s))
        .map(|s| s.to_uppercase());
    let a = dirs
        .iter()
        .position(|s| ["romfs", "exefs", "cheats"].contains(&s.to_lowercase().as_str()));
    if let Some(a) = a {
        let kind: &'static str = match seg[a].to_lowercase().as_str() {
            "romfs" => "romfs",
            "exefs" => "exefs",
            _ => "cheats",
        };
        let module = if a > 0 && named(seg[a - 1]) {
            Some(seg[a - 1].to_string())
        } else {
            None
        };
        let rel = seg[a + 1..].join("/");
        if kind == "cheats" && !(ends(file, ".txt") && stem_bid(file).is_some()) {
            return None;
        }
        if kind == "exefs" && !(ends(file, ".ips") || ends(file, ".pchtxt")) {
            return None;
        }
        return Some(Class {
            module,
            folder: above(&seg[..a]),
            kind,
            rel,
            tid,
        });
    }
    // exefs_patches/<name>/<build id>.ips, and a loose .ips or .pchtxt
    if ends(file, ".ips") || ends(file, ".pchtxt") {
        let ep = seg
            .iter()
            .position(|s| s.eq_ignore_ascii_case("exefs_patches"));
        let (module, folder) = match ep {
            Some(ep) if ep + 2 < seg.len() => {
                (Some(seg[ep + 1].to_string()), seg[..ep + 2].join("/"))
            }
            _ => (
                dirs.last().filter(|p| named(p)).map(|p| p.to_string()),
                above(dirs),
            ),
        };
        return Some(Class {
            module,
            folder,
            kind: "exefs",
            rel: file.to_string(),
            tid,
        });
    }
    None
}

enum Origin {
    Zip(usize),
    File(PathBuf),
}

struct Entry {
    path: String,
    origin: Origin,
    size: u64,
}

enum Source {
    Zip(Zip),
    Folder,
}

impl Source {
    fn copy_to(&mut self, e: &Entry, out: &mut dyn Write) -> io::Result<()> {
        match (&mut *self, &e.origin) {
            (Source::Zip(z), Origin::Zip(i)) => z.extract(*i, out).map(|_| ()),
            (_, Origin::File(p)) => {
                let mut f = fs::File::open(p)?;
                io::copy(&mut f, out).map(|_| ())
            }
            _ => Err(io::Error::other("source inconnue")),
        }
    }
    fn read(&mut self, e: &Entry) -> io::Result<Vec<u8>> {
        let mut v = Vec::new();
        self.copy_to(e, &mut v)?;
        Ok(v)
    }
}

fn junk(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    path.split('/').any(|s| s == "__MACOSX") || name == ".DS_Store" || name.starts_with("._")
}

fn zip_entries(z: &Zip) -> Vec<Entry> {
    let mut out = Vec::new();
    for (i, m) in z.members.iter().enumerate() {
        let p = m.name.replace('\\', "/");
        if p.ends_with('/') || p.starts_with('/') {
            continue;
        }
        let seg: Vec<&str> = p.split('/').collect();
        if seg.iter().any(|s| {
            let t = s.trim();
            t.is_empty()
                || t == ".."
                || t == "."
                || t.trim_start_matches(|c: char| c == '.' || c.is_whitespace())
                    .is_empty()
        }) || junk(&p)
        {
            continue;
        }
        out.push(Entry {
            path: p,
            origin: Origin::Zip(i),
            size: m.size,
        });
    }
    out
}

/// The files of a picked folder.  What cannot be read is an error that names it, and so is more than `cap` files: a partial list would replace the whole mod
/// that was there.  Links are skipped.
fn folder_entries(root: &Path, cap: usize) -> Result<Vec<Entry>, String> {
    fn walk(dir: &Path, rel: &str, cap: usize, out: &mut Vec<Entry>) -> Result<(), String> {
        let shown = if rel.is_empty() {
            dir.file_name().unwrap_or_default().to_string_lossy()
        } else {
            rel.into()
        };
        let unreadable =
            |what: &str, e: io::Error| format!("{what} : illisible ({e}). Rien n'a été changé.");
        for e in fs::read_dir(dir).map_err(|e| unreadable(&shown, e))? {
            let e = e.map_err(|e| unreadable(&shown, e))?;
            let name = e.file_name().into_string().map_err(|n| {
                format!(
                    "{shown}/{} : nom illisible. Rien n'a été changé.",
                    n.to_string_lossy()
                )
            })?;
            let path = e.path();
            let r = if rel.is_empty() {
                name.clone()
            } else {
                format!("{rel}/{name}")
            };
            let md = fs::symlink_metadata(&path).map_err(|e| unreadable(&r, e))?;
            if md.file_type().is_symlink() {
                continue; // never followed: a link must not lead the importer out of the folder the user picked
            }
            if md.is_dir() {
                if name != "__MACOSX" {
                    walk(&path, &r, cap, out)?;
                }
            } else if md.is_file() && !junk(&r) {
                if out.len() >= cap {
                    return Err(format!(
                        "{r} : plus de {cap} fichiers dans ce dossier. Rien n'a été changé."
                    ));
                }
                out.push(Entry {
                    path: r,
                    origin: Origin::File(path),
                    size: md.len(),
                });
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(root, "", cap, &mut out)?;
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

/// Whether `games/<tid>/mods-ref/<bid16>.bin` exists and is non-empty for a cheat file's build id,
/// so an older-version cheat can be imported after an update and relocated at boot / rewrite.
fn has_saved_ref(docs: &Path, tid: &str, cheat_file: &str) -> bool {
    let Some(bid16) = crate::boot::cheat_file_bid(cheat_file) else {
        return false;
    };
    if bid16.bytes().all(|b| b == b'0') {
        return false;
    }
    let path = game_dir(docs, tid)
        .join(crate::MODS_REF_DIR)
        .join(format!("{bid16}.bin"));
    fs::metadata(&path).is_ok_and(|md| md.is_file() && md.len() > 0)
}

struct Placed {
    module: String,
    kind: &'static str,
    rel: String,
    idx: usize,
}

/// A file kept by the import, before its mod has its final name.
struct Found {
    own: Option<String>,
    folder: String,
    kind: &'static str,
    rel: String,
    idx: usize,
}

/// One mod the import makes: what it holds, and whether it was told apart from another (its variants are then not all switched on).
struct Made {
    name: String,
    files: BTreeMap<(&'static str, String), usize>,
    own_folder: bool,
    variant: bool,
}

impl Made {
    /// Two variants of one thing: they write the same file, or both patch the code.
    fn excludes(&self, o: &Made) -> bool {
        let code = |m: &Made| m.files.keys().any(|(k, _)| *k == "exefs");
        (code(self) && code(o)) || self.files.keys().any(|k| o.files.contains_key(k))
    }
}

/// Whether two entries hold the same bytes (a file packed twice is not a conflict).
fn same_content(src: &mut Source, a: &Entry, b: &Entry) -> Result<bool, String> {
    struct Hasher(Sha256);
    impl Write for Hasher {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.update(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut digest = |e: &Entry| {
        let mut h = Hasher(Sha256::new());
        src.copy_to(e, &mut h)
            .map_err(|x| format!("{} : {x}", e.path))?;
        Ok::<_, String>(h.0.finalize())
    };
    Ok(a.size == b.size && digest(a)? == digest(b)?)
}

/// A name no mod of `made` has: `base`, else with the name of the folder above `folder`'s own, else with a number.
fn free_mod_name(made: &[Made], base: &str, folder: &str) -> String {
    let free = |n: &str| {
        !made
            .iter()
            .any(|m| m.name.to_lowercase() == n.to_lowercase())
    };
    // the suffix is kept whole: `safe_name` cuts at 64 characters
    let with = |suffix: String| {
        let room = 64usize.saturating_sub(suffix.chars().count());
        let cut: String = base.chars().take(room).collect();
        safe_name(&format!("{cut}{suffix}"))
    };
    if free(base) {
        return base.to_string();
    }
    let mut dirs: Vec<&str> = folder.split('/').collect();
    dirs.pop();
    if let Some(parent) = above(&dirs).rsplit('/').next().filter(|p| !p.is_empty()) {
        let n = with(format!(
            " ({})",
            parent.chars().take(30).collect::<String>()
        ));
        if free(&n) {
            return n;
        }
    }
    (2..)
        .map(|i| with(format!(" {i}")))
        .find(|n| free(n))
        .unwrap()
}

/// The mods the kept files make.  A mod is named by its folder; files that name none take the source's name, unless they come from several folders: then each
/// of those folders is a mod.  Two folders that would write the same file of one mod are told apart, so that none silently replaces the other.
/// `programs`: the entries of a collection's other programs. All its programs read one overlay, so where one of these is another file at the same place, the first program's
/// stays; the number left out is the second answer.
fn group_mods(
    src: &mut Source,
    entries: &[Entry],
    found: Vec<Found>,
    source_name: &str,
    programs: &BTreeSet<usize>,
) -> Result<(Vec<Made>, usize), String> {
    let mut left_out = 0;
    let nameless: BTreeSet<&str> = found
        .iter()
        .filter(|f| f.own.is_none())
        .map(|f| f.folder.as_str())
        .collect();
    let split = nameless.len() > 1;
    // by (folder, name): the root's first, then alphabetically
    let mut groups: BTreeMap<(String, String), (bool, Vec<&Found>)> = BTreeMap::new();
    for f in &found {
        let base = match &f.own {
            Some(own) => own.as_str(),
            None => match f.folder.rsplit('/').next() {
                Some(last) if split && !last.is_empty() => last,
                _ => source_name,
            },
        };
        let g = groups
            .entry((f.folder.clone(), safe_name(base)))
            .or_default();
        g.0 |= split && f.own.is_none();
        g.1.push(f);
    }
    let mut made: Vec<Made> = Vec::new();
    for ((folder, base), (own_folder, files)) in groups {
        let mut mine: BTreeMap<(&'static str, String), usize> = BTreeMap::new();
        for f in files {
            let key = (f.kind, f.rel.clone());
            match mine.get(&key) {
                None => {
                    mine.insert(key, f.idx);
                }
                Some(&other) => {
                    if !same_content(src, &entries[other], &entries[f.idx])? {
                        if programs.contains(&f.idx) || programs.contains(&other) {
                            left_out += 1;
                            if !programs.contains(&f.idx) {
                                mine.insert(key, f.idx);
                            }
                            continue;
                        }
                        return Err(format!(
                            "« {base} » : deux fichiers différents iraient au même endroit ({} et {}). Garde un seul des deux, puis réimporte.",
                            entries[other].path, entries[f.idx].path
                        ));
                    }
                }
            }
        }
        // the same name from another folder is the same mod (`mods/` and `load/`), unless it is a variant or one of its files would be replaced
        let mut into = None;
        let mut told_apart = false;
        if !own_folder {
            'mods: for (i, m) in made.iter().enumerate() {
                if m.name != base || m.own_folder {
                    continue;
                }
                for (key, &idx) in &mine {
                    if let Some(&there) = m.files.get(key)
                        && !same_content(src, &entries[there], &entries[idx])?
                    {
                        told_apart = true;
                        continue 'mods;
                    }
                }
                into = Some(i);
                break;
            }
        }
        match into {
            Some(i) => {
                for (key, idx) in mine {
                    made[i].files.entry(key).or_insert(idx);
                }
            }
            None => {
                if told_apart {
                    for m in made.iter_mut().filter(|m| m.name == base) {
                        m.variant = true;
                    }
                }
                made.push(Made {
                    name: free_mod_name(&made, &base, &folder),
                    files: mine,
                    own_folder,
                    variant: own_folder || told_apart,
                });
            }
        }
    }
    made.sort_by_cached_key(|m| (m.name.to_lowercase(), m.name.clone()));
    Ok((made, left_out))
}

/// Switches the new mods on.  Of the variants that exclude one another only the first is, unless one is on already; a mod that was there keeps its state.
/// Returns the note that says so, when one is left off.
fn switch_on(state: &mut ModState, made: &[Made]) -> Option<String> {
    let mut on: Vec<&Made> = made
        .iter()
        .filter(|m| m.variant && state.mods.get(&m.name) == Some(&true))
        .collect();
    let mut off: Vec<&Made> = Vec::new();
    for m in made {
        if state.mods.contains_key(&m.name) {
            continue;
        }
        let excluded = m.variant && on.iter().any(|o| o.excludes(m));
        state.mods.insert(m.name.clone(), !excluded);
        if excluded {
            off.push(m);
        } else if m.variant {
            on.push(m);
        }
    }
    if off.is_empty() {
        return None;
    }
    on.retain(|o| off.iter().any(|m| o.excludes(m)));
    let list = |v: &[&Made]| -> String {
        v.iter()
            .map(|m| format!("« {} »", m.name))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let all: Vec<&str> = made
        .iter()
        .filter(|m| off.iter().any(|o| o.name == m.name) || on.iter().any(|o| o.name == m.name))
        .map(|m| m.name.as_str())
        .collect();
    let which = if on.len() == 1 {
        format!("seule {} est activée", list(&on))
    } else {
        format!("seules {} sont activées", list(&on))
    };
    Some(format!(
        "plusieurs variantes : {} ; {which}, choisis dans la liste des mods",
        all.join(", ")
    ))
}

/// Whether the mod `name` is the one an older version of the app made of all these folders together: the source's name, which the folders that are now one mod each no
/// longer take, and nothing in it but their files.
fn merged_by_an_older_app(root: &Path, name: &str, made: &[Made]) -> bool {
    if made.iter().filter(|m| m.own_folder).count() < 2
        || made
            .iter()
            .any(|m| m.name.to_lowercase() == name.to_lowercase())
    {
        return false;
    }
    let mut held = 0;
    for kind in ["romfs", "aoc", "exefs", "cheats"] {
        for rel in files(&root.join(name).join(kind)) {
            let key = (kind, rel);
            if !made.iter().any(|m| m.files.contains_key(&key)) {
                return false;
            }
            held += 1;
        }
    }
    held > 0
}

/// The title id the game's add-on content indices are counted from (the NACP's `AddOnContentBaseId`): an image a build made of a DLC says which title it is
/// (`aoc/<index>.img.inputs.json`, `ibuilder-nup` `dlc::write`), and the index is that title less the base.  With none, the application id + 0x1000, as the
/// NACP says for almost every game.
fn aoc_base(docs: &Path, tid: &str, application: u64) -> u64 {
    let made = fs::read_dir(game_dir(docs, tid).join("aoc"));
    for e in made.into_iter().flatten().flatten() {
        let name = e.file_name();
        let Some(index) = name
            .to_str()
            .and_then(|n| n.strip_suffix(".img.inputs.json"))
            .and_then(|n| n.parse::<u64>().ok())
        else {
            continue;
        };
        let text = text_of(&e.path());
        let title = text.split_once("\"title_id\":").and_then(|(_, rest)| {
            let digits = rest.split(|c: char| !c.is_ascii_digit()).next()?;
            digits.parse::<u64>().ok()
        });
        if let Some(base) = title.and_then(|t| t.checked_sub(index)) {
            return base;
        }
    }
    application.wrapping_add(0x1000)
}

/// `Import`: keep what belongs to this game from `entries`, store it as mods named after the folders it came in (see [`group_mods`]; `source_name` for files
/// that name none) and turn each new mod on, one of each set of variants. `Err` is the reason when nothing is kept (French, ready to show).
fn import(
    docs: &Path,
    tid: &str,
    mut src: Source,
    entries: Vec<Entry>,
    source_name: &str,
) -> Result<ImportReport, String> {
    let base =
        u64::from_str_radix(tid, 16).map_err(|_| "identifiant de titre invalide".to_string())?;
    let tid_up = tid.to_uppercase();
    let update = format!("{:016X}", base | 0x800);
    let known = build_ids(docs, tid);
    let patched = patched_ids(docs, tid);
    let aoc_base = aoc_base(docs, tid, base);
    let mut found: Vec<Found> = Vec::new();
    let mut other_titles = BTreeSet::new();
    let mut program_files = BTreeSet::new();
    let mut exefs_binaries = BTreeSet::new();
    let (mut other_builds, mut unrecognised, mut ips_no_bid, mut unusable) =
        (0usize, 0usize, 0usize, 0usize);
    let mut program_patches = 0usize;
    for (idx, e) in entries.iter().enumerate() {
        let Some(mut c) = classify(&e.path) else {
            // C2-C-2.10: detect raw ExeFS binaries (e.g. `exefs/subsdk9`, `exefs/main`) that
            // `classify` skips because only `.ips` and `.pchtxt` patches are supported, so they
            // are reported in `notes` even when the mod also brings RomFS/cheat files.
            let seg: Vec<&str> = e.path.split('/').collect();
            if let Some((file, dirs)) = seg.split_last()
                && dirs.iter().any(|d| d.eq_ignore_ascii_case("exefs"))
                && !file.is_empty()
                && !(ends(file, ".ips") || ends(file, ".pchtxt"))
            {
                exefs_binaries.insert((*file).to_string());
            }
            unrecognised += 1;
            continue;
        };
        if let Some(t) = &c.tid
            && *t != tid_up
            && *t != update
        {
            let id = u64::from_str_radix(t, 16).unwrap_or(0);
            let dlc = id.wrapping_sub(aoc_base);
            if c.kind == "romfs" && (1..=2000).contains(&dlc) {
                // the files of one DLC of this game: the engine reads them over that DLC's image (`DM_AOC_OVERLAY_<index>`, `boot::aoc_overlays`)
                c.kind = "aoc";
                c.rel = format!("{dlc}/{}", c.rel);
            } else if (1..=15).contains(&id.wrapping_sub(base)) {
                // another program of this application (a collection): its cheats are picked by build id, its RomFS files join the one overlay
                if c.kind == "romfs" {
                    program_files.insert(idx);
                }
            } else {
                other_titles.insert(t.clone());
                continue;
            }
        }
        let file = c.rel.rsplit('/').next().unwrap_or(&c.rel).to_string();
        let is_ips = c.kind == "exefs" && ends(&file, ".ips");
        if is_ips && stem_bid(&file).is_none() {
            ips_no_bid += 1;
            continue;
        }
        const MAX_PCHTXT_BYTES: u64 = 16 << 20;
        if c.kind == "exefs" && !is_ips && e.size > MAX_PCHTXT_BYTES {
            unusable += 1;
            continue;
        }
        if !known.is_empty() {
            let bid = if c.kind == "cheats" || is_ips {
                stem_bid(&file)
            } else {
                None
            };
            // a code patch of another program of a collection is left out and said: the chain patches the first program's modules only
            let keep = if let Some(b) = bid {
                if is_ips && !matches_any(&b, &patched) && matches_any(&b, &known) {
                    program_patches += 1;
                    continue;
                }
                matches_any(&b, &known) || (c.kind == "cheats" && has_saved_ref(docs, tid, &file))
            } else if c.kind == "exefs" {
                // a .pchtxt: kept when some @nsobid- in it is one of ours
                let text =
                    String::from_utf8_lossy(&src.read(e).map_err(|x| format!("{} : {x}", e.path))?)
                        .into_owned();
                match parse_pchtxt(&text, "", &file) {
                    Ok(p) => {
                        let ours = p.iter().any(|p| matches_any(&p.bid, &patched));
                        if !ours && p.iter().any(|p| matches_any(&p.bid, &known)) {
                            program_patches += 1;
                            continue;
                        }
                        ours
                    }
                    Err(_) => {
                        unusable += 1;
                        continue;
                    }
                }
            } else {
                true
            };
            if !keep {
                other_builds += 1;
                continue;
            }
        }
        if c.rel
            .split('/')
            .any(|s| s.is_empty() || s == ".." || s == ".")
        {
            unrecognised += 1;
            continue;
        }
        found.push(Found {
            own: c.module,
            folder: c.folder,
            kind: c.kind,
            rel: c.rel,
            idx,
        });
    }
    let mut notes = Vec::new();
    if !program_files.is_empty() {
        notes.push(
            "les fichiers RomFS d'un des jeux de la collection sont lus par tous ses jeux".into(),
        );
    }
    if !other_titles.is_empty() {
        let shown: Vec<&str> = other_titles.iter().take(3).map(String::as_str).collect();
        notes.push(format!(
            "laissé de côté : des fichiers d'autres jeux ({}{})",
            shown.join(", "),
            if other_titles.len() > 3 { ", ..." } else { "" }
        ));
    }
    if other_builds > 0 {
        notes.push(format!("laissé de côté : {other_builds} fichier(s) d'une autre version du jeu (leur identifiant de build n'est pas celui de ce jeu)"));
    }
    if program_patches > 0 {
        notes.push(format!("laissé de côté : {program_patches} patch(s) de code d'un des jeux de la collection (pas encore pris en charge)"));
    }
    if ips_no_bid > 0 {
        notes.push(format!("laissé de côté : {ips_no_bid} fichier(s) .ips dont le nom n'est pas un identifiant de build (impossible de savoir pour quel jeu)"));
    }
    if unusable > 0 {
        notes.push(format!("laissé de côté : {unusable} fichier(s) .pchtxt illisible(s) (valeur entre guillemets non prise en charge)"));
    }
    if !exefs_binaries.is_empty() {
        let shown: Vec<&str> = exefs_binaries.iter().take(4).map(String::as_str).collect();
        notes.push(format!(
            "laissé de côté : binaire(s) exefs non pris en charge ({}{}) — seuls les patchs .ips et .pchtxt sont pris en charge",
            shown.join(", "),
            if exefs_binaries.len() > 4 { ", ..." } else { "" }
        ));
    }
    if found.is_empty() {
        let why = if notes.is_empty() {
            String::new()
        } else {
            format!(" {}.", notes.join(" ; "))
        };
        let hint = if unrecognised > 0 && notes.is_empty() {
            " Attendu : atmosphere/contents/<identifiant du titre>/romfs, exefs ou cheats, un dossier mods/<nom>/romfs|exefs|cheats, ou un patch .pchtxt / .ips."
        } else {
            ""
        };
        return Err(format!(
            "Rien là-dedans n'est un mod pour ce jeu.{why}{hint}"
        ));
    }
    // sizes a damaged or crafted archive declares: saturating, a sum that wrapped past u64::MAX passed the cap
    let declared: u64 = found
        .iter()
        .fold(0u64, |t, p| t.saturating_add(entries[p.idx].size));
    if declared > IMPORT_CAP {
        return Err(format!(
            "{} Gio à copier : au-delà de la limite d'un import (4 Gio).",
            declared >> 30
        ));
    }
    let (made, left_out) = group_mods(&mut src, &entries, found, source_name, &program_files)?;
    if left_out > 0 {
        notes.push(format!("laissé de côté : {left_out} fichier(s) RomFS d'un autre jeu de la collection, différents de ceux du premier jeu au même endroit"));
    }
    let placed: Vec<Placed> = made
        .iter()
        .flat_map(|m| {
            m.files.iter().map(|((kind, rel), &idx)| Placed {
                module: m.name.clone(),
                kind,
                rel: rel.clone(),
                idx,
            })
        })
        .collect();

    // Everything is written beside the store first and moved in at the end: a failure half way (no space, a damaged archive) leaves the mods as they were.
    static N: AtomicU64 = AtomicU64::new(0);
    let root = mods_dir(docs, tid);
    let stage = root.join(format!(
        ".import-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::SeqCst)
    ));
    // where a mod of the same name waits until its new version is in place (the `.import-` prefix: the storage sweep finds a killed import)
    let replaced = stage.with_extension("old");
    let _ = fs::remove_dir_all(&stage);
    let _ = fs::remove_dir_all(&replaced);
    let write_all = |src: &mut Source| -> Result<(), String> {
        for p in &placed {
            if !single_normal_component(&p.module) {
                return Err(format!("nom de mod invalide : {}", p.module));
            }
            let dest = stage.join(&p.module).join(p.kind).join(&p.rel);
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent).map_err(|e| format!("{} : {e}", p.rel))?;
            }
            let mut out = fs::File::create(&dest).map_err(|e| format!("{} : {e}", p.rel))?;
            src.copy_to(&entries[p.idx], &mut out)
                .map_err(|e| format!("{} : {e}", entries[p.idx].path))?;
        }
        Ok(())
    };
    // the staging folder goes whatever happens after the copy (an unreadable mods.tsv, a mod that cannot be replaced or moved in): it was left
    // behind, a copy of up to 4 GiB in the game's mods/ that nothing cleans
    let mut keep_replaced = false;
    let mut move_in = || -> Result<(Vec<String>, Vec<String>), String> {
        write_all(&mut src)?;
        let mut state = state_of(docs, tid)?;
        let names: Vec<String> = made.iter().map(|m| m.name.clone()).collect();
        for name in &names {
            if !single_normal_component(name) {
                return Err(format!("nom de mod invalide : {name}"));
            }
            let dest = root.join(name);
            // the same name again: the new files replace the old ones, which come back if the new ones cannot be moved in
            let old = replaced.join(name);
            let had = dest.exists();
            if had {
                fs::create_dir_all(&replaced).map_err(|e| format!("{name} : {e}"))?;
                fs::rename(&dest, &old).map_err(|e| format!("{name} : {e}"))?;
            }
            if let Err(e) = fs::rename(stage.join(name), &dest) {
                if had && let Err(back) = fs::rename(&old, &dest) {
                    keep_replaced = true; // the only copy left of the old mod
                    return Err(format!(
                        "{name} : {e} ; ancienne version gardée dans {} : {back}",
                        old.display()
                    ));
                }
                return Err(format!("{name} : {e}"));
            }
        }
        let mut said: Vec<String> = switch_on(&mut state, &made).into_iter().collect();
        // that mod writes the files of one variant over whichever is picked: switched off, not deleted
        let merged = safe_name(source_name);
        if state.mods.get(&merged) == Some(&true) && merged_by_an_older_app(&root, &merged, &made) {
            said.push(format!(
                "« {merged} », ajouté par une version précédente de l'app qui réunissait tous ces dossiers, est désactivé (il reste dans la liste des mods)"
            ));
            state.mods.insert(merged, false);
        }
        write_state(docs, tid, &state).map_err(|e| format!("mods.tsv non écrit : {e}"))?;
        Ok((names, said))
    };
    let moved = move_in();
    let _ = fs::remove_dir_all(&stage);
    if !keep_replaced {
        let _ = fs::remove_dir_all(&replaced);
    }
    let (mut names, said) = moved?;
    names.sort();
    notes.extend(said);
    Ok(ImportReport {
        mods: names,
        kept: placed.len(),
        notes,
    })
}

/// `ImportPath`: from a .zip file or a folder on disk.
pub fn import_path(docs: &Path, tid: &str, path: &Path) -> Result<ImportReport, String> {
    let shown = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    if path.is_dir() {
        let entries = folder_entries(path, FOLDER_CAP)?;
        return import(docs, tid, Source::Folder, entries, &shown);
    }
    if !shown.to_lowercase().ends_with(".zip") {
        return Err(format!("{shown} n'est ni un .zip ni un dossier."));
    }
    let z = Zip::open(path).map_err(|e| format!("{shown} : {e}"))?;
    let entries = zip_entries(&z);
    let stem = pyfmt::splitext_stem(&shown).to_string();
    import(docs, tid, Source::Zip(z), entries, &stem)
}

#[cfg(test)]
mod atomic_state_tests {
    use super::*;

    #[test]
    fn a_build_id_drops_whole_zero_bytes_only() {
        let nso = "ABCDEF0123456781000000000000000000000000000000000000000000000000";
        // « …780 » is not « …781 »: a single trailing '0' digit is part of the id
        assert!(!bid_hex_matches("ABCDEF0123456780", nso));
        assert!(bid_hex_matches("ABCDEF0123456781", nso));
        // a trailing run of zero bytes some tools add or drop still matches
        let nso2 = "ABCDEF0123456700000000000000000000000000000000000000000000000000";
        assert!(bid_hex_matches("ABCDEF0123456700", nso2));
        assert!(bid_hex_matches("ABCDEF01234567000000", nso2));
        assert!(
            !bid_hex_matches("0000000000000000", nso2),
            "an all-zero id names nothing"
        );
    }

    #[test]
    fn write_state_uses_unique_temp_not_fixed_mods_tsv_tmp() {
        let d = std::env::temp_dir().join(format!("ibuilder-mods-atomic-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        let tid = "0100000000010000";
        let gdir = game_dir(&d, tid);
        // A blocking directory at the legacy fixed `mods.tsv.tmp` path must not stop write_state.
        fs::create_dir_all(gdir.join("mods.tsv.tmp")).unwrap();
        let mut s = ModState::default();
        s.mods.insert("MyMod".into(), true);
        write_state(&d, tid, &s).unwrap();
        let back = read_state(&state_path(&d, tid)).unwrap();
        assert_eq!(back.mods.get("MyMod"), Some(&true));
        assert!(hc_core::util::stray_temps(&gdir, "mods.tsv").is_empty());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn oversized_pchtxt_is_skipped_without_reading_into_ram() {
        let d = std::env::temp_dir().join(format!("ibuilder-mods-bigpch-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        let docs = d.join("docs");
        let src_dir = d.join("src");
        let mod_exefs = src_dir.join("BigMod").join("exefs");
        fs::create_dir_all(&docs).unwrap();
        fs::create_dir_all(&mod_exefs).unwrap();
        // Sparse 17 MiB file (> 16 MiB cap) so it takes almost no disk space.
        let big = mod_exefs.join("huge.pchtxt");
        let f = fs::File::create(&big).unwrap();
        f.set_len(17 * 1024 * 1024).unwrap();
        drop(f);
        let err = import_path(&docs, "0100000000010000", &src_dir).unwrap_err();
        assert!(
            err.contains(".pchtxt"),
            "expected oversized pchtxt to be skipped, got: {err}"
        );
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn import_accepts_older_cheat_when_mods_ref_exists() {
        let d = std::env::temp_dir().join(format!(
            "ibuilder-mods-import-mods-ref-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&d);
        let docs = d.join("docs");
        let src_dir = d.join("src");
        let tid = "0100ABCDEF012000";
        let gdir = game_dir(&docs, tid);
        let ref_dir = gdir.join(crate::MODS_REF_DIR);
        fs::create_dir_all(&ref_dir).unwrap();
        fs::create_dir_all(src_dir.join("OldPack/cheats")).unwrap();
        fs::create_dir_all(src_dir.join("OldPack/exefs")).unwrap();

        // Installed game is on cur_bid; old_bid has a saved reference in mods-ref/, empty_bid has a 0-byte ref.
        let cur_bid = "AAAABBBBCCCCDDDD1111222233334444555566667777888899990000ABCDEF12";
        let old_bid = "1111222233334444";
        let empty_bid = "2222333344445555";
        let unknown_bid = "FFFFFFFFFFFFFFFF";
        fs::write(gdir.join(BUILD_IDS_NAME), format!("main\t{cur_bid}\n")).unwrap();
        fs::write(ref_dir.join(format!("{old_bid}.bin")), b"NSO0refbytes").unwrap();
        fs::write(ref_dir.join(format!("{empty_bid}.bin")), b"").unwrap();

        let cheat_body = "[60 FPS]\n04000000 00000030 52800780\n";
        fs::write(
            src_dir.join(format!("OldPack/cheats/{}.txt", old_bid.to_lowercase())),
            cheat_body,
        )
        .unwrap();
        fs::write(
            src_dir.join(format!("OldPack/cheats/{empty_bid}.txt")),
            cheat_body,
        )
        .unwrap();
        fs::write(
            src_dir.join(format!("OldPack/cheats/{unknown_bid}.txt")),
            cheat_body,
        )
        .unwrap();
        // IPS for old_bid must still be rejected (IPS patches are not relocated across updates).
        fs::write(
            src_dir.join(format!("OldPack/exefs/{old_bid}.ips")),
            b"PATCH\x00\x01\x00\x00\x01\xaaEOF",
        )
        .unwrap();

        let report = import_path(&docs, tid, &src_dir).unwrap();
        assert_eq!(report.mods, vec!["OldPack".to_string()]);
        assert_eq!(report.kept, 1, "{report:?}");
        assert!(
            report
                .notes
                .iter()
                .any(|n| n.contains("3 fichier(s) d'une autre version")),
            "expected 3 other-version files skipped, got: {:?}",
            report.notes
        );
        let mod_root = mods_dir(&docs, tid).join("OldPack");
        assert!(
            mod_root
                .join(format!("cheats/{}.txt", old_bid.to_lowercase()))
                .is_file()
        );
        assert!(!mod_root.join("exefs").exists());

        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_folder_over_the_cap_is_refused_not_cut() {
        let d = std::env::temp_dir().join(format!("ibuilder-mods-cap-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(d.join("m/romfs")).unwrap();
        for i in 0..3 {
            fs::write(d.join(format!("m/romfs/{i}")), b"x").unwrap();
        }
        assert_eq!(folder_entries(&d, 3).unwrap().len(), 3);
        let e = folder_entries(&d, 2).map(|v| v.len()).unwrap_err();
        assert!(
            e.starts_with("m/romfs/") && e.contains("plus de 2 fichiers"),
            "{e}"
        );
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn delete_last_mod_removes_mods_ref_and_unsupported_exefs_binary_is_noted() {
        let d =
            std::env::temp_dir().join(format!("ibuilder-mods-c2-manage-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        let docs = d.join("docs");
        let src = d.join("src");
        let tid = "0100ABCDEF012000";
        fs::create_dir_all(src.join("ComboMod/romfs")).unwrap();
        fs::create_dir_all(src.join("ComboMod/exefs")).unwrap();
        fs::write(src.join("ComboMod/romfs/a.bin"), b"ok").unwrap();
        fs::write(src.join("ComboMod/exefs/subsdk9"), b"NSO0").unwrap();

        let report = import_path(&docs, tid, &src).unwrap();
        assert_eq!(report.kept, 1);
        assert!(
            report.notes.iter().any(|n| n.contains("subsdk9")),
            "expected unsupported exefs binary note even with romfs files placed, got: {:?}",
            report.notes
        );

        let ref_dir = game_dir(&docs, tid).join(crate::MODS_REF_DIR);
        fs::create_dir_all(&ref_dir).unwrap();
        fs::write(ref_dir.join("1111222233334444.bin"), b"NSO0").unwrap();
        // Hand-placed cheat under games/<tid>/cheats/ must keep mods-ref/ alive even after deleting the last mod.
        let manual_cheats = game_dir(&docs, tid).join("cheats");
        fs::create_dir_all(&manual_cheats).unwrap();
        let manual_cheat_file = manual_cheats.join("1111222233334444.txt");
        fs::write(&manual_cheat_file, "[Test]\n04000000 00000010 00000001\n").unwrap();
        delete(&docs, tid, "ComboMod").unwrap();
        assert!(
            ref_dir.exists(),
            "deleting the last mod must keep mods-ref/ while hand-placed cheats remain"
        );

        // Once the hand-placed cheat is gone and a second mod is deleted, mods-ref/ is reclaimed.
        fs::remove_file(&manual_cheat_file).unwrap();
        fs::create_dir_all(mods_dir(&docs, tid).join("TempMod")).unwrap();
        delete(&docs, tid, "TempMod").unwrap();
        assert!(
            !ref_dir.exists(),
            "deleting the last mod with no remaining cheats must clean up mods-ref/"
        );
        let _ = fs::remove_dir_all(&d);
    }
}
