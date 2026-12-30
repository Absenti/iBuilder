//! A NUP's version into the layout an NSP extraction leaves:
//!
//! ```text
//! <extract>/ExeFS/              the version's code modules (main, main.npdm, rtld, sdk, subsdk0, ...; names starting with '.' left out)
//! <extract>/RomFS.img           its RomFS as ONE image (DMROMFS1, `romfs.rs`), written straight from the container
//! <extract>/control.nacp, icon.jpg   the package's NACP and icon when it carries them
//! <extract>/romfs_programs/<index>.img   the RomFS of each other program of the application (a Switch 2 Edition of a Switch 1 game)
//! <extract>/program/<index>/{ExeFS/,RomFS.img}, programs.txt   the programs the profile packs into the app as programs of their own
//! <aoc>/<index>.img             each DLC's RomFS (index = DLC title ID minus the NACP's AddOnContentBaseId)
//! ```
//!
//! An update's RomFS is packed on its own, never laid over the base (the dumps hold the patched RomFS of an update); an update with no
//! `romfs/` uses the base's. Every file read is checked against its SHA-256. A repeat run keeps what the same container tree made.

use crate::error::{Error, Result, bail};
use crate::nup::{BASE, NO_DIR, Nup, Package, T_ICON, T_NACP, UPDATE};
use crate::romfs::{self, Entry};
use crate::scan::{NO_BASE, Scan, program_id, scan};
use crate::sys;
use sha2::{Digest, Sha256};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// `romfs_programs`: beside a version's RomFS.img, `<index>.img` for each other program of the application
pub const PROGRAMS: &str = "romfs_programs";
/// the folder and the list of the programs packed as programs of their own (`ibuilder_pipeline::assemble`'s `program/<index>/` and `PROGRAMS_TXT`)
const OWN_PROGRAMS: &str = "program";
const OWN_PROGRAMS_LIST: &str = "programs.txt";
const T_LICONS: u16 = 10;
/// the Python's headroom on top of the RomFS's bytes
pub const SPACE_MARGIN: u64 = 512 << 20;

/// where an operation is, for a progress line
#[derive(Debug, Clone)]
pub struct Progress {
    /// `checking the image`, `unpacking`, `ExeFS`, ...
    pub step: String,
    pub done_bytes: u64,
    pub total_bytes: u64,
    pub done_files: u64,
    pub total_files: u64,
}

pub type ProgressFn = Arc<dyn Fn(&Progress) + Send + Sync>;

#[derive(Clone)]
pub struct Options {
    /// worker threads of the RomFS image writer (0: the cores, at most 8; the output does not depend on the count)
    pub threads: usize,
    pub cancel: Arc<AtomicBool>,
    pub progress: Option<ProgressFn>,
    /// the least time between two progress calls (the last of a step always comes); default 250 ms, 0 = after every chunk
    pub progress_ms: u64,
    /// the Python's `say`: one log line
    pub say: Option<SayFn>,
    /// free bytes on the volume of a path (default: `statvfs`); the host may know better (the app's own `free_bytes`)
    pub free_bytes: Option<FreeBytesFn>,
    /// DirectArchive: write a DMROMFS2 image whose data region is a hole, plus the `<image>.src`
    /// sidecar pointing at the container. `IBUILDER_ROMFS_SOURCE=1`.
    pub romfs_source: bool,
    /// What the game profiles say of a program ID; without it every other program of the application only lends its RomFS
    pub program_keys: Option<ProgramKeysFn>,
    /// Pack the files whose bytes do not start as their names promise, and say which, instead of stopping
    pub allow_damaged: bool,
}

/// What a game profile says of a program of an application of several programs
#[derive(Debug, Clone, Default)]
pub struct ProgramKeys {
    /// `program_of`: the program its game starts in
    pub program_of: Option<u64>,
    /// `programs`: the programs packed into this one's app, each as a program of its own
    pub programs: Vec<u64>,
}

/// The profiles' answer for a program ID (`Options::program_keys`).
pub type ProgramKeysFn = Arc<dyn Fn(u64) -> ProgramKeys + Send + Sync>;

/// A log-line callback (`Options::say`).
pub type SayFn = Arc<dyn Fn(&str) + Send + Sync>;
/// A free-space probe (`Options::free_bytes`).
pub type FreeBytesFn = Arc<dyn Fn(&Path) -> Option<u64> + Send + Sync>;

impl Default for Options {
    fn default() -> Self {
        Options {
            threads: 0,
            cancel: Arc::new(AtomicBool::new(false)),
            progress: None,
            progress_ms: 250,
            say: None,
            free_bytes: None,
            romfs_source: std::env::var_os("IBUILDER_ROMFS_SOURCE").is_some(),
            program_keys: None,
            allow_damaged: false,
        }
    }
}

impl Options {
    fn say(&self, s: &str) {
        if let Some(f) = &self.say {
            f(s);
        }
    }
    fn pool_threads(&self) -> usize {
        if self.threads > 0 {
            self.threads
        } else {
            std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(2)
                .min(8)
        }
    }
    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
    fn free(&self, p: &Path) -> Option<u64> {
        match &self.free_bytes {
            Some(f) => f(p),
            None => sys::free_bytes(p),
        }
    }
}

/// how `pack` got an image
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum How {
    /// the stamp says the container tree and the packer are the same
    Kept,
    /// the stamp is from another packer, but the image checks against the container's hashes: its stamp is renewed
    Verified,
    Packed,
}

impl How {
    pub fn as_str(&self) -> &'static str {
        match self {
            How::Kept => "kept",
            How::Verified => "verified",
            How::Packed => "packed",
        }
    }
}

/// Throttled progress reporting from the worker threads.
struct Meter<'a> {
    step: String,
    opts: &'a Options,
    total_bytes: u64,
    total_files: u64,
    bytes: AtomicU64,
    files: AtomicU64,
    t0: Instant,
    last_ms: AtomicU64,
    lock: Mutex<()>,
}

impl<'a> Meter<'a> {
    fn new(step: &str, opts: &'a Options, total_bytes: u64, total_files: u64) -> Meter<'a> {
        Meter {
            step: step.into(),
            opts,
            total_bytes,
            total_files,
            bytes: AtomicU64::new(0),
            files: AtomicU64::new(0),
            t0: Instant::now(),
            last_ms: AtomicU64::new(0),
            lock: Mutex::new(()),
        }
    }
    fn report(&self, force: bool) {
        let Some(cb) = &self.opts.progress else {
            return;
        };
        let now = self.t0.elapsed().as_millis() as u64;
        if !force {
            let last = self.last_ms.load(Ordering::Relaxed);
            if now < last + self.opts.progress_ms
                || self
                    .last_ms
                    .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
                    .is_err()
            {
                return;
            }
        } else {
            self.last_ms.store(now, Ordering::Relaxed);
        }
        let _g = self.lock.lock().unwrap();
        cb(&Progress {
            step: self.step.clone(),
            done_bytes: self.bytes.load(Ordering::Relaxed),
            total_bytes: self.total_bytes,
            done_files: self.files.load(Ordering::Relaxed),
            total_files: self.total_files,
        });
    }
    fn add_bytes(&self, n: u64) {
        self.bytes.fetch_add(n, Ordering::Relaxed);
        self.report(false);
    }
    fn file_done(&self) {
        self.files.fetch_add(1, Ordering::Relaxed);
    }
}

// ---- ExeFS and control data -------------------------------------------------------------------------------------------------

fn tmp_beside(dst: &Path, suffix: &str) -> PathBuf {
    let mut n = dst
        .file_name()
        .map(|s| s.to_os_string())
        .unwrap_or_default();
    n.push(suffix);
    dst.with_file_name(n)
}

/// `dst` becomes `data` in one step: written beside it as `<dst>.part`, then renamed over it (a reader, or a run killed in the middle, never sees half a file; the ExeFS and `RomFS.img` next to it
/// already come in this way)
fn write_whole(dst: &Path, data: &[u8]) -> std::io::Result<()> {
    let part = tmp_beside(dst, ".part");
    let r = std::fs::write(&part, data).and_then(|()| std::fs::rename(&part, dst));
    if r.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    r
}

fn sha256_file(p: &Path) -> std::io::Result<[u8; 32]> {
    use std::io::Read;
    let mut f = std::fs::File::open(p)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().into())
}

