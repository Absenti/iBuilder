//! Unpacked console dump & Switch 2 KaiDump folder reader.
//!
//! Mirrors `scripts/pack_dump.py` from `nxnative`: discovers and validates already-extracted game
//! folders so the pipeline can read them without keys or package containers.
//!
//! Supported layouts:
//! - Standard dump:
//!   - `base/exefs/` (`main`, `main.npdm`, …) and optional `base/romfs/`
//!   - `updates/<decimal_version>/exefs/` and `updates/<decimal_version>/romfs/` (optional; a dump
//!     may contain only `updates/<version>/` with no `base/`)
//!   - `dlc/<hex_dlc_title_id>/<n>/romfs/` or `dlc/<hex_dlc_title_id>/romfs/` (optional)
//! - Flat single-version dump: `exefs/` and `romfs/` directly at the root (counts as `base/`)
//! - Switch 2 Edition KaiDump: `game_switch1/` (program index 0) and `game_switch2/` (program
//!   index != 0), each with `exefs/` and `romfs/`.

#![deny(unsafe_code)]

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

/// Minimum size of an NPDM `META` header.
const NPDM_META_SIZE: usize = 0x80;
/// Minimum size of an NPDM `ACI0` section (enough to read the 64-bit program ID at +0x10).
const NPDM_ACI0_MIN_SIZE: usize = 0x18;
/// Offset in `control.nacp` of `(AddOnContentBaseId, SaveDataOwnerId)`.
const NACP_AOC_BASE_OFFSET: usize = 0x3070;

/// Nintendo's Control NCA `icon_<Language>.dat` names, in NACP language order.
pub const ICON_LANGS: &[&str] = &[
    "AmericanEnglish",
    "BritishEnglish",
    "Japanese",
    "French",
    "German",
    "LatinAmericanSpanish",
    "Spanish",
    "Italian",
    "Dutch",
    "CanadianFrench",
    "Portuguese",
    "Russian",
    "Korean",
    "TraditionalChinese",
    "SimplifiedChinese",
    "BrazilianPortuguese",
    "Polish",
    "Thai",
];