/// `exefs(n, k, dst)`: the package's ExeFS into `dst`, kept as it is when every file there has the same content
pub fn exefs(n: &Nup, k: &Package, dst: &Path, opts: &Options) -> Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let mut files: Vec<(Vec<u8>, usize)> = vec![];
    for c in n.children(k.exefs) {
        if c.is_dir {
            continue;
        }
        // NUP names are labels (section 6.1): validated before they are host paths
        if c.name.is_empty()
            || c.name == b"."
            || c.name == b".."
            || c.name.contains(&0)
            || c.name.contains(&b'/')
        {
            bail!(
                "{}: invalid ExeFS name {:?}",
                n.path.display(),
                String::from_utf8_lossy(c.name)
            );
        }
        if !c.name.starts_with(b".") {
            files.push((c.name.to_vec(), c.index));
        }
    }
    let same = || -> bool {
        let Ok(rd) = std::fs::read_dir(dst) else {
            return false;
        };
        let mut have: Vec<Vec<u8>> = rd
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().as_bytes().to_vec())
            .collect();
        let mut want: Vec<Vec<u8>> = files.iter().map(|(nm, _)| nm.clone()).collect();
        have.sort();
        want.sort();
        if have != want {
            return false;
        }
        files.iter().all(|(nm, i)| {
            sha256_file(&dst.join(std::ffi::OsStr::from_bytes(nm)))
                .map(|h| h == n.file_sha(*i))
                .unwrap_or(false)
        })
    };
    if same() {
        return Ok(());
    }
    let tmp = tmp_beside(dst, ".partial");
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;
    let write = || -> Result<()> {
        let total: u64 = files
            .iter()
            .try_fold(0u64, |acc, (_, i)| acc.checked_add(n.file_size(*i)))
            .ok_or_else(|| Error::Msg("ExeFS total size overflows u64".into()))?;
        let meter = Meter::new("ExeFS", opts, total, files.len() as u64);
        for (nm, i) in &files {
            let mut f = std::fs::File::create(tmp.join(std::ffi::OsStr::from_bytes(nm)))?;
            use std::io::Write;
            n.copy_with(*i, &mut |c| f.write_all(c), &opts.cancel, &mut |b| {
                meter.add_bytes(b)
            })?;
            meter.file_done();
        }
        meter.report(true);
        replace_dir(&tmp, dst)?;
        Ok(())
    };
    // a cancel, a full disk or a damaged file: the partial folder does not stay behind (it held up to 100+ MB, on the very disk that was full)
    let r = write();
    if r.is_err() {
        let _ = std::fs::remove_dir_all(&tmp);
    }
    r
}

/// removes `p`, a folder or a file, if it is there
fn remove_any(p: &Path) {
    match std::fs::symlink_metadata(p) {
        Ok(m) if m.is_dir() => {
            let _ = std::fs::remove_dir_all(p);
        }
        Ok(_) => {
            let _ = std::fs::remove_file(p);
        }
        Err(_) => {}
    }
}

/// The folder `dst` becomes the folder `tmp`, nothing deleted before the new one stands: a folder cannot be renamed over a non-empty one, so the old
/// one is renamed aside (`<dst>.old`), `tmp` renamed in, and only then the old one removed. If the second rename fails the old one is put back.
/// (Deleting `dst` first lost it, or left half of it, whenever the delete or the rename failed.)
fn replace_dir(tmp: &Path, dst: &Path) -> std::io::Result<()> {
    let old = tmp_beside(dst, ".old");
    remove_any(&old); // what a run killed between the two renames left
    let had = std::fs::symlink_metadata(dst).is_ok();
    if had {
        std::fs::rename(dst, &old)?;
    }
    if let Err(e) = std::fs::rename(tmp, dst) {
        if had {
            let _ = std::fs::rename(&old, dst);
        }
        return Err(e);
    }
    if had {
        remove_any(&old);
    }
    Ok(())
}

/// the localized icons record (TLV 0x000A): `{lowercase language tag: image bytes}`, first of a tag wins, in order
fn localized(payload: &[u8]) -> Vec<(String, Vec<u8>)> {
    let mut out: Vec<(String, Vec<u8>)> = vec![];
    let mut p = 0usize;
    while p < payload.len() {
        let ln = payload[p] as usize;
        let end = (p + 1 + ln).min(payload.len());
        let tag = String::from_utf8_lossy(&payload[p + 1..end]).to_lowercase();
        p += 1 + ln;
        if p + 4 > payload.len() {
            break;
        }
        let dn = u32::from_le_bytes(payload[p..p + 4].try_into().unwrap()) as usize;
        p += 4;
        let data = payload[p.min(payload.len())..(p + dn).min(payload.len())].to_vec();
        if !out.iter().any(|(t, _)| *t == tag) {
            out.push((tag, data));
        }
        p += dn;
    }
    out
}

/// the record for a language code: the exact tag, then its primary subtag
fn pick<'a>(tags: &'a [(String, Vec<u8>)], code: &str) -> Option<&'a Vec<u8>> {
    let code = code.to_lowercase();
    let get = |c: &str| {
        tags.iter()
            .find(|(t, _)| t == c)
            .map(|(_, d)| d)
            .filter(|d| !d.is_empty())
    };
    get(&code).or_else(|| get(code.split('-').next().unwrap_or("")))
}

/// the record that holds application metadata when no base game is there (SPEC 5.1): a base record with no files, else the first package
pub(crate) fn app_package(n: &Nup) -> &Package {
    n.packages
        .iter()
        .find(|k| k.kind == BASE)
        .unwrap_or(&n.packages[0])
}

/// the TLV record of type `t` of a merged meta list, unless it is empty
fn meta_get(meta: &[(u16, Vec<u8>)], t: u16) -> Option<Vec<u8>> {
    meta.iter()
        .find(|(tt, _)| *tt == t)
        .map(|(_, v)| v.clone())
        .filter(|v| !v.is_empty())
}

/// The icon `control()` writes to `icon.jpg` for this meta: the icon record (type 3), else the `en-US` one of the localized icons (type 10), else the first localized one;
/// None when the package carries none. One function for the build and for [`crate::application_icon`] (a cover before any build), so the two can never choose differently.
pub(crate) fn choose_icon(meta: &[(u16, Vec<u8>)]) -> Option<Vec<u8>> {
    let icons = localized(&meta_get(meta, T_LICONS).unwrap_or_default());
    meta_get(meta, T_ICON)
        .or_else(|| pick(&icons, "en-US").cloned())
        .or_else(|| {
            icons
                .first()
                .map(|(_, d)| d.clone())
                .filter(|d| !d.is_empty())
        })
}

/// The meta records `control(k, …, fallback)` writes from: `k`'s, over `fallback`'s for what `k` lacks. One function for the build and for [`crate::application_icon`].
pub(crate) fn control_meta(
    n: &Nup,
    k: &Package,
    fallback: Option<&Package>,
) -> Result<Vec<(u16, Vec<u8>)>> {
    let mut meta: Vec<(u16, Vec<u8>)> = match fallback {
        Some(f) => n.meta(f)?,
        None => vec![],
    };
    for (t, v) in n.meta(k)? {
        match meta.iter_mut().find(|(tt, _)| *tt == t) {
            Some(slot) => slot.1 = v,
            None => meta.push((t, v)),
        }
    }
    Ok(meta)
}

/// The version `extract_application` packs when it is given none: the newest update, else 0 (the base).
pub(crate) fn newest_version(sc: &Scan) -> u32 {
    sc.versions.keys().next_back().copied().unwrap_or(0)
}

/// The package of version `ver` (0: the base), as `extract_application` picks it.
pub(crate) fn package_of(sc: &Scan, ver: u32) -> Option<usize> {
    if ver != 0 {
        sc.versions.get(&ver).copied()
    } else {
        sc.base
    }
}

/// `control(k, out, fallback, base)`: the package's control data beside its ExeFS; what it lacks comes from `fallback`. An update without an icon
/// takes its base game's (`base`): the app would have none. The NACP stays the package's own.
fn control(
    n: &Nup,
    k: &Package,
    out: &Path,
    fallback: Option<&Package>,
    base: Option<&Package>,
    opts: &Options,
) -> Result<()> {
    let fallback = fallback.filter(|f| f.index != k.index);
    let meta = control_meta(n, k, fallback)?;
    for p in fallback.into_iter().chain([k]) {
        for note in n.meta_noted(p)?.1 {
            opts.say(&note);
        }
    }
    let nacp = meta_get(&meta, T_NACP);
    let mut icon = choose_icon(&meta);
    if icon.is_none()
        && let Some(b) = base.filter(|b| b.index != k.index)
    {
        icon = choose_icon(&n.meta(b)?);
    }
    for (name, data) in [("control.nacp", nacp), ("icon.jpg", icon)] {
        match data {
            Some(d) => write_whole(&out.join(name), &d)?,
            None => {
                let _ = std::fs::remove_file(out.join(name));
            }
        }
    }
    Ok(())
}

// ---- the RomFS image --------------------------------------------------------------------------------------------------------

/// the RomFS folder a version runs with: its own, or the base game's for an update without one
fn romfs_of(_n: &Nup, k: &Package, base: Option<&Package>) -> Result<u32> {
    let d = if k.romfs != NO_DIR {
        k.romfs
    } else {
        base.map(|b| b.romfs).unwrap_or(NO_DIR)
    };
    if d == NO_DIR {
        bail!("{}: no romfs/ in this package or the base game", k.name);
    }
    Ok(d)
}

/// `{program index: RomFS folder}` of the other programs of the application (scan's siblings) at the version package `k` runs: each one's
/// newest update of no higher version, else its base (an update without romfs/ uses its base's). A program packed as one of its own (`sc.apart`)
/// has its RomFS with it.
fn sibling_romfs(n: &Nup, sc: &Scan, k: &Package) -> Vec<(u32, u32)> {
    let mut out = vec![];
    if sc.multi_program {
        return out;
    }
    for (idx, s) in &sc.siblings {
        if sc.apart.contains(idx) {
            continue;
        }
        let u = s.updates.keys().copied().filter(|v| *v <= k.version).max();
        let d = match u {
            Some(v) if n.packages[s.updates[&v]].romfs != NO_DIR => n.packages[s.updates[&v]].romfs,
            _ => s.base.map(|b| n.packages[b].romfs).unwrap_or(NO_DIR),
        };
        if d != NO_DIR {
            out.push((*idx, d));
        }
    }
    out
}

/// The programs packed as programs of their own, at the version package `k` runs: `(index, package, RomFS folder)`. Each takes its newest update
/// of no higher version, else its base, else (standalone updates only) its newest.
fn own_programs<'a>(n: &'a Nup, sc: &Scan, k: &Package) -> Result<Vec<(u32, &'a Package, u32)>> {
    let ver = if k.kind == UPDATE { k.version } else { 0 };
    let mut out = vec![];
    for idx in &sc.apart {
        let s = &sc.siblings[idx];
        let newest = s.updates.values().next_back().copied();
        let older = s.updates.range(..=ver).next_back().map(|(_, k)| *k);
        let Some(ki) = older.or(s.base).or(newest) else {
            continue;
        };
        let p = &n.packages[ki];
        out.push((*idx, p, romfs_of(n, p, s.base.map(|b| &n.packages[b]))?));
    }
    Ok(out)
}

/// The entry at `path` under folder `d`: `(is a folder, index)`
fn find(n: &Nup, d: u32, path: &str) -> Option<(bool, u32)> {
    path.split('/').try_fold((true, d), |(is_dir, d), name| {
        if !is_dir {
            return None;
        }
        n.children(d)
            .into_iter()
            .find(|c| c.name == name.as_bytes())
            .map(|c| (c.is_dir, c.index as u32))
    })
}

/// The upgrade split: the whole RomFS becomes program 0's image and the program's own is a stub of a few files.
struct Split {
    stub: Vec<Entry>,
    /// what the stub holds, for the log
    holds: &'static str,
    /// the digest prefix of the stub image
    tag: &'static str,
    /// the shader split still reads program 0's image (it is not marked `.staged`)
    keep_base_shaders: bool,
}

/// `stage_upgrade_split`: a Switch 2 Edition NUP that flattened program 0's RomFS into program 1's while its upgrade add-on stays apart. The
/// program mounts both (`conorig:`, `aocup:`) only when its own RomFS does not hold the game, so `d`, the whole of it, becomes program 0's image.
/// Two forms: `.nrr` files alone (Breath of the Wild), or `System/RegionLangMask.txt` alone when the add-on brings tables of its own (Super Mario
/// Bros. Wonder). None when nothing needs splitting.
fn upgrade_split(n: &Nup, sc: &Scan, d: u32) -> Option<Split> {
    let file = |d: u32, path: &str| matches!(find(n, d, path), Some((false, _)));
    let folder = |d: u32, path: &str| match find(n, d, path) {
        Some((true, i)) => Some(i),
        _ => None,
    };
    let dlc = || (sc.dlc.values().map(|k| n.packages[*k].romfs)).filter(|romfs| *romfs != NO_DIR);
    if sc.program_id & 0xFFF == 0 || sc.siblings.contains_key(&0) {
        return None;
    }
    let dir = |name: &[u8], node: u32, a: u64, b: u64| Entry {
        name: name.to_vec(),
        node,
        is_dir: true,
        a,
        b,
    };
    let leaf = |name: &[u8], node: u32| Entry {
        name: name.to_vec(),
        node,
        is_dir: false,
        a: 0,
        b: 0,
    };
    if file(d, "System/Version.txt")
        && !file(d, "System/AoCUpgradeVersion.txt")
        && !file(d, "Model/TexH.sbyml")
        && let Some(nrr) = folder(d, ".nrr")
    {
        let files: Vec<Entry> = n
            .children(nrr)
            .into_iter()
            .filter(|c| !c.is_dir && c.name.ends_with(b".nrr"))
            .map(|c| leaf(c.name, c.index as u32))
            .collect();
        if files.is_empty() || !dlc().any(|r| file(r, "System/AoCUpgradeVersion.txt")) {
            return None;
        }
        let mut stub = vec![dir(b"", d, 1, 1), dir(b".nrr", nrr, 2, files.len() as u64)];
        stub.extend(files);
        return Some(Split {
            stub,
            holds: "NRRs",
            tag: "upgrade stub",
            keep_base_shaders: false,
        });
    }
    folder(d, "System/AddressTable")?;
    let system = folder(d, "System")?;
    let Some((false, mask)) = find(n, d, "System/RegionLangMask.txt") else {
        return None;
    };
    // the second form spells the marker with a small `o`
    if file(d, "System/AocUpgradeVersion.txt") {
        return None;
    }
    let new_tables = |r: u32| {
        file(r, "System/AocUpgradeVersion.txt")
            && ["System/AddressTable", "System/HeapSize"]
                .iter()
                .any(|sub| {
                    folder(r, sub).is_some_and(|t| {
                        n.children(t).into_iter().any(|c| {
                            let name = String::from_utf8_lossy(c.name);
                            !c.is_dir && !file(d, &format!("{sub}/{name}"))
                        })
                    })
                })
    };
    if !dlc().any(new_tables) {
        return None;
    }
    Some(Split {
        stub: vec![
            dir(b"", d, 1, 1),
            dir(b"System", system, 2, 1),
            leaf(b"RegionLangMask.txt", mask),
        ],
        holds: "System/RegionLangMask.txt",
        tag: "upgrade stub v2",
        keep_base_shaders: true,
    })
}

/// `check_formats`: a NUP carries no NCA hashes and its SHA-256 are of the files as they were packed, so a file damaged before that shows only in
/// its first bytes. Such a file stops the build, by name (the game asks for it again and again), unless `opts.allow_damaged`.
///
/// What was found whole is noted in `extract`: a game can hold 100,000 such files, read again at every build otherwise.
fn check_formats(
    n: &Nup,
    folders: &[(Option<u32>, u32)],
    extract: &Path,
    opts: &Options,
) -> Result<()> {
    let note = extract.join("RomFS.formats");
    let looked: Vec<String> = folders.iter().map(|(_, d)| image_digest(n, *d)).collect();
    let looked = looked.join("\n");
    if std::fs::read_to_string(&note).is_ok_and(|t| t == looked) {
        return Ok(());
    }
    opts.say("looking at the first bytes of the package's .zs files");
    let mut bad = vec![];
    for (program, d) in folders {
        let prefix = program.map_or(String::new(), |i| format!("program {i}: "));
        bad.extend(
            romfs::container_mismatches(n, *d, &opts.cancel)?
                .into_iter()
                .map(|(path, size, head)| (format!("{prefix}{path}"), size, head)),
        );
    }
    if bad.is_empty() {
        std::fs::create_dir_all(extract)?;
        // only a note: without it they are read again
        let _ = hc_core::util::write_atomic(&note, looked.as_bytes());
        return Ok(());
    }
    let msg = romfs::damaged_message(&n.label, &bad);
    if !opts.allow_damaged {
        bail!("{msg}\nUse a good copy of the game");
    }
    opts.say(&format!("[RED] {msg}\npacked as they are"));
    Ok(())
}