#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    NotADump(PathBuf),
    InvalidNpdm {
        path: PathBuf,
        reason: &'static str,
    },
    InvalidBaseTitleId {
        path: PathBuf,
        title_id: u64,
    },
    ProgramIdMismatch {
        path: PathBuf,
        found: u64,
        expected: u64,
    },
    InvalidDlc {
        path: PathBuf,
        reason: String,
    },
    MissingVersion {
        version: u32,
        available: Vec<u32>,
    },
    MissingBase {
        path: PathBuf,
        available_updates: Vec<u32>,
    },
    MissingFiles {
        path: PathBuf,
        what: &'static str,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(e) => write!(f, "I/O error: {e}"),
            Error::NotADump(p) => write!(
                f,
                "{}: no base/exefs/main.npdm with a RomFS in base/ or updates/<version>/, \
                 nor exefs/main.npdm and romfs in the folder or in updates/<version>/",
                p.display()
            ),
            Error::InvalidNpdm { path, reason } => write!(f, "{}: {reason}", path.display()),
            Error::InvalidBaseTitleId { path, title_id } => write!(
                f,
                "{}: base program ID {title_id:016X} is not a base title ID",
                path.display()
            ),
            Error::ProgramIdMismatch {
                path,
                found,
                expected,
            } => write!(
                f,
                "{}: program ID {found:016X}, expected {expected:016X}",
                path.display()
            ),
            Error::InvalidDlc { path, reason } => write!(f, "{}: {reason}", path.display()),
            Error::MissingVersion { version, available } => {
                let have = if available.is_empty() {
                    "none".to_string()
                } else {
                    available
                        .iter()
                        .map(|v| v.to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                };
                write!(f, "no updates/{version} (have: {have})")
            }
            Error::MissingBase {
                path,
                available_updates,
            } => {
                let have = available_updates
                    .iter()
                    .map(|v| v.to_string())
                    .collect::<Vec<_>>()
                    .join(", ");
                write!(
                    f,
                    "{}: no base game (base/), only updates {have}",
                    path.display()
                )
            }
            Error::MissingFiles { path, what } => write!(f, "{}: missing {what}", path.display()),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

/// Bounds-checked parser for an NPDM `META` header and its `ACI0` program ID.
pub fn parse_npdm_program_id(data: &[u8]) -> Result<u64, &'static str> {
    if data.len() < NPDM_META_SIZE || &data[..4] != b"META" {
        return Err("not an NPDM");
    }
    let off = u32::from_le_bytes(data[0x70..0x74].try_into().unwrap()) as usize;
    let size = u32::from_le_bytes(data[0x74..0x78].try_into().unwrap()) as usize;
    let end = off.checked_add(size).ok_or("no ACI0 section")?;
    if off < NPDM_META_SIZE
        || size < NPDM_ACI0_MIN_SIZE
        || end > data.len()
        || &data[off..off + 4] != b"ACI0"
    {
        return Err("no ACI0 section");
    }
    Ok(u64::from_le_bytes(
        data[off + 0x10..off + 0x18].try_into().unwrap(),
    ))
}

/// Reads the 64-bit `ACI0` program ID from a `main.npdm` file.
pub fn read_npdm_program_id(path: &Path) -> Result<u64, Error> {
    let data = fs::read(path)?;
    parse_npdm_program_id(&data).map_err(|reason| Error::InvalidNpdm {
        path: path.to_path_buf(),
        reason,
    })
}

/// Reads `(owner_id, aoc_base_id)` from `control.nacp` bytes at offset `0x3070`.
pub fn parse_nacp_ids(data: &[u8]) -> (Option<u64>, Option<u64>) {
    if data.len() < NACP_AOC_BASE_OFFSET + 16 {
        return (None, None);
    }
    let aoc = u64::from_le_bytes(
        data[NACP_AOC_BASE_OFFSET..NACP_AOC_BASE_OFFSET + 8]
            .try_into()
            .unwrap(),
    );
    let owner = u64::from_le_bytes(
        data[NACP_AOC_BASE_OFFSET + 8..NACP_AOC_BASE_OFFSET + 16]
            .try_into()
            .unwrap(),
    );
    ((owner != 0).then_some(owner), (aoc != 0).then_some(aoc))
}

/// Returns `true` when `dir/exefs/main.npdm` exists as a regular file.
pub fn has_code(dir: &Path) -> bool {
    dir.join("exefs").join("main.npdm").is_file()
}

/// Returns `true` when `dir` holds both `exefs/main.npdm` and a `romfs/` directory.
pub fn is_version(dir: &Path) -> bool {
    has_code(dir) && dir.join("romfs").is_dir()
}

/// Discovers `{version: updates/<version>/}` under `folder/updates/` for decimal directory names.
pub fn discover_updates(folder: &Path) -> BTreeMap<u32, PathBuf> {
    let mut out = BTreeMap::new();
    let u = folder.join("updates");
    let Ok(rd) = fs::read_dir(&u) else {
        return out;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !name.is_empty()
            && name.bytes().all(|b| b.is_ascii_digit())
            && let Ok(ver) = name.parse::<u32>()
        {
            out.insert(ver, path);
        }
    }
    out
}

/// Discovers Switch 2 Edition KaiDump programs (`game_switch1/` = program 0, `game_switch2/` =
/// program index `!= 0`). Returns an empty map cleanly on invalid or colliding `main.npdm`.
pub fn discover_kaidump_programs(folder: &Path) -> BTreeMap<u16, PathBuf> {
    let s1 = folder.join("game_switch1");
    let s2 = folder.join("game_switch2");
    if !(is_version(&s1) && is_version(&s2)) {
        return BTreeMap::new();
    }
    let Ok(id1) = read_npdm_program_id(&s1.join("exefs").join("main.npdm")) else {
        return BTreeMap::new();
    };
    let Ok(id2) = read_npdm_program_id(&s2.join("exefs").join("main.npdm")) else {
        return BTreeMap::new();
    };
    let p1 = (id1 & 0xFFF) as u16;
    let p2 = (id2 & 0xFFF) as u16;
    if p1 != 0 || p2 == 0 {
        return BTreeMap::new();
    }
    let mut out = BTreeMap::new();
    out.insert(0, s1);
    out.insert(p2, s2);
    out
}

/// Locates the base version directory: `game_switch1/` for a KaiDump, else `base/`, else `folder`
/// itself when it holds `exefs/main.npdm` + `romfs/` directly.
pub fn base_of(folder: &Path) -> Option<PathBuf> {
    if !discover_kaidump_programs(folder).is_empty() {
        return Some(folder.join("game_switch1"));
    }
    let b = folder.join("base");
    if has_code(&b) {
        return Some(b);
    }
    if is_version(folder) {
        return Some(folder.to_path_buf());
    }
    None
}

/// Returns `true` when `folder` matches an unpacked dump or KaiDump layout.
pub fn is_dump(folder: &Path) -> bool {
    let ups = discover_updates(folder);
    if let Some(base) = base_of(folder) {
        base.join("romfs").is_dir() || ups.values().any(|p| p.join("romfs").is_dir())
    } else {
        ups.values().any(|p| is_version(p))
    }
}

/// Control metadata files discovered inside a version directory.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ControlSources {
    pub nacp: Option<PathBuf>,
    pub icon: Option<PathBuf>,
}