/// the bytes of the images packing version `k` writes: its own RomFS and the other programs'
pub fn romfs_bytes(n: &Nup, sc: &Scan, k: &Package, base: Option<&Package>) -> Result<u64> {
    let mut t = n.tree_bytes(romfs_of(n, k, base)?);
    for (_, d) in sibling_romfs(n, sc, k) {
        t += n.tree_bytes(d);
    }
    for (_, _, d) in own_programs(n, sc, k)? {
        t += n.tree_bytes(d);
    }
    Ok(t)
}

fn stamp_path(dst: &Path) -> PathBuf {
    tmp_beside(dst, ".inputs.json")
}

/// A DirectArchive image to write: its container, relative to Documents, and whether every file is one raw extent of it, which the host
/// reads itself (`romfs_src`), or some are compressed and the app reads them for it (`romfs_nup`)
struct Direct {
    container: PathBuf,
    raw: bool,
}

/// The mode [`write_image`] picks for `ents`: `Ok` for a DirectArchive image (`IBUILDER_ROMFS_SOURCE=1`), `Err(None)` when it is not asked
/// for, `Err(Some(why))` when it is asked for but the data must be packed into the image (the reason goes to the log).
fn direct_mode(
    n: &Nup,
    ents: &[Entry],
    opts: &Options,
) -> std::result::Result<Direct, Option<String>> {
    if !opts.romfs_source {
        return Err(None);
    }
    let files = || ents.iter().filter(|e| !e.is_dir).map(|e| e.node);
    let raw = files().all(|i| n.files[i as usize].codec == 0);
    if !raw {
        crate::romfs_nup::check(n, files()).map_err(|e| Some(e.to_string()))?;
    }
    // The sidecar names its container **relative to Documents** (never an absolute
    // `/var/mobile/Containers/...` path).  A container outside that root cannot be named that way.
    crate::romfs_src::documents_root()
        .and_then(|root| crate::romfs_src::relative_to(&root, &n.path))
        .map(|container| Direct { container, raw })
        .map_err(|e| Some(format!("{e}; packing the data into the image instead")))
}

/// Whether the image at `dst` is of the mode wanted now: a full image (`DMROMFS1`) when `direct` is
/// None, else a DirectArchive one (`DMROMFS2`) whose sidecar names the container at `direct`
/// (relative to Documents) -- a container moved or renamed since leaves a sidecar naming the old path.
fn mode_matches(dst: &Path, direct: Option<&Direct>) -> bool {
    let mut magic = [0u8; 8];
    let Ok(f) = std::fs::File::open(dst) else {
        return false;
    };
    if f.read_exact_at(&mut magic, 0).is_err() {
        return false;
    }
    let is_direct = &magic == crate::romfs_src::IMG_MAGIC_SOURCE;
    let Some(direct) = direct else {
        return !is_direct;
    };
    if !is_direct {
        return false;
    }
    let Ok(root) = crate::romfs_src::documents_root() else {
        return false;
    };
    let src = crate::romfs_nca::sidecar_path(dst);
    let container = if direct.raw {
        crate::romfs_src::read_sidecar_within(&root, &src).map(|(c, _)| PathBuf::from(c))
    } else {
        crate::romfs_nup::container_of(&root, &src).map(|(c, _)| c)
    };
    container.is_ok_and(|c| c == root.join(&direct.container))
}

fn reusable(dst: &Path, digest: &str, direct: Option<&Direct>) -> bool {
    let Ok(text) = std::fs::read_to_string(stamp_path(dst)) else {
        return false;
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
        return false;
    };
    let Ok(id) = sys::file_identity(dst) else {
        return false;
    };
    if v.get("source").and_then(|s| s.as_str()) != Some(digest)
        || v.get("image") != Some(&serde_json::json!(id))
    {
        return false;
    }
    // A DirectArchive image (`DMROMFS2`) leaves its data region as a hole and cannot be read without its `<dst>.src` sidecar; if the sidecar is missing or damaged, force a repack.
    // The digest covers neither the mode nor the container's path: an image of the other mode (DirectArchive switched on or off), or whose
    // sidecar names where the container was before a move, is packed again.
    crate::image_data::sidecar_of(dst).is_ok() && mode_matches(dst, direct)
}

fn stamp(dst: &Path, digest: &str, image: [u64; 4]) -> Result<()> {
    let sp = stamp_path(dst);
    let body = serde_json::json!({"source": digest, "image": image}).to_string();
    hc_core::util::write_atomic(&sp, body.as_bytes()).map_err(|e| Error::Msg(e.to_string()))
}

/// The identity of the tree this crate would pack: the TOC's hash covers every name and file hash. (The Python hashes its own scripts too;
/// a stamp of the other packer never matches, and the image is then checked against the container's hashes: `Verified`.)
fn image_digest(n: &Nup, d: u32) -> String {
    let mut h = Sha256::new();
    h.update(b"ibuilder-nup romfs image 1\0");
    h.update(n.toc_sha);
    h.update(d.to_le_bytes());
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// `verified(n, ents, dst)`: the identity of the image at `dst` when it is, byte for byte, what `write` makes of `ents` now (the header and the index,
/// and each file's bytes with the container's SHA-256), and it stayed the same while being read; else None.
pub fn verify_image(
    n: &Nup,
    ents: &[Entry],
    dst: &Path,
    opts: &Options,
    step: &str,
) -> Result<Option<[u64; 4]>> {
    use rayon::prelude::*;
    let mut ents: Vec<Entry> = ents.to_vec();
    let end = romfs::assign_offsets(n, &mut ents)?;
    let (head, idx) = romfs::layout(&ents, end)?;
    let before = match sys::file_identity(dst) {
        Ok(b) => b,
        Err(_) => return Ok(None),
    };
    if before[1] != end + idx.len() as u64 {
        return Ok(None);
    }
    let Ok(f) = std::fs::File::open(dst) else {
        return Ok(None);
    };
    let mut hb = vec![0u8; head.len()];
    if f.read_exact_at(&mut hb, 0).is_err() || hb != head {
        return Ok(None);
    }
    let mut ib = vec![0u8; idx.len()];
    if f.read_exact_at(&mut ib, end).is_err() || ib != idx {
        return Ok(None);
    }
    let files: Vec<(u32, u64, u64)> = ents
        .iter()
        .filter(|e| !e.is_dir)
        .map(|e| (e.node, e.a, e.b))
        .collect();
    let total: u64 = files
        .iter()
        .try_fold(0u64, |acc, x| acc.checked_add(x.2))
        .ok_or_else(|| Error::Msg("RomFS total size overflows u64".into()))?;
    let meter = Meter::new(step, opts, total, files.len() as u64);
    let bad = AtomicBool::new(false);
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(opts.pool_threads())
        .build()
        .map_err(|e| Error::Msg(format!("thread pool: {e}")))?;
    let halt = AtomicBool::new(false);
    let r: Result<()> = pool.install(|| {
        files
            .par_iter()
            .try_for_each_init(Vec::new, |buf, &(node, off, size)| -> Result<()> {
                if bad.load(Ordering::Relaxed) {
                    return Ok(());
                }
                if opts.cancelled() {
                    halt.store(true, Ordering::Relaxed);
                    return Err(Error::Cancelled);
                }
                match romfs::hash_range(&f, off, size, &opts.cancel, buf)? {
                    Some(h) if h == n.file_sha(node as usize) => {}
                    _ => bad.store(true, Ordering::Relaxed),
                }
                meter.add_bytes(size);
                meter.file_done();
                Ok(())
            })
    });
    r?;
    meter.report(true);
    if bad.load(Ordering::Relaxed) {
        return Ok(None);
    }
    Ok(if sys::file_identity(dst).ok() == Some(before) {
        Some(before)
    } else {
        None
    })
}

/// A worker's failure: the first real one is kept (the others fail with `Cancelled` because the halt flag is set), and the rest stop.
fn note_error(first: &Mutex<Option<Error>>, halt: &AtomicBool, e: &Error) {
    if !matches!(e, Error::Cancelled) {
        let mut g = first.lock().unwrap();
        if g.is_none() {
            *g = Some(match e {
                Error::Msg(m) => Error::Msg(m.clone()),
                Error::Io(io) => Error::Io(std::io::Error::new(io.kind(), io.to_string())),
                Error::Cancelled => Error::Cancelled,
            });
        }
    }
    halt.store(true, Ordering::Relaxed);
}

/// The outcome of a parallel loop: the first real error, else a user's cancellation, else Ok.
fn finish_parallel(r: Result<()>, first: Mutex<Option<Error>>, opts: &Options) -> Result<()> {
    if let Some(e) = first.into_inner().unwrap() {
        return Err(e);
    }
    if opts.cancelled() {
        return Err(Error::Cancelled);
    }
    r
}

/// Page granularity for parallel positioned writes into a sparse file (16 KiB covers both 4 KiB
/// macOS APFS blocks and 16 KiB iOS ARM64 pages). Two threads writing disjoint byte ranges inside
/// the same page of a sparse file trigger an APFS zero-fill race (G-8.4.6 / C-8.4.1).
const WRITE_PAGE_SIZE: u64 = 16 * 1024;
const PAGE_LOCK_STRIPES: usize = 256;

/// Serializes partial-page `write_all_at` calls that touch the same 16 KiB page while leaving
/// complete interior pages unlocked. Holds at most one lock at a time (no deadlock possible).
struct PageLockedWriter<'a> {
    file: &'a std::fs::File,
    locks: Vec<Mutex<()>>,
}

impl<'a> PageLockedWriter<'a> {
    fn new(file: &'a std::fs::File) -> Self {
        let locks = (0..PAGE_LOCK_STRIPES).map(|_| Mutex::new(())).collect();
        Self { file, locks }
    }

    fn lock_page(&self, page: u64) -> std::sync::MutexGuard<'_, ()> {
        self.locks[(page as usize) & (PAGE_LOCK_STRIPES - 1)]
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    fn write_all_at(&self, mut buf: &[u8], mut pos: u64) -> std::io::Result<()> {
        if buf.is_empty() {
            return Ok(());
        }
        // Leading partial page (when `pos` is not 16 KiB-aligned).
        let rem = pos % WRITE_PAGE_SIZE;
        if rem != 0 {
            let n = buf.len().min((WRITE_PAGE_SIZE - rem) as usize);
            let _guard = self.lock_page(pos / WRITE_PAGE_SIZE);
            self.file.write_all_at(&buf[..n], pos)?;
            drop(_guard);
            buf = &buf[n..];
            pos += n as u64;
        }
        // Interior complete 16 KiB pages belong exclusively to this file (disjoint RomFS extents),
        // so they can be written in one unlocked syscall.
        let full_len = buf.len() - (buf.len() % WRITE_PAGE_SIZE as usize);
        if full_len > 0 {
            self.file.write_all_at(&buf[..full_len], pos)?;
            buf = &buf[full_len..];
            pos += full_len as u64;
        }
        // Trailing partial page (remaining `< 16 KiB` starting on a page boundary).
        if !buf.is_empty() {
            let _guard = self.lock_page(pos / WRITE_PAGE_SIZE);
            self.file.write_all_at(buf, pos)?;
        }
        Ok(())
    }
}

/// `romfs_image.write(ents, dst, copy)` with several threads: the image's data section is laid out from the container's sizes, so every file
/// goes to its own offset (positioned writes) whichever thread gets it; the index and the header are written last.
/// `src_out`: where a DirectArchive image's sidecar is written (beside the `.part`, renamed with the image by [`pack`]: the live
/// `<img>.src` is never touched before the new image replaces the old one).
fn write_image(
    n: &Nup,
    ents: &mut [Entry],
    part: &Path,
    src_out: &Path,
    opts: &Options,
    step: &str,
) -> Result<u64> {
    use rayon::prelude::*;
    let end = romfs::assign_offsets(n, ents)?;
    let (mut head, idx) = romfs::layout(ents, end)?;
    // DirectArchive (IBUILDER_ROMFS_SOURCE=1): the data stays in the container when [`direct_mode`]
    // allows it; else the full pack runs instead (the log says why).
    let direct = direct_mode(n, ents, opts)
        .map_err(|why| {
            if let (Some(why), Some(say)) = (why, &opts.say) {
                say(&format!("DirectArchive: {why}"));
            }
        })
        .ok();
    if let Some(direct) = direct {
        let files = || ents.iter().filter(|e| !e.is_dir);
        let total: u64 = files().map(|e| e.b).sum();
        head[..8].copy_from_slice(crate::romfs_src::IMG_MAGIC_SOURCE);
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(part)?;
        // A sparse file: the header and the index are the only bytes written, the data region is a
        // hole the patched host never reads (it translates the offset into the container).
        file.set_len(end + idx.len() as u64)?;
        let src = src_out.to_path_buf();
        if direct.raw {
            let segs: Vec<_> = files()
                .map(|e| crate::romfs_src::Segment {
                    img_off: e.a,
                    len: e.b,
                    src_off: n.files[e.node as usize].eoff,
                })
                .collect();
            crate::romfs_src::write_sidecar(&src, &n.path, &segs)?;
        } else {
            let segs: Vec<_> = files()
                .map(|e| crate::romfs_nup::Segment {
                    img_off: e.a,
                    len: e.b,
                    file: e.node,
                })
                .collect();
            let root = crate::romfs_src::documents_root()?;
            crate::romfs_nup::write_sidecar(&root, &src, n, &segs)?;
        }
        file.write_all_at(&idx, end)?;
        file.write_all_at(&head, 0)?;
        file.sync_all().ok();
        if let Some(say) = &opts.say {
            say(&format!(
                "DirectArchive: image without data ({} files, {:.2} GB stay in {}), sidecar {}",
                files().count(),
                total as f64 / 1e9,
                n.path.display(),
                src.display()
            ));
        }
        return Ok(end + idx.len() as u64);
    }
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(part)?;
    file.set_len(end + idx.len() as u64)?;
    let files: Vec<(u32, u64)> = ents
        .iter()
        .filter(|e| !e.is_dir)
        .map(|e| (e.node, e.a))
        .collect();
    let total: u64 = files
        .iter()
        .try_fold(0u64, |acc, &(node, _)| {
            acc.checked_add(n.file_size(node as usize))
        })
        .ok_or_else(|| Error::Msg("RomFS total size overflows u64".into()))?;
    let meter = Meter::new(step, opts, total, files.len() as u64);
    let halt = AtomicBool::new(false);
    let first_err: Mutex<Option<Error>> = Mutex::new(None);
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(opts.pool_threads())
        .build()
        .map_err(|e| Error::Msg(format!("thread pool: {e}")))?;
    let writer = PageLockedWriter::new(&file);
    let r: Result<()> = pool.install(|| {
        files.par_iter().try_for_each(|&(node, off)| -> Result<()> {
            if halt.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
            let mut pos = off;
            let r = n.copy_with(
                node as usize,
                &mut |c| {
                    writer.write_all_at(c, pos)?;
                    pos += c.len() as u64;
                    Ok(())
                },
                &halt,
                &mut |b| {
                    meter.add_bytes(b);
                    if opts.cancelled() {
                        halt.store(true, Ordering::Relaxed);
                    }
                },
            );
            match r {
                Ok(_) => {
                    meter.file_done();
                    Ok(())
                }
                Err(e) => {
                    note_error(&first_err, &halt, &e);
                    Err(e)
                }
            }
        })
    });
    finish_parallel(r, first_err, opts)?;
    meter.report(true);
    file.write_all_at(&idx, end)?;
    file.write_all_at(&head, 0)?;
    file.sync_all().ok();
    Ok(end + idx.len() as u64)
}

/// The RomFS folder `d` of the container to the image `img`. Returns how: `Kept` (the stamp says the container tree and the packer are the
/// same), `Verified` (the stamp is from another packer, but the image checks against the container's hashes: its stamp is renewed) or `Packed`.
pub fn pack(n: &Nup, d: u32, img: &Path, opts: &Options) -> Result<How> {
    let ents = romfs::entries(n, d);
    pack_entries(
        n,
        ents,
        &image_digest(n, d),
        &format!("folder {d}"),
        img,
        opts,
    )
}