/// Picks a localized `icon_<Language>.dat` in NACP language order, falling back to the first
/// sorted `icon_*.dat` in `dir`.
pub fn pick_icon(dir: &Path) -> Option<PathBuf> {
    for lang in ICON_LANGS {
        let p = dir.join(format!("icon_{lang}.dat"));
        if p.is_file() {
            return Some(p);
        }
    }
    let mut candidates: Vec<PathBuf> = fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("icon_") && n.ends_with(".dat"))
        })
        .collect();
    candidates.sort();
    candidates.into_iter().next()
}

/// Locates extracted Control NCA files inside a version directory `src`, with loose
/// `src/{control.nacp, icon_*.dat, icon.jpg}` fallback.
///
/// An Ounce (`0x04` top byte) program prefers `control/Acd_1/` over `control/`; other programs
/// ignore `Acd_1/`.
pub fn control_sources(src: &Path, app_id: Option<u64>) -> ControlSources {
    let ctrl = src.join("control");
    let ounce = match read_npdm_program_id(&src.join("exefs").join("main.npdm")) {
        Ok(pid) => (pid >> 56) == 0x04,
        Err(_) => app_id.is_some_and(|a| (a >> 56) == 0x04),
    };
    let acd = ctrl.join("Acd_1");
    let mut dirs = Vec::new();
    if ounce && acd.is_dir() {
        dirs.push(acd);
    }
    dirs.push(ctrl);

    let nacp = dirs
        .iter()
        .map(|d| d.join("control.nacp"))
        .chain(std::iter::once(src.join("control.nacp")))
        .find(|p| p.is_file());

    let icon = dirs
        .iter()
        .chain(std::iter::once(&src.to_path_buf()))
        .find_map(|d| pick_icon(d))
        .or_else(|| {
            let jpg = src.join("icon.jpg");
            jpg.is_file().then_some(jpg)
        });

    ControlSources { nacp, icon }
}

/// Validates a version directory's `exefs/main.npdm` program ID against `base_app`.
/// A whole update may target the Ounce (`0x04`) counterpart of a `0x01` base program.
pub fn version_program_id(src: &Path, base_app: u64) -> Result<u64, Error> {
    if !has_code(src) {
        return Err(Error::MissingFiles {
            path: src.to_path_buf(),
            what: "exefs/main.npdm",
        });
    }
    let pid = read_npdm_program_id(&src.join("exefs").join("main.npdm"))?;
    if pid == base_app || ((base_app >> 56) == 1 && pid == base_app.wrapping_add(3u64 << 56)) {
        return Ok(pid);
    }
    Err(Error::ProgramIdMismatch {
        path: src.to_path_buf(),
        found: pid,
        expected: base_app,
    })
}

/// Resolved `(owner_id, aoc_base_id)` from the dump's newest update or base `control.nacp`,
/// falling back to `(app & !0xFFF, (app & !0xFFF) + 0x1000)`.
pub fn resolve_identities(dump: &Path, app: u64, updates: &BTreeMap<u32, PathBuf>) -> (u64, u64) {
    let mut ordered: Vec<PathBuf> = updates.values().rev().cloned().collect();
    if let Some(base) = base_of(dump) {
        ordered.push(base);
    }
    let mut owner_opt = None;
    let mut aoc_opt = None;
    for src in &ordered {
        if let Some(nacp_path) = control_sources(src, Some(app)).nacp
            && let Ok(bytes) = fs::read(&nacp_path)
        {
            let (o, a) = parse_nacp_ids(&bytes);
            if owner_opt.is_none() {
                owner_opt = o;
            }
            if aoc_opt.is_none() {
                aoc_opt = a;
            }
        }
    }
    let owner = owner_opt.unwrap_or(app & !0xFFF);
    let aoc = aoc_opt.unwrap_or(owner.wrapping_add(0x1000));
    (owner, aoc)
}