/// [`pack`] of an image of `ents`, `digest` naming them and `what` saying them in the log
fn pack_entries(
    n: &Nup,
    mut ents: Vec<Entry>,
    digest: &str,
    what: &str,
    img: &Path,
    opts: &Options,
) -> Result<How> {
    if let Some(parent) = img.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let direct = direct_mode(n, &ents, opts).ok();
    if reusable(img, digest, direct.as_ref()) {
        return Ok(How::Kept);
    }
    // only a full image can check against the container's hashes; a full one while DirectArchive is wanted is packed again (its data freed)
    if img.is_file() && direct.is_none() {
        // a packer update changes the digest, not the image: check its bytes before unpacking minutes of data again
        opts.say(&format!("checking {} against {}", img.display(), n.label));
        if let Some(identity) = verify_image(n, &ents, img, opts, "checking the image")? {
            stamp(img, digest, identity)?;
            opts.say("  kept: the image matches the container");
            return Ok(How::Verified);
        }
    }
    opts.say(&format!(
        "packing {} {what} \u{2192} {}",
        n.label,
        img.display()
    ));
    let part = tmp_beside(img, ".part");
    // the DirectArchive sidecar too is written beside the `.part` and goes live with the image: written over `<img>.src` first, a failed pack
    // left the old image paired with the new container's sidecar (a guest read lands in the wrong bytes)
    let src_part = tmp_beside(img, ".src.part");
    let _ = std::fs::remove_file(&src_part);
    let size = match write_image(n, &mut ents, &part, &src_part, opts, "unpacking") {
        Ok(s) => s,
        Err(e) => {
            let _ = std::fs::remove_file(&part);
            let _ = std::fs::remove_file(&src_part);
            return Err(e);
        }
    };
    if let Err(e) = std::fs::rename(&part, img) {
        let _ = std::fs::remove_file(&part);
        let _ = std::fs::remove_file(&src_part);
        return Err(e.into());
    }
    if src_part.is_file() {
        std::fs::rename(&src_part, crate::romfs_nca::sidecar_path(img))?;
    } else {
        // a full pack replacing an earlier DirectArchive image leaves no stale `.src` sidecar beside it
        let _ = std::fs::remove_file(crate::romfs_nca::sidecar_path(img));
    }
    stamp(img, digest, sys::file_identity(img)?)?;
    opts.say(&format!(
        "  {} entries, {:.2} GB",
        crate::nup::thousands(ents.len() as u64),
        size as f64 / (1u64 << 30) as f64
    ));
    Ok(How::Packed)
}

/// the number of bytes the image of folder `d` will have
fn image_size(n: &Nup, d: u32) -> Result<u64> {
    let mut ents = romfs::entries(n, d);
    let end = romfs::assign_offsets(n, &mut ents)?;
    let (_, idx) = romfs::layout(&ents, end)?;
    end.checked_add(idx.len() as u64)
        .ok_or_else(|| Error::Msg("the image is larger than a u64 can count".into()))
}

/// `pack_version`: one version (the base package, or an update package) into `out/ExeFS`, `out/RomFS.img` and its control data, and
/// `out/romfs_programs/<index>.img` for each other program of the application; returns how this program's image was got
pub fn pack_version(
    n: &Nup,
    sc: &Scan,
    k: &Package,
    base: Option<&Package>,
    out: &Path,
    opts: &Options,
) -> Result<How> {
    if k.exefs == NO_DIR
        || n.child(k.exefs, b"main").is_none()
        || n.child(k.exefs, b"main.npdm").is_none()
    {
        bail!("{}: no exefs/main and exefs/main.npdm", k.name);
    }
    let npdm = n.read(n.child(k.exefs, b"main.npdm").unwrap())?;
    let pid = program_id(&npdm, &format!("{} exefs/main.npdm", k.name))?;
    if pid != sc.program_id {
        bail!(
            "{}: program ID {pid:016X}, the base is {:016X}",
            k.name,
            sc.program_id
        );
    }
    let d = romfs_of(n, k, base)?;
    std::fs::create_dir_all(out)?;
    exefs(n, k, &out.join("ExeFS"), opts)?;
    let mut others: Vec<(String, u32, u32)> = sibling_romfs(n, sc, k)
        .into_iter()
        .map(|(idx, sd)| (format!("{idx}.img"), sd, idx))
        .collect();
    let progs = out.join(PROGRAMS);
    // the upgrade split: the whole RomFS is program 0's image, the program's own is the stub
    let split = upgrade_split(n, sc, d);
    let how = match &split {
        Some(s) => {
            opts.say(&format!(
                "upgrade pack: the flattened RomFS is program 0's ({PROGRAMS}/0.img), program {} keeps its {}",
                sc.program_id & 0xFFF,
                s.holds
            ));
            pack(n, d, &progs.join("0.img"), opts)?;
            if s.keep_base_shaders {
                let _ = std::fs::remove_file(progs.join("0.img.staged"));
            } else {
                // the shader split leaves out an image marked so: program 0's shaders are not this program's
                write_whole(&progs.join("0.img.staged"), b"upgrade split\n")?;
            }
            let digest = format!("{} {}", s.tag, image_digest(n, d));
            others.push(("0.img".into(), d, 0));
            let (stub, what) = (s.stub.clone(), s.holds);
            pack_entries(n, stub, &digest, what, &out.join("RomFS.img"), opts)?
        }
        None => {
            let _ = std::fs::remove_file(progs.join("0.img.staged"));
            pack(n, d, &out.join("RomFS.img"), opts)?
        }
    };
    if progs.is_dir() {
        for e in std::fs::read_dir(&progs)? {
            let e = e?;
            let nm = e.file_name().to_string_lossy().into_owned();
            // an image and the files beside it (its stamp)
            if !others
                .iter()
                .any(|(w, _, _)| nm == *w || nm.starts_with(&format!("{w}.")))
            {
                let _ = std::fs::remove_file(e.path());
            }
        }
        if others.is_empty() {
            let _ = std::fs::remove_dir(&progs);
        }
    }
    for (name, sd, idx) in &others {
        if split.is_some() && *idx == 0 {
            continue;
        }
        opts.say(&format!(
            "program {} of the application ({:016X}): its RomFS \u{2192} {PROGRAMS}/{name}",
            name.trim_end_matches(".img"),
            sc.siblings[idx].program_id
        ));
        std::fs::create_dir_all(&progs)?;
        pack(n, *sd, &progs.join(name), opts)?;
    }
    pack_own_programs(n, sc, k, out, opts)?;
    control(
        n,
        k,
        out,
        if base.is_none() {
            Some(app_package(n))
        } else {
            None
        },
        base,
        opts,
    )?;
    Ok(how)
}

/// The programs of their own, each into `out/program/<index>/`, and their list; what an earlier version or game left there goes.
fn pack_own_programs(n: &Nup, sc: &Scan, k: &Package, out: &Path, opts: &Options) -> Result<()> {
    let own = own_programs(n, sc, k)?;
    let (root, list) = (out.join(OWN_PROGRAMS), out.join(OWN_PROGRAMS_LIST));
    // the list says the folder is ours to prune
    if list.is_file() {
        if own.is_empty() {
            let _ = std::fs::remove_dir_all(&root);
            std::fs::remove_file(&list)?;
        } else {
            for e in std::fs::read_dir(&root).into_iter().flatten().flatten() {
                let name = e.file_name();
                if !own.iter().any(|(i, ..)| name == i.to_string().as_str()) {
                    remove_any(&e.path());
                }
            }
        }
    }
    if own.is_empty() {
        return Ok(());
    }
    let mut rows = format!("# index\ttitle_id\n0\t{:016X}\n", sc.program_id);
    for (idx, p, d) in own {
        let pid = sc.siblings[&idx].program_id;
        if p.exefs == NO_DIR
            || n.child(p.exefs, b"main").is_none()
            || n.child(p.exefs, b"main.npdm").is_none()
        {
            bail!("{}: no exefs/main and exefs/main.npdm", p.name);
        }
        opts.say(&format!(
            "program {idx} of the application ({pid:016X}): a program of its own \u{2192} {OWN_PROGRAMS}/{idx}/"
        ));
        let dir = root.join(idx.to_string());
        std::fs::create_dir_all(&dir)?;
        exefs(n, p, &dir.join("ExeFS"), opts)?;
        pack(n, d, &dir.join("RomFS.img"), opts)?;
        rows.push_str(&format!("{idx}\t{pid:016X}\n"));
    }
    write_whole(&list, rows.as_bytes())?;
    Ok(())
}

/// `pack_version` without the RomFS: the ExeFS and the control data only (what a build needs to look at the code before it unpacks 25 GB)
pub fn pack_exefs_only(
    n: &Nup,
    sc: &Scan,
    k: &Package,
    base: Option<&Package>,
    out: &Path,
    opts: &Options,
) -> Result<()> {
    if k.exefs == NO_DIR
        || n.child(k.exefs, b"main").is_none()
        || n.child(k.exefs, b"main.npdm").is_none()
    {
        bail!("{}: no exefs/main and exefs/main.npdm", k.name);
    }
    let npdm = n.read(n.child(k.exefs, b"main.npdm").unwrap())?;
    let pid = program_id(&npdm, &format!("{} exefs/main.npdm", k.name))?;
    if pid != sc.program_id {
        bail!(
            "{}: program ID {pid:016X}, the base is {:016X}",
            k.name,
            sc.program_id
        );
    }
    std::fs::create_dir_all(out)?;
    exefs(n, k, &out.join("ExeFS"), opts)?;
    control(
        n,
        k,
        out,
        if base.is_none() {
            Some(app_package(n))
        } else {
            None
        },
        base,
        opts,
    )
}