/// Complete discovered layout of an unpacked dump or KaiDump folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DumpLayout {
    pub root: PathBuf,
    /// Base program title ID (from `base/` or newest whole update).
    pub title_id: u64,
    /// Application owner ID (from NACP `SaveDataOwnerId` or `title_id & !0xFFF`).
    pub owner_id: u64,
    /// Base ID for add-on content (from NACP `AddOnContentBaseId` or `owner_id + 0x1000`).
    pub aoc_base_id: u64,
    /// Base version directory (`game_switch1/`, `base/`, or root), if present.
    pub base: Option<PathBuf>,
    /// Update version directories keyed by decimal version number.
    pub updates: BTreeMap<u32, PathBuf>,
    /// DLC RomFS directories keyed by DLC title ID.
    pub dlc: BTreeMap<u64, PathBuf>,
    /// Switch 2 Edition KaiDump programs (`{0: game_switch1/, p2: game_switch2/}`), empty for
    /// standard dumps.
    pub kaidump_programs: BTreeMap<u16, PathBuf>,
}

/// Scans an unpacked dump or KaiDump folder, validating its NPDM, updates, and DLC folders.
pub fn scan(dump: &Path) -> Result<DumpLayout, Error> {
    if !is_dump(dump) {
        return Err(Error::NotADump(dump.to_path_buf()));
    }
    let kaidump_programs = discover_kaidump_programs(dump);
    let base = base_of(dump);
    let updates = discover_updates(dump);

    let title_src = if let Some(ref b) = base {
        b.clone()
    } else {
        updates
            .iter()
            .rev()
            .find(|(_, p)| is_version(p))
            .map(|(_, p)| p.clone())
            .ok_or_else(|| Error::NotADump(dump.to_path_buf()))?
    };

    let title_id = read_npdm_program_id(&title_src.join("exefs").join("main.npdm"))?;
    if (title_id & 0x800) != 0 {
        return Err(Error::InvalidBaseTitleId {
            path: dump.to_path_buf(),
            title_id,
        });
    }

    let (owner_id, aoc_base_id) = resolve_identities(dump, title_id, &updates);

    let mut dlc = BTreeMap::new();
    let dlc_root = dump.join("dlc");
    if dlc_root.is_dir() {
        let mut dirs: Vec<PathBuf> = fs::read_dir(&dlc_root)?
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        dirs.sort();
        for d in dirs {
            let name = d.file_name().and_then(|n| n.to_str()).unwrap_or_default();
            let tid = u64::from_str_radix(name, 16).map_err(|_| Error::InvalidDlc {
                path: d.clone(),
                reason: "not a DLC title ID".into(),
            })?;
            let diff = tid.wrapping_sub(aoc_base_id);
            if tid <= aoc_base_id || diff > 2000 {
                return Err(Error::InvalidDlc {
                    path: d.clone(),
                    reason: format!(
                        "{tid:016X} is not a DLC of {owner_id:016X} \
                         (its add-on content IDs start at {aoc_base_id:016X})"
                    ),
                });
            }
            let mut roms: Vec<PathBuf> = fs::read_dir(&d)?
                .flatten()
                .map(|e| e.path().join("romfs"))
                .filter(|p| p.is_dir())
                .collect();
            roms.sort();
            if roms.is_empty() && d.join("romfs").is_dir() {
                roms.push(d.join("romfs"));
            }
            if roms.len() != 1 {
                return Err(Error::InvalidDlc {
                    path: d.clone(),
                    reason: format!("expected one <n>/romfs folder, found {}", roms.len()),
                });
            }
            dlc.insert(tid, roms.remove(0));
        }
    }

    Ok(DumpLayout {
        root: dump.to_path_buf(),
        title_id,
        owner_id,
        aoc_base_id,
        base,
        updates,
        dlc,
        kaidump_programs,
    })
}