/// `pack_dlc`: `{DLC title ID: package}` into `aoc/<index>.img` (index = title ID minus the add-on content base ID scan found). The images of DLC no
/// longer in the container are the caller's to drop ([`crate::dlc::prune`]): `aoc/` also holds those of the DLC attached from other files
pub fn pack_dlc(n: &Nup, sc: &Scan, aoc: &Path, opts: &Options) -> Result<()> {
    for (tid, k) in &sc.dlc {
        std::fs::create_dir_all(aoc)?;
        let img = aoc.join(format!("{}.img", tid - sc.aoc_base));
        pack(n, n.packages[*k].romfs, &img, opts)?;
    }
    Ok(())
}

/// the nearest existing ancestor of `p` (a volume to ask about free space)
pub(crate) fn existing_ancestor(p: &Path) -> PathBuf {
    let mut q = p.to_path_buf();
    while !q.exists() {
        if !q.pop() {
            return PathBuf::from(".");
        }
    }
    q
}

/// The bytes the image of folder `d` writes: its whole data, or only its header and index when it is a DirectArchive image (the data
/// region is a hole).
fn image_need(n: &Nup, d: u32, opts: &Options) -> Result<u64> {
    let mut ents = romfs::entries(n, d);
    if direct_mode(n, &ents, opts).is_err() {
        return Ok(n.tree_bytes(d));
    }
    let end = romfs::assign_offsets(n, &mut ents)?;
    let (head, idx) = romfs::layout(&ents, end)?;
    Ok((head.len() + idx.len()) as u64)
}

/// The Python's `extract_nup` check: the bytes the images need plus 512 MiB against the free space of the volume. The images are this version's,
/// its other programs' and, when `aoc` is given, the DLC's; a DirectArchive image counts only its index. An image that is already there at the
/// size this container's RomFS gives is not asked for again (a repeat run keeps or verifies it; the Python would refuse it when the volume is
/// nearly full, though nothing is written).
pub fn check_space(
    n: &Nup,
    sc: &Scan,
    k: &Package,
    base: Option<&Package>,
    extract: &Path,
    aoc: Option<&Path>,
    opts: &Options,
) -> Result<()> {
    let images = images_of(n, sc, k, base, extract, aoc)?;
    let Some(have) = opts.free(&existing_ancestor(extract)) else {
        return Ok(());
    };
    let mut need = SPACE_MARGIN;
    for (_, d) in &images {
        need = need.saturating_add(image_need(n, *d, opts)?);
    }
    if have >= need {
        return Ok(());
    }
    let (mut missing, mut all_there) = (0u64, true);
    for (img, d) in &images {
        let ents = romfs::entries(n, *d);
        let want_direct = direct_mode(n, &ents, opts).is_ok();
        let magic_ok = std::fs::File::open(img)
            .and_then(|mut f| {
                let mut m = [0u8; 8];
                std::io::Read::read_exact(&mut f, &mut m)?;
                Ok(m)
            })
            .map(|m| {
                if want_direct {
                    &m == crate::romfs_src::IMG_MAGIC_SOURCE
                } else {
                    &m == crate::romfs::MAGIC
                }
            })
            .unwrap_or(false);
        let there = magic_ok
            && std::fs::metadata(img)
                .map(|m| image_size(n, *d).map(|w| w == m.len()).unwrap_or(false))
                .unwrap_or(false);
        if !there {
            all_there = false;
            missing = missing.saturating_add(image_need(n, *d, opts)?);
        }
    }
    if all_there || have >= missing.saturating_add(SPACE_MARGIN) {
        return Ok(());
    }
    bail!(
        "not enough space for {}: about {:.1} GB needed, {:.1} GB free",
        n.label,
        need as f64 / (1u64 << 30) as f64,
        have as f64 / (1u64 << 30) as f64
    )
}

/// The images a build of `k` writes: where each goes, and its folder of the container.
fn images_of(
    n: &Nup,
    sc: &Scan,
    k: &Package,
    base: Option<&Package>,
    extract: &Path,
    aoc: Option<&Path>,
) -> Result<Vec<(PathBuf, u32)>> {
    let own = romfs_of(n, k, base)?;
    // with the upgrade split the whole RomFS goes to program 0's image; the stub in its place is a few files, within the margin
    let main = if upgrade_split(n, sc, own).is_some() {
        extract.join(PROGRAMS).join("0.img")
    } else {
        extract.join("RomFS.img")
    };
    let mut images = vec![(main, own)];
    for (idx, d) in sibling_romfs(n, sc, k) {
        images.push((extract.join(PROGRAMS).join(format!("{idx}.img")), d));
    }
    for (idx, _, d) in own_programs(n, sc, k)? {
        let dir = extract.join(OWN_PROGRAMS).join(idx.to_string());
        images.push((dir.join("RomFS.img"), d));
    }
    if let Some(aoc) = aoc {
        for (tid, ki) in &sc.dlc {
            let d = n.packages[*ki].romfs;
            if d != NO_DIR {
                images.push((aoc.join(format!("{}.img", tid - sc.aoc_base)), d));
            }
        }
    }
    Ok(images)
}

/// What a build of the container writes for the game's own files, before it starts: the images of the version it takes by itself (the newest), of its other programs and of its
/// DLC. Next to nothing when they are read in place, the whole data of those that are packed (the container is outside Documents, or stores large files as zstd frames).
pub fn game_bytes(n: &Nup) -> Result<u64> {
    let sc = scan(n, None)?;
    let Some(ki) = package_of(&sc, newest_version(&sc)) else {
        bail!("{} holds no game to run", n.label)
    };
    let (k, base) = (&n.packages[ki], sc.base.map(|b| &n.packages[b]));
    let opts = Options {
        romfs_source: true,
        ..Options::default()
    };
    let nowhere = Path::new("");
    (images_of(n, &sc, k, base, nowhere, Some(nowhere))?.iter()).try_fold(0u64, |sum, (_, d)| {
        Ok(sum.saturating_add(image_need(n, *d, &opts)?))
    })
}

/// What [`extract_application`] did
#[derive(Debug, Clone)]
pub struct Extracted {
    /// the title ID (the program ID packed), `%016X`
    pub title_id: String,
    pub program_id: u64,
    pub application: u64,
    /// the program IDs of the container's other programs, by index
    pub siblings: Vec<u64>,
    pub version: u32,
    pub package: String,
    pub has_base: bool,
    /// the indices of the container's DLC (`aoc/<index>.img`)
    pub dlc: Vec<u32>,
    pub how: How,
}