impl DumpLayout {
    /// Selects a specific update version (`Some(v)`), the base (`Some(0)`), or the newest update
    /// falling back to base (`None`). Returns `(version, version_dir, version_program_id)`.
    pub fn select_version(&self, version: Option<u32>) -> Result<(u32, &Path, u64), Error> {
        let ver = version.unwrap_or_else(|| self.updates.keys().next_back().copied().unwrap_or(0));
        let src: &Path = if ver != 0 {
            self.updates
                .get(&ver)
                .map(|p| p.as_path())
                .ok_or_else(|| Error::MissingVersion {
                    version: ver,
                    available: self.updates.keys().copied().collect(),
                })?
        } else {
            self.base.as_deref().ok_or_else(|| Error::MissingBase {
                path: self.root.clone(),
                available_updates: self.updates.keys().copied().collect(),
            })?
        };
        let pid = version_program_id(src, self.title_id)?;
        Ok((ver, src, pid))
    }

    /// Lists non-hidden regular files in `version_dir/exefs/`, sorted by file name.
    pub fn exefs_files(version_dir: &Path) -> Result<Vec<PathBuf>, Error> {
        let exefs = version_dir.join("exefs");
        if !exefs.is_dir() {
            return Err(Error::MissingFiles {
                path: version_dir.to_path_buf(),
                what: "exefs/",
            });
        }
        let mut files: Vec<PathBuf> = fs::read_dir(&exefs)?
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_file()
                    && p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| !n.starts_with('.'))
            })
            .collect();
        files.sort();
        Ok(files)
    }
}

/// One file in a layered RomFS view (`own` laid over `under`, with `own` winning on collisions).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayeredFile {
    /// Relative path inside the RomFS using `/` separators (e.g. `"data/file.bin"`).
    pub rel_path: String,
    /// Host path to read this file's bytes from.
    pub host_path: PathBuf,
}

const GUEST_NAME_XATTR: &str = "org.d2rmobile.guest-name";

/// Restore the Switch guest filename from the `org.d2rmobile.guest-name` xattr on `.dm-case-*`
/// entries created for case-collision disambiguation on case-insensitive filesystems (APFS/HFS+),
/// matching upstream `dm/tools/romfs_image.py` `guest()`.
#[allow(unsafe_code)]
fn restore_guest_name(path: &Path, raw: &str) -> String {
    if !raw.starts_with(".dm-case-") {
        return raw.to_string();
    }
    #[cfg(any(target_os = "macos", target_os = "ios", target_os = "linux"))]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        if let (Ok(cpath), Ok(cname)) = (
            CString::new(path.as_os_str().as_bytes()),
            CString::new(GUEST_NAME_XATTR),
        ) {
            let mut buf = vec![0u8; 512];
            #[cfg(any(target_os = "macos", target_os = "ios"))]
            let n = unsafe {
                libc::getxattr(
                    cpath.as_ptr(),
                    cname.as_ptr(),
                    buf.as_mut_ptr().cast(),
                    buf.len(),
                    0,
                    0,
                )
            };
            #[cfg(target_os = "linux")]
            let n = unsafe {
                libc::getxattr(
                    cpath.as_ptr(),
                    cname.as_ptr(),
                    buf.as_mut_ptr().cast(),
                    buf.len(),
                )
            };
            if n > 0 {
                buf.truncate(n as usize);
                if let Ok(s) = std::str::from_utf8(&buf) {
                    let trimmed = s.trim_end_matches('\n');
                    // A guest name is one path component: an xattr naming a separator, `.`/`..`
                    // or a NUL would move the file elsewhere in the layered tree, so it is ignored.
                    if !trimmed.is_empty()
                        && trimmed != "."
                        && trimmed != ".."
                        && !trimmed.contains(['/', '\\', '\0'])
                    {
                        return trimmed.to_string();
                    }
                }
            }
        }
    }
    raw.to_string()
}

/// Walks two RomFS trees (`own` layered over `under`, `own` winning on file and file/dir collisions),
/// skipping AppleDouble `._*` metadata files and FTP `.listing` artifacts, restoring `.dm-case-*`
/// guest names via xattr, and returning all files sorted by relative path.
pub fn layered_romfs_files(under: &Path, own: &Path) -> Result<Vec<LayeredFile>, Error> {
    let mut merged: BTreeMap<String, PathBuf> = BTreeMap::new();
    collect_romfs_tree(under, "", &mut merged)?;
    collect_romfs_tree(own, "", &mut merged)?;
    Ok(merged
        .into_iter()
        .map(|(rel_path, host_path)| LayeredFile {
            rel_path,
            host_path,
        })
        .collect())
}