/// `gameapp_pipeline.extract_nup`: the newest version of the container into `extract` (and its DLC into `aoc`, when given), as the app's stage 1 does.
///
/// `aoc`: where the DLC go, given the title id (`Documents/games/<title id>/aoc`: the id is only known once the container is read). `nup` is a container already
/// opened (to choose its zstd decoder); `program` / `version` pick a program of a Switch 2 Edition and an update (default: the highest program, the newest update).
pub fn extract_application(
    nup_path: &Path,
    extract: &Path,
    aoc: Option<&dyn Fn(&str) -> PathBuf>,
    program: Option<u32>,
    version: Option<u32>,
    nup: Option<Nup>,
    opts: &Options,
) -> Result<Extracted> {
    let n = match nup {
        Some(n) => n,
        None => Nup::open(nup_path)?,
    };
    let mut sc = scan(&n, program)?;
    if let Some(keys) = &opts.program_keys {
        // `scan_nup`: a profile's program_of names the program the game starts in: that program of the NUP is packed first
        if program.is_none()
            && let Some(first) = keys(sc.program_id).program_of
            && let Some((&idx, _)) = sc.siblings.iter().find(|(_, s)| s.program_id == first)
        {
            sc = scan(&n, Some(idx))?;
        }
    }
    // the programs of a collection, and those its profile packs into the app, are programs of their own (the list is program 0's)
    if sc.program_id & 0xFFF == 0 {
        let own = opts
            .program_keys
            .as_ref()
            .map(|keys| keys(sc.program_id).programs)
            .unwrap_or_default();
        sc.apart = sc
            .siblings
            .iter()
            .filter(|(i, s)| **i != 0 && (sc.multi_program || own.contains(&s.program_id)))
            .map(|(i, _)| *i)
            .collect();
    }
    let ver = match version {
        Some(v) => {
            if v != 0 && !sc.versions.contains_key(&v) {
                let have: Vec<String> = sc.versions.keys().map(|v| v.to_string()).collect();
                bail!(
                    "no update {v} in {} (have: {})",
                    n.label,
                    if have.is_empty() {
                        "none".into()
                    } else {
                        have.join(", ")
                    }
                );
            }
            v
        }
        None => newest_version(&sc),
    };
    let ki = package_of(&sc, ver);
    let Some(ki) = ki else {
        bail!(
            "{} holds no base game and no standalone update to run",
            n.label
        )
    };
    let k = &n.packages[ki];
    let base = sc.base.map(|b| &n.packages[b]);
    if base.is_none() {
        opts.say(NO_BASE);
    }
    let aoc_dir = match aoc {
        Some(aoc) if !sc.dlc.is_empty() => Some(aoc(&format!("{:016X}", sc.program_id))),
        _ => None,
    };
    check_space(&n, &sc, k, base, extract, aoc_dir.as_deref(), opts)?;
    let mut folders = vec![(None, romfs_of(&n, k, base)?)];
    folders.extend(
        sibling_romfs(&n, &sc, k)
            .into_iter()
            .map(|(i, d)| (Some(i), d)),
    );
    folders.extend(
        own_programs(&n, &sc, k)?
            .into_iter()
            .map(|(i, _, d)| (Some(i), d)),
    );
    check_formats(&n, &folders, extract, opts)?;
    // what an earlier game left that this one may not carry: its control data (its other programs' images are pruned by `pack_version`, which keeps
    // this game's own: `check_space` counted on them being kept, and deleting them here unpacked them again, with the space it had not found)
    for leaf in ["control.nacp", "icon.jpg", "RomFS.img.id"] {
        let _ = std::fs::remove_file(extract.join(leaf));
    }
    opts.say(&format!(
        "nup: {:016X} version {ver} ({}){}, {} DLC",
        sc.program_id,
        k.name,
        if base.is_some() { "" } else { ", no base game" },
        sc.dlc.len()
    ));
    let how = pack_version(&n, &sc, k, base, extract, opts)?;
    if let Some(aoc) = &aoc_dir {
        pack_dlc(&n, &sc, aoc, opts)?;
    }
    Ok(Extracted {
        title_id: format!("{:016X}", sc.program_id),
        program_id: sc.program_id,
        application: sc.application,
        siblings: sc.siblings.values().map(|s| s.program_id).collect(),
        version: ver,
        package: k.name.clone(),
        has_base: base.is_some(),
        dlc: sc.dlc.keys().map(|t| (t - sc.aoc_base) as u32).collect(),
        how,
    })
}

/// Reads and checks every file of the container against its SHA-256 without writing anything (the container's own hashes are the oracle:
/// no second copy of the game is needed to check it). Returns (files, uncompressed bytes).
pub fn verify_container(n: &Nup, opts: &Options) -> Result<(u64, u64)> {
    use rayon::prelude::*;
    let total: u64 = (0..n.file_count()).map(|i| n.file_size(i)).sum();
    let meter = Meter::new("verifying", opts, total, n.file_count() as u64);
    let halt = AtomicBool::new(false);
    let first_err: Mutex<Option<Error>> = Mutex::new(None);
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(opts.pool_threads())
        .build()
        .map_err(|e| Error::Msg(format!("thread pool: {e}")))?;
    let r: Result<()> = pool.install(|| {
        (0..n.file_count())
            .into_par_iter()
            .try_for_each(|i| -> Result<()> {
                if halt.load(Ordering::Relaxed) {
                    return Err(Error::Cancelled);
                }
                let r = n.copy_with(i, &mut |_| Ok(()), &halt, &mut |b| {
                    meter.add_bytes(b);
                    if opts.cancelled() {
                        halt.store(true, Ordering::Relaxed);
                    }
                });
                match r {
                    Ok(_) => {
                        meter.file_done();
                        Ok(())
                    }
                    Err(e) => {
                        note_error(&first_err, &halt, &e);
                        Err(e)
                    }
                }
            })
    });
    finish_parallel(r, first_err, opts)?;
    meter.report(true);
    Ok((n.file_count() as u64, total))
}

pub use crate::romfs::read_index;

#[cfg(test)]
mod write_whole_tests {
    use super::write_whole;

    /// `control.nacp` / `icon.jpg` beside an extraction: replaced whole (a `.part` beside, then a rename) or not at all
    #[test]
    fn a_file_is_replaced_whole_or_not_at_all() {
        let base = std::env::var("IBUILDER_TEST_TMP")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|_| std::env::temp_dir());
        let d = base.join(format!("ibuilder-nup-write-whole-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let f = d.join("control.nacp");
        write_whole(&f, b"first").unwrap();
        assert_eq!(std::fs::read(&f).unwrap(), b"first");
        assert!(!d.join("control.nacp.part").exists());
        // the .part cannot be written (a folder is in its place): the old file stays, and nothing is left behind
        std::fs::create_dir(d.join("control.nacp.part")).unwrap();
        assert!(write_whole(&f, b"second").is_err());
        assert_eq!(std::fs::read(&f).unwrap(), b"first");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// G-8.4.6: many small 16-byte-aligned files and multi-page files written in parallel into a
    /// `set_len` sparse file must never corrupt shared 4 KiB / 16 KiB APFS pages.
    #[test]
    fn parallel_page_locked_writes_preserve_small_and_multipage_files() {
        use super::PageLockedWriter;
        use rayon::prelude::*;

        let base = std::env::var("IBUILDER_TEST_TMP")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|_| std::env::temp_dir());
        let d = base.join(format!("ibuilder-nup-g846-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();

        // Build ~1,200 disjoint 16-byte-aligned extents mixing tiny files (sharing 4/16 KiB pages)
        // and multi-page files (crossing multiple 16 KiB boundaries, delivered in unaligned chunks).
        let mut extents: Vec<(u64, Vec<u8>)> = Vec::with_capacity(1200);
        let mut cursor: u64 = 0x20; // RomFS header offset (non-page-aligned, just like real images)
        for i in 0u32..1200 {
            let len: usize = match i % 25 {
                0 => 40_000 + (i as usize % 7) * 137, // spans multiple 16 KiB pages
                1 => 16_384,                          // exact 16 KiB
                2 => 4_096,                           // exact 4 KiB
                _ => 17 + ((i as usize * 97) % 1500), // small files packing many per 16 KiB page
            };
            let mut data = vec![0u8; len];
            for (j, b) in data.iter_mut().enumerate() {
                // Non-zero deterministic pattern so any APFS zero-fill hole stands out immediately.
                let v = ((i.wrapping_mul(31) ^ (j as u32).wrapping_mul(17)) & 0xff) as u8;
                *b = if v == 0 { 0xA5 } else { v };
            }
            extents.push((cursor, data));
            cursor = (cursor + len as u64 + 15) & !15; // 16-byte RomFS alignment
        }
        let total_len = cursor;

        let mut expected = vec![0u8; total_len as usize];
        for (off, data) in &extents {
            expected[*off as usize..*off as usize + data.len()].copy_from_slice(data);
        }

        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(8)
            .build()
            .unwrap();

        // Run multiple iterations to catch intermittent APFS sparse-file races.
        for run in 0..4 {
            let path = d.join(format!("romfs-{run}.img"));
            let file = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .open(&path)
                .unwrap();
            file.set_len(total_len).unwrap();
            let writer = PageLockedWriter::new(&file);
            pool.install(|| {
                extents.par_iter().try_for_each(|(off, data)| {
                    // Split larger files into unaligned chunks (like zstd decompression output).
                    let mut pos = *off;
                    for chunk in data.chunks(5003) {
                        writer.write_all_at(chunk, pos)?;
                        pos += chunk.len() as u64;
                    }
                    Ok::<(), std::io::Error>(())
                })
            })
            .unwrap();
            file.sync_all().ok();
            drop(file);

            let actual = std::fs::read(&path).unwrap();
            assert_eq!(actual.len(), expected.len(), "run {run}: length mismatch");
            if actual != expected {
                let first_diff = actual
                    .iter()
                    .zip(expected.iter())
                    .position(|(a, b)| a != b)
                    .unwrap();
                panic!(
                    "run {run}: byte mismatch at offset {first_diff:#x}: got {:#x}, expected {:#x}",
                    actual[first_diff], expected[first_diff]
                );
            }
        }

        let _ = std::fs::remove_dir_all(&d);
    }
}