fn collect_romfs_tree(
    dir: &Path,
    prefix: &str,
    out: &mut BTreeMap<String, PathBuf>,
) -> Result<(), Error> {
    if !dir.is_dir() {
        return Ok(());
    }
    let mut entries: Vec<PathBuf> = fs::read_dir(dir)?.flatten().map(|e| e.path()).collect();
    entries.sort();
    for path in entries {
        let Some(raw_name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if raw_name.starts_with("._") {
            continue;
        }
        let is_dir = path.is_dir();
        let name = restore_guest_name(&path, raw_name);
        // FTP dump tools leave a `.listing` file in every folder (romfs_image.py ARTIFACTS).
        if !is_dir && name == ".listing" {
            continue;
        }
        let rel = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        if is_dir {
            // A directory in the upper layer replaces a same-named file from the lower layer.
            out.remove(&rel);
            collect_romfs_tree(&path, &rel, out)?;
        } else if path.is_file() {
            // A file in the upper layer replaces a same-named directory tree from the lower layer.
            // Use `BTreeMap::range` (O(log N + K)) instead of `retain` (O(N) per file -> O(N^2)).
            let dir_prefix = format!("{rel}/");
            let shadowed: Vec<String> = out
                .range(dir_prefix.clone()..)
                .take_while(|(k, _)| k.starts_with(&dir_prefix))
                .map(|(k, _)| k.clone())
                .collect();
            for k in shadowed {
                out.remove(&k);
            }
            out.insert(rel, path);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(tag: &str) -> PathBuf {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("hc_vfs_dump_{tag}_{}_{}", std::process::id(), n));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn make_npdm(title_id: u64) -> Vec<u8> {
        let mut buf = vec![0u8; NPDM_META_SIZE + NPDM_ACI0_MIN_SIZE];
        buf[0..4].copy_from_slice(b"META");
        buf[0x70..0x74].copy_from_slice(&(NPDM_META_SIZE as u32).to_le_bytes());
        buf[0x74..0x78].copy_from_slice(&(NPDM_ACI0_MIN_SIZE as u32).to_le_bytes());
        buf[NPDM_META_SIZE..NPDM_META_SIZE + 4].copy_from_slice(b"ACI0");
        buf[NPDM_META_SIZE + 0x10..NPDM_META_SIZE + 0x18].copy_from_slice(&title_id.to_le_bytes());
        buf
    }

    fn write_version(dir: &Path, title_id: u64, with_romfs: bool) {
        let exefs = dir.join("exefs");
        fs::create_dir_all(&exefs).unwrap();
        fs::write(exefs.join("main.npdm"), make_npdm(title_id)).unwrap();
        fs::write(exefs.join("main"), b"NSO0stub").unwrap();
        if with_romfs {
            let romfs = dir.join("romfs");
            fs::create_dir_all(&romfs).unwrap();
            fs::write(romfs.join("hello.txt"), b"world").unwrap();
        }
    }

    #[test]
    fn scans_standard_base_updates_and_dlc_layout() {
        let root = temp_dir("standard");
        let tid = 0x0400_74A0_1BF1_2000u64;
        let ver = 458752u32;
        write_version(&root.join("base"), tid, true);
        write_version(&root.join("updates").join(ver.to_string()), tid, true);
        let dlc_romfs = root.join("dlc/040074a01bf13001/0/romfs");
        fs::create_dir_all(&dlc_romfs).unwrap();
        fs::write(dlc_romfs.join("dlc.bin"), b"1234").unwrap();

        assert!(is_dump(&root));
        let layout = scan(&root).unwrap();
        assert_eq!(layout.title_id, tid);
        assert_eq!(layout.owner_id, tid);
        assert_eq!(layout.aoc_base_id, tid + 0x1000);
        assert_eq!(layout.base.as_deref(), Some(root.join("base").as_path()));
        assert_eq!(layout.updates.len(), 1);
        assert_eq!(
            layout.updates.get(&ver).map(|p| p.as_path()),
            Some(root.join("updates/458752").as_path())
        );
        assert_eq!(
            layout.dlc.get(&(tid + 0x1001)).map(|p| p.as_path()),
            Some(dlc_romfs.as_path())
        );
        assert!(layout.kaidump_programs.is_empty());

        let (selected_ver, selected_dir, pid) = layout.select_version(None).unwrap();
        assert_eq!(selected_ver, ver);
        assert_eq!(selected_dir, root.join("updates/458752"));
        assert_eq!(pid, tid);

        let files = DumpLayout::exefs_files(selected_dir).unwrap();
        assert_eq!(files.len(), 2);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn scans_flat_and_updates_only_dumps() {
        let flat = temp_dir("flat");
        let tid = 0x0100_1234_5678_0000u64;
        write_version(&flat, tid, true);
        assert!(is_dump(&flat));
        let layout = scan(&flat).unwrap();
        assert_eq!(layout.title_id, tid);
        assert_eq!(layout.base.as_deref(), Some(flat.as_path()));
        assert!(layout.updates.is_empty());
        let _ = fs::remove_dir_all(&flat);

        let upd_only = temp_dir("upd_only");
        write_version(&upd_only.join("updates/131072"), tid, true);
        assert!(is_dump(&upd_only));
        let layout = scan(&upd_only).unwrap();
        assert_eq!(layout.title_id, tid);
        assert!(layout.base.is_none());
        assert_eq!(layout.updates.len(), 1);
        assert!(matches!(
            layout.select_version(Some(0)),
            Err(Error::MissingBase { .. })
        ));
        let _ = fs::remove_dir_all(&upd_only);
    }

    #[test]
    fn discovers_switch2_kaidump_programs_and_ounce_control() {
        let root = temp_dir("kaidump");
        let base_tid = 0x0100_AAAA_BBBB_0000u64;
        let sw2_tid = 0x0400_AAAA_BBBB_0001u64;
        write_version(&root.join("game_switch1"), base_tid, true);
        write_version(&root.join("game_switch2"), sw2_tid, true);

        // Ounce program prefers control/Acd_1/ over control/
        let sw2 = root.join("game_switch2");
        fs::create_dir_all(sw2.join("control/Acd_1")).unwrap();
        fs::write(sw2.join("control/control.nacp"), b"fallback").unwrap();
        fs::write(sw2.join("control/Acd_1/control.nacp"), b"ounce").unwrap();
        fs::write(sw2.join("control/Acd_1/icon_AmericanEnglish.dat"), b"jpg").unwrap();

        assert!(is_dump(&root));
        let layout = scan(&root).unwrap();
        assert_eq!(layout.title_id, base_tid);
        assert_eq!(layout.kaidump_programs.len(), 2);
        assert_eq!(
            layout.kaidump_programs.get(&0).map(|p| p.as_path()),
            Some(root.join("game_switch1").as_path())
        );
        assert_eq!(
            layout.kaidump_programs.get(&1).map(|p| p.as_path()),
            Some(sw2.as_path())
        );

        let ctrl = control_sources(&sw2, Some(sw2_tid));
        assert_eq!(
            ctrl.nacp.as_deref(),
            Some(sw2.join("control/Acd_1/control.nacp").as_path())
        );
        assert_eq!(
            ctrl.icon.as_deref(),
            Some(sw2.join("control/Acd_1/icon_AmericanEnglish.dat").as_path())
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_invalid_npdm_patch_title_and_mismatched_dlc() {
        assert_eq!(parse_npdm_program_id(b"SHORT"), Err("not an NPDM"));
        let mut bad_aci = vec![0u8; NPDM_META_SIZE];
        bad_aci[0..4].copy_from_slice(b"META");
        assert_eq!(parse_npdm_program_id(&bad_aci), Err("no ACI0 section"));

        let root = temp_dir("bad_dlc");
        let tid = 0x0100_1111_2222_0000u64;
        write_version(&root.join("base"), tid, true);
        fs::create_dir_all(root.join("dlc/0100999999999001/0/romfs")).unwrap();
        assert!(matches!(scan(&root), Err(Error::InvalidDlc { .. })));
        let _ = fs::remove_dir_all(&root);

        let patch_root = temp_dir("patch_tid");
        write_version(&patch_root.join("base"), tid | 0x800, true);
        assert!(matches!(
            scan(&patch_root),
            Err(Error::InvalidBaseTitleId { .. })
        ));
        let _ = fs::remove_dir_all(&patch_root);
    }

    #[test]
    fn layers_romfs_trees_with_own_winning_and_skipping_appledouble() {
        let root = temp_dir("layered");
        let under = root.join("under");
        let own = root.join("own");
        fs::create_dir_all(under.join("sub")).unwrap();
        fs::create_dir_all(own.join("sub")).unwrap();
        fs::write(under.join("a.txt"), b"base-a").unwrap();
        fs::write(under.join("sub/shared.txt"), b"base-shared").unwrap();
        fs::write(under.join("._a.txt"), b"junk").unwrap();
        fs::write(own.join("sub/shared.txt"), b"own-shared").unwrap();
        fs::write(own.join("b.txt"), b"own-b").unwrap();

        let files = layered_romfs_files(&under, &own).unwrap();
        assert_eq!(
            files,
            vec![
                LayeredFile {
                    rel_path: "a.txt".into(),
                    host_path: under.join("a.txt"),
                },
                LayeredFile {
                    rel_path: "b.txt".into(),
                    host_path: own.join("b.txt"),
                },
                LayeredFile {
                    rel_path: "sub/shared.txt".into(),
                    host_path: own.join("sub/shared.txt"),
                },
            ]
        );
        let _ = fs::remove_dir_all(&root);
    }

    /// R9-M5: `.listing` artifacts are excluded, `.dm-case-*` xattr guest names are restored,
    /// and file/directory collisions across layers replace the lower layer cleanly.
    #[test]
    #[allow(unsafe_code)]
    fn skips_listing_restores_dm_case_xattr_and_resolves_file_dir_collisions() {
        let root = temp_dir("m5");
        let under = root.join("under");
        let own = root.join("own");
        fs::create_dir_all(under.join("as_dir")).unwrap();
        fs::create_dir_all(own.join("as_file")).unwrap();
        fs::write(under.join(".listing"), b"ftp listing").unwrap();
        fs::write(under.join("as_dir/old.bin"), b"old").unwrap();
        fs::write(under.join("as_file"), b"old-file").unwrap();
        fs::write(own.join(".listing"), b"ftp listing 2").unwrap();
        fs::write(own.join("as_dir"), b"now-a-file").unwrap();
        fs::write(own.join("as_file/new.bin"), b"new").unwrap();

        #[cfg(any(target_os = "macos", target_os = "ios"))]
        let dm_case_path = {
            use std::ffi::CString;
            use std::os::unix::ffi::OsStrExt;
            let p = own.join(".dm-case-0");
            fs::write(&p, b"upper").unwrap();
            let cpath = CString::new(p.as_os_str().as_bytes()).unwrap();
            let cname = CString::new(GUEST_NAME_XATTR).unwrap();
            let val = b"Foo.bin\n";
            let rc = unsafe {
                libc::setxattr(
                    cpath.as_ptr(),
                    cname.as_ptr(),
                    val.as_ptr().cast(),
                    val.len(),
                    0,
                    0,
                )
            };
            assert_eq!(rc, 0, "setxattr failed");
            // an xattr naming another directory is not trusted: the entry keeps its raw name
            let q = own.join(".dm-case-1");
            fs::write(&q, b"evil").unwrap();
            let qpath = CString::new(q.as_os_str().as_bytes()).unwrap();
            let evil = b"../escape.bin";
            let rc = unsafe {
                libc::setxattr(
                    qpath.as_ptr(),
                    cname.as_ptr(),
                    evil.as_ptr().cast(),
                    evil.len(),
                    0,
                    0,
                )
            };
            assert_eq!(rc, 0, "setxattr failed");
            p
        };

        let files = layered_romfs_files(&under, &own).unwrap();
        let rels: Vec<&str> = files.iter().map(|f| f.rel_path.as_str()).collect();
        assert!(!rels.contains(&".listing"), "got {rels:?}");
        assert!(!rels.contains(&"as_dir/old.bin"), "got {rels:?}");
        assert!(!rels.contains(&"as_file"), "got {rels:?}");
        assert!(rels.contains(&"as_dir"), "got {rels:?}");
        assert!(rels.contains(&"as_file/new.bin"), "got {rels:?}");
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        {
            assert!(
                rels.contains(&".dm-case-1"),
                "unsafe xattr name kept raw: {rels:?}"
            );
            assert!(!rels.iter().any(|r| r.contains("..")), "got {rels:?}");
            let restored = files.iter().find(|f| f.rel_path == "Foo.bin");
            assert_eq!(
                restored.map(|f| f.host_path.as_path()),
                Some(dm_case_path.as_path())
            );
        }

        let _ = fs::remove_dir_all(&root);
    }
}
