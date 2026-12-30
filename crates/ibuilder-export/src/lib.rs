//! A built game exported as an IPA: `<Name>.ipa` with `Payload/<Name>.app/`, importable by SideStore / AltStore and by
//! LiveContainer (docs/EXPORT-LIVECONTAINER.md).
//!
//! The game is not a program by itself: it is a dylib (`DmGameProbe.framework`, the engine host with the rewritten game
//! grafted on) that the iBuilderNX app loads and boots in its own process. The exported app is therefore a copy of
//! **this app's bundle** (the executable `HyperCore`, the host, the bundle data) made into a *player*:
//!
//! ```text
//! Payload/<Name>.app/
//!   Info.plist                       its own bundle id (dev.ibuildernx.game.<title id>), name, icon, IBExportedGame
//!   HyperCore, host-prebuilt.dylib, Frameworks/ (OpenSSL, [the shader bridge]), dm/, HyperBuild.plist ...
//!   Frameworks/DmGameProbe.framework the game, loaded from the bundle (every installer signs Frameworks/)
//!   GameIcon60x60@2x.png, @3x.png
//!   ExportedGame/manifest.tsv        what this export is and what it needs (KEY<TAB>value)
//!   ExportedGame/documents/...       small files seeded into Documents at the first launch (stamp, profile, game folder)
//!   ExportedGame/extract/flat/       the rewritten modules and their tables (the boot reads them)
//!   ExportedGame/extract/control.nacp  the game's control data, when extracted (save sizes, error codes, LDN LocalCommunicationId)
//!   ExportedGame/extract/html/       the game's offline pages (legal notice, manual), when it has any
//!   ExportedGame/extract/romfs-defaults/  the game files the build changed (`romfs_defaults`), read over the RomFS
//!   ExportedGame/extract/programs.tsv  a collection's first program (the only one carried): the tag of its modules in the framework
//!   ExportedGame/extract/RomFS.img   the game's files, when embedded (full image)
//!   ExportedGame/extract/RomFS.img.sparse + .src   the index and the DirectArchive descriptor, when only referenced
//!   ExportedGame/pack/               the game's shader library (the player clones it into Documents/shaders/<cache>/<id> at its first launch)
//!   ExportedGame/shader-tables/      INSTEAD of pack/, in an export « sans les shaders »: only the library's small tables (manifest: `shaders absent`)
//!   _CodeSignature/CodeResources     the resource seal (ad hoc mode)
//! ```
//!
//! Every Mach-O of the app is signed again: **ad hoc** (`ibuilder-sign`, entitlements reduced to the memory entitlements) or
//! through a [`CodeSigner`] that holds the user's identity (the app plugs the zsign shim in; this crate never sees a key).
//!
//! Nothing is staged in full: only the Mach-Os (signing rewrites them) are copied to a scratch folder; every other file
//! is streamed from where it is into the archive.
#![forbid(unsafe_code)]

pub mod macho;
pub mod plist;
pub mod seal;
pub mod zip;

use plist::Value;
use std::collections::BTreeSet;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub use ibuilder_sign::{CodeSigner, Error as SignError, SignReport, SignTarget};

/// The folder of the player's game data inside the bundle.
pub const FOLDER: &str = "ExportedGame";
/// The bundle identifier prefix of an exported game (`<prefix>.<title id, lower case>`).
pub const BUNDLE_ID_PREFIX: &str = "dev.ibuildernx.game";
/// The only entitlements an ad-hoc export keeps (the memory ones the engine needs): everything else is the store's.
pub const KEPT_ENTITLEMENTS: [&str; 3] = [
    "com.apple.developer.kernel.increased-memory-limit",
    "com.apple.developer.kernel.extended-virtual-addressing",
    "com.apple.developer.kernel.increased-debugging-memory-limit",
];
pub const ENT_INCREASED_MEMORY: u32 = 1 << 0;
pub const ENT_EXTENDED_VA: u32 = 1 << 1;
pub const ENT_DEBUG_MEMORY: u32 = 1 << 2;

#[derive(Debug)]
pub enum Error {
    /// Something the export needs is not there: the sentence names it and says what to do.
    Missing(String),
    /// The framework was not built by this app version (it would run an older host).
    Stale(String),
    Unsupported(String),
    Io(String, io::Error),
    Plist(String),
    Sign {
        file: String,
        why: String,
    },
    Space {
        need: u64,
        free: u64,
    },
    Cancelled,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Missing(s) | Error::Stale(s) | Error::Unsupported(s) | Error::Plist(s) => {
                f.write_str(s)
            }
            Error::Io(what, e) => write!(f, "{what}: {e}"),
            Error::Sign { file, why } => write!(f, "signature de {file} : {why}"),
            Error::Space { need, free } => write!(
                f,
                "espace insuffisant : l'export demande environ {need} octets, {free} sont libres"
            ),
            Error::Cancelled => f.write_str("export annulé"),
        }
    }
}
impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

fn io_err(what: impl Into<String>) -> impl FnOnce(io::Error) -> Error {
    let w = what.into();
    move |e| Error::Io(w, e)
}

/// How the game's files travel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Romfs {
    /// DirectArchive image: only its index and its descriptor are shipped; the container (`.nsp`, `.xci`, `.nup`) and, for
    /// `.nsp`/`.xci`, `prod.keys` must be put in the player's Documents. A full image on disk is shipped whole anyway.
    Reference,
    /// A full `DMROMFS1` image the caller prepared (the app writes it from the container with the keys it holds): key free,
    /// self-contained, as big as the game's files.
    Full(PathBuf),
}

pub struct Request<'a> {
    /// The running app's `.app` folder (the player's source).
    pub app_bundle: &'a Path,
    /// The app's Documents: where the build left the framework, `extract/`, `profile.tsv`, `games/<id>/`.
    pub documents: &'a Path,
    /// Where `<Name>.ipa` is written (`Documents/Exports`).
    pub out_dir: &'a Path,
    pub title_id: &'a str,
    pub game_name: &'a str,
    /// The folder holding the game's shader library (`Documents/shaders/<cache>/<id>`), inside Documents.
    pub shader_pack: &'a Path,
    pub romfs: Romfs,
    /// `(file name, PNG bytes)` of the home-screen icon (`GameIcon60x60@2x.png` 120 px, `@3x` 180 px). Empty: the app's own.
    pub icons: Vec<(String, Vec<u8>)>,
    /// Keep `RyujinxShaderBridge.framework` (the shader translator, 10 MB, 4 in the IPA): the exported app then translates while it plays the shaders its library lacks, as this app does.
    pub keep_bridge: bool,
    /// Override of the bundle identifier (default `dev.ibuildernx.game.<title id>`).
    pub bundle_id: Option<&'a str>,
    /// The containers (Documents-relative) a DirectArchive descriptor names, for the manifest. Informational.
    pub containers: Vec<String>,
    /// Free bytes on the volume of `out_dir`, when the caller knows: the export refuses to start without room.
    pub free_bytes: Option<u64>,
    /// The framework identity the running app expects NOW: `HyperBuild.plist`'s `framework_id` with the ACTIVE engine host folded in
    /// (`ibuilder_host_framework_id`; the app's `FrameworkCheck.appIdentity`). With an OTA host active the chain stamps the folded id, so
    /// comparing the stamp to the bundle's plain id would call every game stale. `None`: the bundle's own id (no OTA host).
    pub expected_framework_id: Option<&'a str>,
    /// The OTA engine host the game was assembled with (its sha and a label), or `None` for the bundled host: written to the manifest.
    pub host_sha: Option<&'a str>,
    pub host_label: Option<&'a str>,
    /// Ship the shader library (`ExportedGame/pack`). `false`, « sans les shaders »: the library (11 GB for Ocarina of Time) stays out, only its small tables
    /// travel under `ExportedGame/shader-tables/`, and the manifest says `shaders\tabsent`: the player must get the library from a `<id>.shaders.tar` the main
    /// app made (no `ExeFS/main` in the IPA to make it from).
    pub include_shaders: bool,
    /// Ship `RomFS.img` (or its DirectArchive descriptor). `false`: « sans RomFS.img » omits `RomFS.img` from the IPA and sets `romfs\tabsent` in `manifest.tsv`.
    pub include_romfs: bool,
    /// Ship the console data the app holds for every game: the Mii database and the system archives (`Documents/system`). `false`: they stay home.
    pub include_system: bool,
    /// Optional bitmask (`ENT_*`) overriding which memory entitlements are embedded in the ad-hoc signature (`None` keeps existing auto-filtering).
    pub entitlement_mask: Option<u32>,
    /// Add-on images that travel FULL instead of sparse: `(path relative to games/<id>/, e.g. "aoc/0.img", full DMROMFS1 image)`. A sparse add-on named here needs
    /// no container (nor prod.keys) at the other end. The plan may name the sparse image itself (same length as its full image): only its size is read.
    pub aoc_full: Vec<(String, PathBuf)>,
}

/// The files of a shader library that stay in an export without its shaders: the registered game's small input tables ([`SHADER_PACK_INPUT_TABLES`], what the
/// pipeline's `PACK_INPUT_TABLES` names), the shader map (how many shaders the library holds) and `pack.txt` (the stamps: split version, DLC signature). Top-level files only,
/// each under [`SHADER_TABLE_MAX_BYTES`].
pub const SHADER_PACK_INPUT_TABLES: [&str; 9] = [
    "bf_want.tsv",
    "dual_want.tsv",
    "geo_mesh.tsv",
    "shader_facts_manual.tsv",
    "pso_manifest.tsv",
    "pso_manifest.tsv.gz",
    "shader_seen.tsv",
    "bench.tsv",
    "bc3_keep_rgba8.tsv",
];
/// The names a game's seed list has beside the shader map, in the order the engine looks for them
const SEED_LISTS: [&str; 2] = ["pso_manifest.tsv.gz", "pso_manifest.tsv"];
pub const SHADER_TABLE_EXTRA: [&str; 2] = ["shader_map.tsv", "pack.txt"];
pub const SHADER_TABLE_MAX_BYTES: u64 = 32 << 20;
/// Where the small tables of a library travel when the library does not (inside `ExportedGame/`).
pub const SHADER_TABLES_DIR: &str = "shader-tables";

/// How the exported Mach-Os are signed.
pub enum Signing<'a> {
    /// `ibuilder-sign`, no certificate.
    Adhoc,
    /// The user's identity, through the app's signer (zsign + the Keychain `.p12`): called once per Mach-O.
    Identity(&'a dyn CodeSigner),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Sizes {
    /// The player: the app's own files (executable, host, frameworks, bundle data).
    pub app: u64,
    /// The built game: framework, rewritten modules, profile, game folder.
    pub game: u64,
    /// The shader library bytes the IPA holds (0 for an export without shaders; its small tables count in `game`).
    pub shaders: u64,
    /// The library bytes an export without shaders leaves out (0 when the library travels).
    pub shaders_omitted: u64,
    /// The bytes of the library's small tables when the library travels whole (they are in `shaders`; an export without shaders keeps exactly these).
    pub shader_tables: u64,
    /// Bytes of the device's pipeline archive kept when shaders travel (0 without shaders; counted separately from `game` and `shaders`).
    pub pipeline_archive: u64,
    /// What travels of the game's files: the full image, or the index of a descriptor.
    pub romfs: u64,
    /// The `RomFS.img` bytes omitted when `include_romfs` is `false`.
    pub romfs_omitted: u64,
    /// The sum (what `unzip -l` will total, before deflate).
    pub total: u64,
    /// What a Full image adds over a Reference export (its logical size; 0 when already counted).
    pub files: usize,
}

#[derive(Debug)]
pub struct Report {
    pub ipa: PathBuf,
    pub size: u64,
    pub bundle_id: String,
    pub app_dir: String,
    pub entries: usize,
    pub sizes: Sizes,
    /// `(entry name, identifier, mode)` per signed Mach-O.
    pub signed: Vec<(String, String, String)>,
    pub warnings: Vec<String>,
}

#[derive(Clone, Copy, Debug)]
pub struct Progress<'a> {
    pub phase: &'a str,
    pub done: u64,
    pub total: u64,
}

// ---- plan -----------------------------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
enum Role {
    /// The app's executable: signed with the bundle id, its Info.plist and seal bound, entitlements kept.
    Main,
    /// The executable of a framework: signed with that bundle's identifier.
    Framework(String),
    Loose,
}

enum Src {
    File(PathBuf),
    Bytes(Vec<u8>),
    Link(String),
    /// `thin`: the arm64 slice `(offset, length)` of a universal binary (the simulator's OpenSSL is arm64 + x86_64): only that slice is shipped
    Macho {
        orig: PathBuf,
        role: Role,
        thin: Option<(u64, u64)>,
    },
}

struct Entry {
    /// The zip name (`Payload/<App>.app/...`).
    name: String,
    mode: u32,
    mtime: i64,
    src: Src,
    size: u64,
}

pub struct Plan {
    entries: Vec<Entry>,
    pub app_dir: String,
    pub bundle_id: String,
    pub display_name: String,
    pub sizes: Sizes,
    pub warnings: Vec<String>,
    /// `(built, total)` of a library « Essentiels » left unfinished (0, 0: not said): without the translator (`translates`), what is missing is never drawn.
    pub shaders_partial: Option<(u64, u64)>,
    /// The IPA carries the shader translator: what the library lacks is translated while the game runs.
    pub translates: bool,
    /// What `include_system` would add, whatever the request says (0: the app holds no Mii nor system archive).
    pub system_bytes: u64,
    /// `<out_dir>/<file name>.ipa`
    pub ipa: PathBuf,
    app_prefix: String,
    info_plist: Vec<u8>,
    entitlements: Vec<u8>,
    main_exe: String,
}

impl Plan {
    /// The bytes the IPA will hold, plus what the signer stages (the Mach-Os, copied once).
    pub fn bytes_needed(&self) -> u64 {
        let staged: u64 = self
            .entries
            .iter()
            .filter(|e| matches!(e.src, Src::Macho { .. }))
            .map(|e| e.size)
            .sum();
        self.sizes.total + staged
    }

    /// The IPA's size WITH the shader library (what `total` is, or what it would be plus the library an export without shaders left out), before deflate.
    pub fn total_with_shaders(&self) -> u64 {
        self.sizes.total + self.sizes.shaders_omitted
    }

    /// The IPA's size WITHOUT the library and device pipeline archive (the library's small tables stay), before deflate.
    pub fn total_without_shaders(&self) -> u64 {
        self.sizes.total - self.sizes.shaders - self.sizes.pipeline_archive
            + self.sizes.shader_tables
    }
}

fn read_u16(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}
fn read_u32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}
fn read_u64(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(at..at + 8)?.try_into().ok()?))
}

/// Reads `title_id` from `Payload/*.app/ExportedGame/manifest.tsv` inside an existing IPA (ZIP32 or ZIP64).
fn read_ipa_title_id(path: &Path) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = File::open(path).ok()?;
    let file_len = f.metadata().ok()?.len();
    if file_len < 22 {
        return None;
    }
    let tail_len = file_len.min(65557);
    let tail_start = file_len - tail_len;
    f.seek(SeekFrom::Start(tail_start)).ok()?;
    let mut tail = vec![0u8; tail_len as usize];
    f.read_exact(&mut tail).ok()?;
    let mut eocd_pos = None;
    for i in (0..=tail.len().saturating_sub(22)).rev() {
        if read_u32(&tail, i) == Some(0x0605_4b50) {
            let clen = read_u16(&tail, i + 20)? as usize;
            if i + 22 + clen == tail.len() {
                eocd_pos = Some(i);
                break;
            }
        }
    }
    let eocd = eocd_pos?;
    let mut count = read_u16(&tail, eocd + 10)? as u64;
    let mut cd_size = read_u32(&tail, eocd + 12)? as u64;
    let mut cd_off = read_u32(&tail, eocd + 16)? as u64;
    if count == 0xFFFF || cd_size == u32::MAX as u64 || cd_off == u32::MAX as u64 {
        let loc_off = tail_start.checked_add(eocd as u64)?.checked_sub(20)?;
        f.seek(SeekFrom::Start(loc_off)).ok()?;
        let mut loc = [0u8; 20];
        f.read_exact(&mut loc).ok()?;
        if read_u32(&loc, 0) != Some(0x0706_4b50) {
            return None;
        }
        let eocd64_off = read_u64(&loc, 8)?;
        f.seek(SeekFrom::Start(eocd64_off)).ok()?;
        let mut e64 = [0u8; 56];
        f.read_exact(&mut e64).ok()?;
        if read_u32(&e64, 0) != Some(0x0606_4b50) {
            return None;
        }
        count = read_u64(&e64, 32)?;
        cd_size = read_u64(&e64, 40)?;
        cd_off = read_u64(&e64, 48)?;
    }
    if cd_size > 64 << 20 || cd_off.checked_add(cd_size)? > file_len {
        return None;
    }
    f.seek(SeekFrom::Start(cd_off)).ok()?;
    let mut cd = vec![0u8; cd_size as usize];
    f.read_exact(&mut cd).ok()?;
    let mut pos = 0usize;
    for _ in 0..count {
        if read_u32(&cd, pos) != Some(0x0201_4b50) {
            break;
        }
        let method = read_u16(&cd, pos + 10)?;
        let mut csize = read_u32(&cd, pos + 20)? as u64;
        let usize_ = read_u32(&cd, pos + 24)? as u64;
        let nlen = read_u16(&cd, pos + 28)? as usize;
        let elen = read_u16(&cd, pos + 30)? as usize;
        let clen = read_u16(&cd, pos + 32)? as usize;
        let mut lhead = read_u32(&cd, pos + 42)? as u64;
        let name_start = pos + 46;
        let name = std::str::from_utf8(cd.get(name_start..name_start + nlen)?).ok()?;
        let extra = cd.get(name_start + nlen..name_start + nlen + elen)?;
        pos = name_start + nlen + elen + clen;
        if usize_ == u32::MAX as u64 || csize == u32::MAX as u64 || lhead == u32::MAX as u64 {
            let mut ep = 0usize;
            while ep + 4 <= extra.len() {
                let id = read_u16(extra, ep)?;
                let sz = read_u16(extra, ep + 2)? as usize;
                let body = extra.get(ep + 4..ep + 4 + sz)?;
                if id == 0x0001 {
                    let mut bp = 0usize;
                    if usize_ == u32::MAX as u64 {
                        read_u64(body, bp)?;
                        bp += 8;
                    }
                    if csize == u32::MAX as u64 {
                        csize = read_u64(body, bp)?;
                        bp += 8;
                    }
                    if lhead == u32::MAX as u64 {
                        lhead = read_u64(body, bp)?;
                    }
                    break;
                }
                ep += 4 + sz;
            }
        }
        if !name.ends_with("/ExportedGame/manifest.tsv") || csize > 1 << 20 {
            continue;
        }
        f.seek(SeekFrom::Start(lhead)).ok()?;
        let mut lh = [0u8; 30];
        f.read_exact(&mut lh).ok()?;
        if read_u32(&lh, 0) != Some(0x0403_4b50) {
            return None;
        }
        let skip = (read_u16(&lh, 26)? as i64) + (read_u16(&lh, 28)? as i64);
        f.seek(SeekFrom::Current(skip)).ok()?;
        let mut raw = vec![0u8; csize as usize];
        f.read_exact(&mut raw).ok()?;
        let text = match method {
            0 => String::from_utf8(raw).ok()?,
            8 => {
                let mut out = String::new();
                flate2::read::DeflateDecoder::new(&raw[..])
                    .take(1 << 20)
                    .read_to_string(&mut out)
                    .ok()?;
                out
            }
            _ => return None,
        };
        return text
            .lines()
            .find_map(|l| l.strip_prefix("title_id\t"))
            .map(|v| v.trim().to_ascii_uppercase());
    }
    None
}

/// Avoids overwriting another game's IPA when two titles share the same sanitized display name (e.g. Switch 1 vs Switch 2 editions).
/// Only disambiguates when `primary` is a readable IPA belonging to a different `title_id` (a directory or corrupt file keeps the original rename error).
fn unique_ipa_path(out_dir: &Path, name: &str, tid: &str) -> PathBuf {
    let primary = out_dir.join(format!("{name}.ipa"));
    if let Some(other) = read_ipa_title_id(&primary)
        && !other.eq_ignore_ascii_case(tid)
    {
        return out_dir.join(format!("{name} ({}).ipa", tid.to_ascii_uppercase()));
    }
    primary
}

/// The title id of the game the build left in `docs` (the `title_id` row of `profile.tsv`): the one game an export can ship, since
/// the framework, `extract/` and the profile are those of the last build.
pub fn current_title_id(docs: &Path) -> Option<String> {
    let text = fs::read_to_string(docs.join("profile.tsv")).ok()?;
    let v = text
        .lines()
        .find_map(|l| l.strip_prefix("title_id\t"))?
        .trim()
        .to_uppercase();
    (!v.is_empty()).then_some(v)
}

/// A name that is safe as a file and as an `.app` folder: no separators, no XML/URL-hostile characters (`&`, `#`, `%`), no control characters, bounded.
pub fn safe_name(name: &str, fallback: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_control()
                || matches!(
                    c,
                    '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '&' | '#' | '%' | '\0'
                )
            {
                ' '
            } else {
                c
            }
        })
        .collect();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed: String = collapsed
        .trim_matches('.')
        .chars()
        .take(60)
        .collect::<String>()
        .trim()
        .to_string();
    if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed
    }
}

/// A display name safe for `Info.plist`, `InfoPlist.strings`, and OTA install manifests (`Install.plist`):
/// removes XML/URL-breaking characters (`&`, `<`, `>`, `#`, `%`) so installers that interpolate the display name
/// into an XML manifest (such as FlareStore) never produce an invalid plist.
pub fn safe_display_name(name: &str, fallback: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '&' | '<' | '>' | '#' | '%' | '\0') {
                ' '
            } else {
                c
            }
        })
        .collect();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        fallback.to_string()
    } else {
        collapsed
    }
}

/// The `containers` value (manifest and plan): the names separated by `;`, with a `;` or a `%` of a name written `%3B` / `%25` (`ExportPlanInfo.containerNames` reads it).
pub fn container_list(names: &[String]) -> String {
    names
        .iter()
        .map(|n| n.replace('%', "%25").replace(';', "%3B"))
        .collect::<Vec<_>>()
        .join(";")
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn iso_now() -> String {
    let t = now_unix();
    let (days, rem) = (t.div_euclid(86400), t.rem_euclid(86400));
    let (y, m, d) = plist::civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

fn mtime_of(md: &fs::Metadata) -> i64 {
    md.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or_else(now_unix)
}

/// Files that belong to the device's compiled pipeline archive and follow it when omitted.
fn is_pipeline_archive_file(rel: &str) -> bool {
    let first = rel.split('/').next().unwrap_or("");
    if first == "pso_archive" || rel == "pso_tail.tsv" {
        return true;
    }
    !rel.contains('/')
        && (rel.starts_with("pipelines-") || rel.starts_with("layer-pipelines-"))
        && rel.contains(".mtlarchive")
}

/// Pipeline archive scratch/local-inode files that are stale or harmful in any exported IPA.
fn is_always_excluded_pipeline_file(rel: &str) -> bool {
    let base = rel.rsplit('/').next().unwrap_or(rel);
    (rel.starts_with("pso_archive/")
        && (base == "compact-in-progress" || base == "warm_keys.bin" || base.ends_with(".tmp")))
        || base.ends_with(".mtl4a.tmp")
        || base.ends_with(".mtlarchive.tmp")
}

fn game_file_exported_for(rel: &str, md: &fs::Metadata, include_shaders: bool) -> bool {
    if is_always_excluded_pipeline_file(rel) {
        return false;
    }
    if !include_shaders && (is_pipeline_archive_file(rel) || rel.starts_with("pso/")) {
        return false;
    }
    game_file_exported(rel, md)
}

/// Whether a file of the game's folder (`games/<tid>/<rel>`) goes into the export: the player's own saves stay on their device, the caches are rebuilt, a link is never followed
fn game_file_exported(rel: &str, md: &fs::Metadata) -> bool {
    let first = rel.split('/').next().unwrap_or("");
    !(first.starts_with('.')
        // `save_device`, the other accounts' saves (`save_user2..8`), and what the engine keeps beside a save: its capacity (`save.size`), the accounts' names
        // (`save.users`), the copy it writes in while a game runs (`save.work`: the whole save)
        || first.starts_with("save_")
        || first.starts_with("save.")
        // `save-backups`: the engine's copies of the save (one at each start, and those of a sync: save_sync.c), whole saves of the player like the live one
        || first.starts_with("save-")
        // what this app's preparation of the shaders did (`prepare.tsv`, its done markers: `ibuilder_pipeline::prepare`): the libraries are in this app's Metal cache, not in the
        // exported one's, which would say « Shaders prêts » with an empty cache and offer no preparation
        || first.starts_with("prepare.")
        || matches!(
            first,
            "save" | "saves" | "snapshots" | "captures" | "rewrite-cache" | "temp" | "sessions.json"
        )
        // what a session of this app leaves for its own next one: a translation under way (`shaders::learn_shaders`; read in the exported app, it would blame a shader for a crash that was not
        // there), a translator that had no room (`ShaderBridge.prepareForGame`; the exported app would open it before the engine, where addresses are short)
        || rel == "learned_shaders/translating.txt"
        || rel == "learned_shaders/translator_first.txt"
        || rel.starts_with("learned_shaders/work/")
        // exported from where the boot reads it (`extract/`), see `plan`
        || first == ROMFS_DEFAULTS
        // the patched modules of a build that did not finish: every build makes them again, nothing in the exported app reads them
        || first == "mods-exefs"
        // what a mod import that was killed, or is running, leaves beside the mods (`.import-…`, up to 4 GiB): no mod's name starts with a dot
        || rel.starts_with("mods/.")
        || rel == "env.txt.part"
        // whose name `name.txt` is, for the library of this app: the exported one has the name it was exported with
        || rel == "name.auto"
        || md.file_type().is_symlink())
}

/// Whether the plan packs a file of the game's folder as a SPARSE add-on image (its bytes stay in the add-on's container, which must be placed beside the exported app): an
/// `aoc/...img` of at least 32 bytes that is a DirectArchive image (`DMROMFS2`) with its descriptor (`<name>.img.src`) beside it. Any other add-on file is copied whole.
fn is_sparse_aoc(rel: &str, path: &Path, md: &fs::Metadata) -> Result<bool> {
    Ok(rel.split('/').next() == Some("aoc") && is_sparse_image(rel, path, md)?)
}

/// `ibuilder-nup`'s folder of the other programs' RomFS images beside `extract/RomFS.img` (`ibuilder_nup::extract::PROGRAMS`; the engine's `DM_ROMFS_PROGRAMS` default).
const ROMFS_PROGRAMS: &str = "romfs_programs";
/// The game files the build changed, laid over the RomFS at the boot (`ibuilder_pipeline::romfs_defaults`): in `extract/`, or in `games/<id>/` for an older build.
const ROMFS_DEFAULTS: &str = "romfs-defaults";

/// An `.img` of at least 32 bytes that is a DirectArchive image (`DMROMFS2`) with its descriptor (`<name>.img.src`) beside it: the export packs it sparse.
fn is_sparse_image(rel: &str, path: &Path, md: &fs::Metadata) -> Result<bool> {
    Ok(rel.ends_with(".img")
        && md.len() >= 32
        && is_dmromfs2(path)?
        && path.with_extension("img.src").is_file())
}

/// The add-on images of `docs/games/<tid>` that [`plan`] packs sparse (see `is_sparse_aoc`), in the plan's order: what decides which add-on containers the exported app
/// needs beside it. Each one's descriptor is `<image>.img.src`. Empty when the game has no folder.
pub fn sparse_aoc_images(docs: &Path, tid: &str) -> Result<Vec<PathBuf>> {
    let game_dir = docs.join("games").join(tid);
    if !game_dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for (rel, path, md) in walk(&game_dir)? {
        if game_file_exported(&rel, &md) && is_sparse_aoc(&rel, &path, &md)? {
            out.push(path);
        }
    }
    Ok(out)
}

/// The images of `docs/extract/romfs_programs` that [`plan`] packs sparse (the other programs of a Switch 2 Edition, left in their container), in the plan's order: the
/// exported app needs their containers as it needs a sparse add-on's, whatever it takes for the base game. Each one's descriptor is `<image>.img.src`.
pub fn sparse_program_images(docs: &Path) -> Result<Vec<PathBuf>> {
    let dir = docs.join("extract").join(ROMFS_PROGRAMS);
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for (rel, path, md) in walk(&dir)? {
        if md.is_file() && !rel.contains('/') && is_sparse_image(&rel, &path, &md)? {
            out.push(path);
        }
    }
    Ok(out)
}

fn walk(root: &Path) -> Result<Vec<(String, PathBuf, fs::Metadata)>> {
    fn rec(dir: &Path, rel: &str, out: &mut Vec<(String, PathBuf, fs::Metadata)>) -> Result<()> {
        let mut names = Vec::new();
        for entry in fs::read_dir(dir).map_err(io_err(format!("lecture de {}", dir.display())))? {
            let e = entry.map_err(io_err(format!("lecture de {}", dir.display())))?;
            names.push(e.file_name());
        }
        names.sort();
        for n in names {
            let p = dir.join(&n);
            let r = if rel.is_empty() {
                n.to_string_lossy().into_owned()
            } else {
                format!("{rel}/{}", n.to_string_lossy())
            };
            let md =
                fs::symlink_metadata(&p).map_err(io_err(format!("lecture de {}", p.display())))?;
            if md.is_dir() {
                rec(&p, &r, out)?;
            } else {
                out.push((r, p, md));
            }
        }
        Ok(())
    }
    let mut v = Vec::new();
    rec(root, "", &mut v)?;
    Ok(v)
}

fn read_plist(p: &Path) -> Result<Value> {
    let b = fs::read(p).map_err(io_err(format!("lecture de {}", p.display())))?;
    Value::parse(&b).map_err(|e| Error::Plist(format!("{}: {e}", p.display())))
}

/// A file of a shader library an export without shaders keeps: a small top-level table or stamp.
fn is_shader_table(rel: &str, md: &fs::Metadata) -> bool {
    !rel.contains('/')
        && (SHADER_PACK_INPUT_TABLES.contains(&rel) || SHADER_TABLE_EXTRA.contains(&rel))
        && md.is_file()
        && md.len() <= SHADER_TABLE_MAX_BYTES
}

/// Adds the file `path` as `name`, and returns its size.
fn add_file(entries: &mut Vec<Entry>, name: String, path: PathBuf, md: &fs::Metadata) -> u64 {
    entries.push(Entry {
        name,
        mode: 0o100644,
        mtime: mtime_of(md),
        src: Src::File(path),
        size: md.len(),
    });
    md.len()
}

/// The same, and a link stays one (it counts for nothing).
fn add_file_or_link(
    entries: &mut Vec<Entry>,
    name: String,
    path: PathBuf,
    md: &fs::Metadata,
) -> Result<u64> {
    if !md.file_type().is_symlink() {
        return Ok(add_file(entries, name, path, md));
    }
    let t = fs::read_link(&path).map_err(io_err(format!("lien {}", path.display())))?;
    entries.push(Entry {
        name,
        mode: 0o120755,
        mtime: mtime_of(md),
        src: Src::Link(t.to_string_lossy().into_owned()),
        size: 0,
    });
    Ok(0)
}

/// Adds every regular file of `dir` that `keep` takes (its path in `dir`) under `at` in the archive, and returns their bytes. A folder that is not there adds nothing.
fn add_tree(
    entries: &mut Vec<Entry>,
    dir: &Path,
    at: &str,
    keep: impl Fn(&str) -> bool,
) -> Result<u64> {
    if !dir.is_dir() {
        return Ok(0);
    }
    let mut bytes = 0;
    for (rel, path, md) in walk(dir)? {
        if !md.is_file() || rel.ends_with(".DS_Store") || !keep(&rel) {
            continue;
        }
        bytes += add_file(entries, format!("{at}{rel}"), path, &md);
    }
    Ok(bytes)
}

/// The seed list the app downloaded for the game (`ibuilder_pipeline::seedstore`), when the pack does not hold one a start compiles from yet: the player reads its library from
/// its bundle, where no top-up writes, and downloads nothing itself.
fn downloaded_list(docs: &Path, tid: &str, pack: &Path) -> Option<(PathBuf, fs::Metadata)> {
    let starts = |l: &str| !l.is_empty() && !l.starts_with('#') && !l.starts_with("G\t");
    let own = fs::read_to_string(pack.join(SEED_LISTS[1])).unwrap_or_default();
    if pack.join(SEED_LISTS[0]).is_file() || own.lines().any(starts) {
        return None;
    }
    let list = docs.join("seed-lists").join(tid).join(SEED_LISTS[0]);
    let md = fs::metadata(&list).ok().filter(|m| m.is_file())?;
    Some((list, md))
}

/// The value of a `key<TAB>value` row.
fn tsv_value<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines()
        .filter_map(|l| l.split_once('\t'))
        .find_map(|(k, v)| (k.trim() == key).then(|| v.trim()))
}

/// `(built, total)` of a library made with « Shaders construits avant le premier lancement : Essentiels » and not finished since (`pack.txt`: `partial 1`, the pipeline's
/// `partial_pack`); a count it does not say is 0.
fn partial_library(pack: &Path) -> Option<(u64, u64)> {
    let text = fs::read_to_string(pack.join("pack.txt")).ok()?;
    if tsv_value(&text, "partial") != Some("1") {
        return None;
    }
    let n = |k| {
        tsv_value(&text, k)
            .and_then(|v| v.parse().ok())
            .unwrap_or(0)
    };
    Some((n("fast_boot_built"), n("fast_boot_total")))
}

/// `8297` as `8 297` (no-break spaces).
fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push('\u{a0}');
        }
        out.push(c);
    }
    out
}

/// The one row of `programs.tsv` an export carries, from the build's (`stage_multi_program_flat`): program 0, with the tag its modules have in the framework. Without the table the boot
/// (`set_programs_env`) looks for untagged modules and finds none. The other fields are paths of this device, and only the Mac reads them.
fn first_program_row(tsv: &str) -> Option<String> {
    let row = tsv.lines().find(|l| {
        let first = l.split('\t').next().unwrap_or("").trim();
        first.parse::<u16>() == Ok(0)
    })?;
    let tag = row
        .split('\t')
        .find_map(|f| f.strip_prefix("DM_EMBED_TAG="))
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .unwrap_or("p0");
    Some(format!(
        "# The first program of this collection, the only one this export carries\n0\tDM_EMBED_TAG={tag}\n"
    ))
}

/// What the app holds for every game that a player may want in the exported one: the Miis (imported, or made in a game) and the system archives, under `Documents/system`.
fn is_system_data(rel: &str) -> bool {
    rel.starts_with("sysdata/")
        || rel == "save/8000000000000030/MiiDatabase.dat"
        || rel == "host/MiiDatabase.dat"
}

/// `pack` relative to Documents (the manifest's `shader_pack`, where the player installs the library).
fn pack_relative(pack: &Path, docs: &Path) -> Result<String> {
    Ok(pack
        .strip_prefix(docs)
        .map_err(|_| {
            Error::Unsupported(format!(
                "la bibliothèque de shaders {} n'est pas dans Documents",
                pack.display()
            ))
        })?
        .to_string_lossy()
        .into_owned())
}

fn short_bundle_name(name: &str) -> String {
    name.chars()
        .take(15)
        .collect::<String>()
        .trim_end()
        .to_string()
}

/// What LiveContainer adds to the app it installed (this one, when iBuilderNX is its guest). `LCAppInfo.plist` names the guest's data folder: an IPA that
/// carried it would open in iBuilderNX's own Documents, over its games.
fn is_live_container_file(rel: &str) -> bool {
    let base = rel.rsplit('/').next().unwrap_or(rel);
    matches!(
        base,
        "LCAppInfo.plist" | "LCAppExtension.plist" | "LCAppIconLight.png" | "LCAppIconDark.png"
    ) || base.ends_with("_LiveContainerPatchBackUp")
}

const USAGE_DESCRIPTION_KEYS: [&str; 3] = [
    "NSLocalNetworkUsageDescription",
    "NSPhotoLibraryAddUsageDescription",
    "NSBluetoothAlwaysUsageDescription",
];

fn rewrite_usage_descriptions(d: &mut Value, game_name: &str) {
    for k in USAGE_DESCRIPTION_KEYS {
        if let Some(s) = d.get(k).and_then(Value::as_str).map(str::to_string) {
            d.set(k, Value::String(s.replace("iBuilderNX", game_name)));
        }
    }
}

/// The Info.plist of the player: the app's, with its own identity.
fn player_info_plist(src: &Value, id: &str, name: &str, tid: &str, icons: bool) -> Value {
    let mut d = src.clone();
    d.set("CFBundleIdentifier", Value::String(id.into()));
    d.set("CFBundleDisplayName", Value::String(name.into()));
    d.set("CFBundleName", Value::String(short_bundle_name(name)));
    d.set("IBExportedGame", Value::String(tid.into()));
    rewrite_usage_descriptions(&mut d, name);
    // The player builds nothing and imports nothing: the app's document types and background build tasks stay behind.
    for k in [
        "CFBundleDocumentTypes",
        "CFBundleURLTypes",
        "LSApplicationQueriesSchemes",
        "UTExportedTypeDeclarations",
        "UTImportedTypeDeclarations",
        "BGTaskSchedulerPermittedIdentifiers",
        "UIBackgroundModes",
        // Never expose the exported game's Documents folder. `NSBonjourServices` stays: local multiplayer's discovery (lan_discovery.m) needs it, and it only runs
        // when the player turns « Multijoueur local » on (off by default). `IBNXReportEmail` stays too: the player's log mail is addressed to it.
        "UIFileSharingEnabled",
        // LiveContainer's own notes about the guest (see is_live_container_file)
        "LCDataUUID",
        "LCContainers",
        "LCPatchRevision",
        "LCTweakFolder",
        "LCBundleIdentifier",
        "LCBundleExecutable",
        "LCOrignalBundleIdentifier",
    ] {
        d.remove(k);
    }
    if icons {
        let mut primary = Value::dict();
        primary.set(
            "CFBundleIconFiles",
            Value::Array(vec![Value::String("GameIcon60x60".into())]),
        );
        let mut icons = Value::dict();
        icons.set("CFBundlePrimaryIcon", primary);
        d.set("CFBundleIcons", icons);
        d.remove("CFBundleIcons~ipad");
        d.remove("CFBundleIconName");
    }
    d
}

/// Rewrites a localized `*.lproj/InfoPlist.strings` plist so iOS displays the exported game's name instead of `iBuilderNX`.
fn player_info_plist_strings(raw: &[u8], game_name: &str) -> Option<Vec<u8>> {
    let mut d = Value::parse(raw).ok()?;
    if !matches!(d, Value::Dict(_)) {
        return None;
    }
    d.set("CFBundleDisplayName", Value::String(game_name.into()));
    d.set("CFBundleName", Value::String(short_bundle_name(game_name)));
    rewrite_usage_descriptions(&mut d, game_name);
    Some(d.to_xml())
}

/// The framework's Info.plist, complete: what the chain wrote is only what zsign reads; an installer also wants an
/// identifier of its own, a version and the platform.
fn framework_info_plist(original: Option<Value>, app: &Value, id: &str) -> Value {
    let mut d = original.unwrap_or_else(Value::dict);
    d.set("CFBundleExecutable", Value::String("DmGameProbe".into()));
    d.set(
        "CFBundleIdentifier",
        Value::String(format!("{id}.DmGameProbe")),
    );
    d.set("CFBundleName", Value::String("DmGameProbe".into()));
    d.set("CFBundlePackageType", Value::String("FMWK".into()));
    d.set("CFBundleInfoDictionaryVersion", Value::String("6.0".into()));
    d.set("CFBundleShortVersionString", Value::String("1.0".into()));
    d.set("CFBundleVersion", Value::String("1".into()));
    for k in [
        "MinimumOSVersion",
        "CFBundleSupportedPlatforms",
        "UIDeviceFamily",
    ] {
        if let Some(v) = app.get(k) {
            d.set(k, v.clone());
        }
    }
    d
}

/// Reads the trimmed value (comments stripped) of `key<TAB>value` from `gameapp.settings.tsv` (last matching row wins).
fn app_setting_value(path: &Path, key: &str) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    let mut found = None;
    for l in text.lines() {
        let Some((k, v)) = l.split_once('\t') else {
            continue;
        };
        if k.trim() == key {
            let val = v.split('#').next().unwrap_or("").trim().to_lowercase();
            if !val.is_empty() {
                found = Some(val);
            }
        }
    }
    found
}

/// A `key<TAB>value` row of the app's `gameapp.settings.tsv` that says on (`1`, `on`, `yes`, `true`; a `#` comment after the value is not read)
fn app_setting_on(path: &Path, key: &str) -> bool {
    app_setting_value(path, key).is_some_and(|v| matches!(v.as_str(), "1" | "on" | "yes" | "true"))
}

fn text_kv(text: &str, key: &str) -> String {
    text.lines()
        .find_map(|l| l.strip_prefix(key).and_then(|r| r.strip_prefix('=')))
        .unwrap_or("")
        .trim()
        .to_string()
}

/// Whether a `DMROMFS1` shader image stores LZ4 records (`ENTRY_FLAG = 4` in `ibuilder-libpack`).
fn dmromfs1_holds_lz4_records(path: &Path) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    const HEADER: u64 = 32;
    const ENTRY: usize = 24;
    const MAX_INDEX: u64 = 128 << 20;
    const ENTRY_FLAG_LZ4: u8 = 4;
    let Ok(mut f) = File::open(path) else {
        return false;
    };
    let Ok(size) = f.metadata().map(|m| m.len()) else {
        return false;
    };
    if size < HEADER {
        return false;
    }
    let mut head = [0u8; 32];
    if f.read_exact(&mut head).is_err() || &head[..8] != b"DMROMFS1" {
        return false;
    }
    let (Some(ioff), Some(isz), Some(n)) =
        (read_u64(&head, 8), read_u64(&head, 16), read_u64(&head, 24))
    else {
        return false;
    };
    if ioff < HEADER
        || isz > MAX_INDEX
        || ioff.checked_add(isz) != Some(size)
        || n.checked_mul(ENTRY as u64).is_none_or(|b| b > isz)
    {
        return false;
    }
    if f.seek(SeekFrom::Start(ioff)).is_err() {
        return false;
    }
    let mut index = vec![0u8; isz as usize];
    if f.read_exact(&mut index).is_err() {
        return false;
    }
    index[..n as usize * ENTRY]
        .as_chunks::<ENTRY>()
        .0
        .iter()
        .any(|e| e[23] & ENTRY_FLAG_LZ4 != 0)
}

fn pack_holds_lz4_records(pack: &Path) -> bool {
    fs::read_dir(pack).is_ok_and(|rd| {
        rd.flatten().any(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name.starts_with("b-")
                && name.ends_with(".img")
                && dmromfs1_holds_lz4_records(&e.path())
        })
    })
}

fn pack_has_none_marker(pack: &Path) -> bool {
    let mut s = pack.as_os_str().to_os_string();
    s.push(".none");
    Path::new(&s).is_file()
}

/// Only suggest « Réassembler le moteur » when `reassemble_only` can succeed and the host can read the existing shader library.
fn can_reassemble_instead(
    stamp: &str,
    want_chain: &str,
    docs: &Path,
    shader_pack: &Path,
    host_supports_libpack: bool,
) -> bool {
    let flat = docs.join("extract").join("flat");
    let flat_ok = fs::read_dir(&flat).is_ok_and(|mut rd| rd.next().is_some());
    if !flat_ok {
        return false;
    }
    let have_chain = text_kv(stamp, "shader_chain");
    let chain_ok = (!want_chain.is_empty() && !have_chain.is_empty() && want_chain == have_chain)
        || shader_pack.join("gl").join("gl_shaders.tsv").is_file()
        || shader_pack.join("vk").join("vk_shaders.tsv").is_file()
        || pack_has_none_marker(shader_pack);
    if !chain_ok {
        return false;
    }
    host_supports_libpack || !pack_holds_lz4_records(shader_pack)
}

/// `framework_matches` of the pipeline: the framework was built by this app's host.
fn stamp_matches(
    stamp: &str,
    bundle: &Path,
    expected: Option<&str>,
    docs: &Path,
    shader_pack: &Path,
    host_sha: Option<&str>,
) -> Result<()> {
    let bp = bundle.join("HyperBuild.plist");
    let Ok(raw) = fs::read(&bp) else {
        return Ok(());
    }; // a harness bundle without it: nothing to compare
    let info = Value::parse(&raw).map_err(|e| Error::Plist(format!("{}: {e}", bp.display())))?;
    let s = |k: &str| {
        info.get(k)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    let (mut want_fw, want_build) = (s("framework_id"), s("app_build"));
    if let Some(e) = expected.filter(|e| !e.is_empty()) {
        want_fw = e.to_string();
    }
    let (have_fw, have_build) = (text_kv(stamp, "framework_id"), text_kv(stamp, "app_build"));
    let ok = if !want_fw.is_empty() && !have_fw.is_empty() {
        want_fw == have_fw
    } else {
        !want_build.is_empty() && want_build == have_build
    };
    if ok {
        Ok(())
    } else {
        let id = |fw: &str, build: &str| {
            if fw.is_empty() {
                format!("build {}", if build.is_empty() { "inconnu" } else { build })
            } else {
                format!("framework {fw}")
            }
        };
        let host_supports_libpack = s("shader_lib_pack") != "0" && host_sha.is_none();
        let action = if can_reassemble_instead(
            stamp,
            &s("shader_chain"),
            docs,
            shader_pack,
            host_supports_libpack,
        ) {
            "touche « Réassembler le moteur » sur sa fiche avant de l'exporter"
        } else {
            "reconstruis-le avant de l'exporter"
        };
        Err(Error::Stale(format!(
            "le jeu a été construit par une autre version de l'app ({}, cette app : {}) : {action}",
            id(&have_fw, &have_build),
            id(&want_fw, &want_build)
        )))
    }
}

fn filtered_entitlements(raw: Option<Vec<u8>>, mask: Option<u32>) -> Vec<u8> {
    if let Some(m) = mask {
        if m == 0 {
            return Vec::new();
        }
        let mut out = Value::dict();
        if m & ENT_INCREASED_MEMORY != 0 {
            out.set(KEPT_ENTITLEMENTS[0], Value::Bool(true));
        }
        if m & ENT_EXTENDED_VA != 0 {
            out.set(KEPT_ENTITLEMENTS[1], Value::Bool(true));
        }
        if m & ENT_DEBUG_MEMORY != 0 {
            out.set(KEPT_ENTITLEMENTS[2], Value::Bool(true));
        }
        return out.to_xml();
    }
    let mut out = Value::dict();
    if let Some(Ok(Value::Dict(items))) = raw.map(|r| Value::parse(&r)) {
        for (k, v) in items {
            if KEPT_ENTITLEMENTS.contains(&k.as_str()) {
                out.set(&k, v);
            }
        }
    }
    if matches!(&out, Value::Dict(d) if d.is_empty()) {
        out.set(KEPT_ENTITLEMENTS[0], Value::Bool(true));
    }
    out.to_xml()
}

fn is_valid_title_id(tid: &str) -> bool {
    tid.len() == 16 && tid.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The shader translator, in the app's bundle.
const BRIDGE: &str = "Frameworks/RyujinxShaderBridge.framework/RyujinxShaderBridge";

fn skip_app_entry(rel: &str, has_custom_icons: bool, keep_bridge: bool) -> bool {
    rel == "Info.plist"
        || (has_custom_icons
            && (rel == "Assets.car" || (rel.starts_with("AppIcon") && rel.ends_with(".png"))))
        || rel == "embedded.mobileprovision"
        || rel.starts_with("_CodeSignature/")
        || rel.contains("/_CodeSignature/")
        || rel.strip_prefix(FOLDER).is_some_and(|r| r.starts_with('/'))
        || rel.starts_with("SlotGames/")
        || rel.starts_with("Frameworks/DmGameProbe.framework/")
        || rel.ends_with(".DS_Store")
        || is_live_container_file(rel)
        || (!keep_bridge && rel.starts_with("Frameworks/RyujinxShaderBridge.framework/"))
}

pub fn plan(req: &Request<'_>) -> Result<Plan> {
    let docs = req.documents;
    let tid = req.title_id;
    if !is_valid_title_id(tid) {
        return Err(Error::Unsupported(format!(
            "title_id invalide : {tid:?} (16 chiffres hexadécimaux attendus)"
        )));
    }
    let need = |p: PathBuf, what: &str| -> Result<PathBuf> {
        if p.exists() {
            Ok(p)
        } else {
            Err(Error::Missing(format!(
                "{what} est absent ({}) : construis le jeu, puis exporte-le",
                p.display()
            )))
        }
    };
    let src_info_path = need(req.app_bundle.join("Info.plist"), "l'Info.plist de l'app")?;
    let src_info = read_plist(&src_info_path)?;
    let exe_name = src_info
        .get("CFBundleExecutable")
        .and_then(Value::as_str)
        .ok_or_else(|| Error::Plist("l'Info.plist de l'app n'a pas de CFBundleExecutable".into()))?
        .to_string();
    let display = safe_display_name(req.game_name, tid);
    let name = safe_name(&display, tid);
    let bundle_id = req
        .bundle_id
        .map(str::to_string)
        .unwrap_or_else(|| format!("{BUNDLE_ID_PREFIX}.{}", tid.to_ascii_lowercase()));
    let app_dir = format!("{name}.app");
    let prefix = format!("Payload/{app_dir}/");
    let mut warnings = Vec::new();
    let mut entries: Vec<Entry> = Vec::new();
    let mut sizes = Sizes::default();
    let now = now_unix();

    let add_bytes = |entries: &mut Vec<Entry>, name: String, bytes: Vec<u8>| {
        let size = bytes.len() as u64;
        entries.push(Entry {
            name,
            mode: 0o100644,
            mtime: now,
            src: Src::Bytes(bytes),
            size,
        });
    };

    // -- the player: the app's own files
    let skip_app =
        |rel: &str| -> bool { skip_app_entry(rel, !req.icons.is_empty(), req.keep_bridge) };
    for (rel, path, md) in walk(req.app_bundle)? {
        if skip_app(&rel) {
            continue;
        }
        let name = format!("{prefix}{rel}");
        if md.file_type().is_symlink() {
            let t = fs::read_link(&path).map_err(io_err(format!("lien {}", path.display())))?;
            entries.push(Entry {
                name,
                mode: 0o120755,
                mtime: mtime_of(&md),
                src: Src::Link(t.to_string_lossy().into_owned()),
                size: 0,
            });
            continue;
        }
        if rel.ends_with(".lproj/InfoPlist.strings")
            && let Ok(raw) = fs::read(&path)
            && let Some(bytes) = player_info_plist_strings(&raw, &display)
        {
            sizes.app += bytes.len() as u64;
            add_bytes(&mut entries, name, bytes);
            continue;
        }
        let kind = macho::kind(&path).map_err(io_err(format!("lecture de {}", path.display())))?;
        let mode = 0o100000 | (md.permissions_mode() & 0o777);
        let thin = if kind == macho::Kind::Other {
            macho::arm64_slice(&path)
        } else {
            None
        };
        let kind = if thin.is_some() {
            macho::Kind::Thin64 { filetype: 6 }
        } else {
            kind
        };
        match kind {
            macho::Kind::Other => {
                return Err(Error::Unsupported(format!(
                    "{rel} est un binaire 32 bits ou sans tranche arm64 : l'export ne sait pas le signer"
                )));
            }
            macho::Kind::Thin64 { .. } => {
                let role = if rel == exe_name {
                    Role::Main
                } else if let Some(fw) = rel
                    .strip_prefix("Frameworks/")
                    .and_then(|r| r.split_once(".framework/"))
                    .filter(|(n, last)| *last == *n)
                {
                    let plist = req
                        .app_bundle
                        .join("Frameworks")
                        .join(format!("{}.framework", fw.0))
                        .join("Info.plist");
                    let id = read_plist(&plist).ok().and_then(|v| {
                        v.get("CFBundleIdentifier")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                    });
                    Role::Framework(id.unwrap_or_else(|| format!("{bundle_id}.{}", fw.0)))
                } else {
                    Role::Loose
                };
                // LiveContainer drops the executable bit of what it patches, and a copy may lose it too:
                // every Mach-O goes out 0755, as Xcode ships them, so no re-signer trips on it
                entries.push(Entry {
                    name,
                    mode: 0o100755,
                    mtime: mtime_of(&md),
                    src: Src::Macho {
                        orig: path,
                        role,
                        thin,
                    },
                    size: thin.map_or(md.len(), |t| t.1),
                });
            }
            macho::Kind::No => entries.push(Entry {
                name,
                mode,
                mtime: mtime_of(&md),
                src: Src::File(path),
                size: md.len(),
            }),
        }
        sizes.app += entries.last().map_or(0, |e| e.size);
    }
    let main_exe = format!("{prefix}{exe_name}");
    if !entries.iter().any(|e| e.name == main_exe) {
        return Err(Error::Missing(format!(
            "l'exécutable {exe_name} n'est pas dans {}",
            req.app_bundle.display()
        )));
    }
    let main_path = req.app_bundle.join(&exe_name);
    let entitlements =
        filtered_entitlements(macho::entitlements_of(&main_path), req.entitlement_mask);

    // -- the game's framework (Frameworks/DmGameProbe.framework)
    let fw_src = need(docs.join("DmGameProbe.framework"), "le framework construit")?;
    let fw_exe = need(
        fw_src.join("DmGameProbe"),
        "l'exécutable DmGameProbe du framework",
    )?;
    let md = fs::metadata(&fw_exe).map_err(io_err("DmGameProbe"))?;
    match macho::kind(&fw_exe).map_err(io_err("DmGameProbe"))? {
        macho::Kind::Thin64 { .. } => {}
        _ => {
            return Err(Error::Unsupported(
                "DmGameProbe n'est pas un Mach-O arm64 64 bits".into(),
            ));
        }
    }
    let fw_name = format!("{prefix}Frameworks/DmGameProbe.framework/");
    entries.push(Entry {
        name: format!("{fw_name}DmGameProbe"),
        mode: 0o100755,
        mtime: mtime_of(&md),
        src: Src::Macho {
            orig: fw_exe,
            role: Role::Framework(format!("{bundle_id}.DmGameProbe")),
            thin: None,
        },
        size: md.len(),
    });
    sizes.game += md.len();
    let orig_fw_plist = read_plist(&fw_src.join("Info.plist")).ok();
    let fw_plist = framework_info_plist(orig_fw_plist, &src_info, &bundle_id).to_xml();
    sizes.game += fw_plist.len() as u64;
    add_bytes(&mut entries, format!("{fw_name}Info.plist"), fw_plist);
    for (rel, path, md) in walk(&fw_src)? {
        if rel == "DmGameProbe" || rel == "Info.plist" || rel.starts_with("_CodeSignature/") {
            continue;
        }
        sizes.game += add_file_or_link(&mut entries, format!("{fw_name}{rel}"), path, &md)?;
    }

    // -- the framework stamp: this app built it, and it is signed for a player (no more "export only")
    let stamp_path = need(
        docs.join("gameapp.framework"),
        "le tampon du framework (gameapp.framework)",
    )?;
    let stamp = fs::read_to_string(&stamp_path).map_err(io_err("gameapp.framework"))?;
    stamp_matches(
        &stamp,
        req.app_bundle,
        req.expected_framework_id,
        docs,
        req.shader_pack,
        req.host_sha,
    )?;
    // The player compares its framework with the identity of its own bundle: that bundle must carry the one the game was assembled
    // under (the active OTA host folded in), or an exported game would be called stale by the very app that carries it.
    let stamp_fw = text_kv(&stamp, "framework_id");
    let mut shader_chain = String::new();
    if let Some(i) = entries
        .iter()
        .position(|e| e.name == format!("{prefix}HyperBuild.plist"))
        && let Ok(mut hb) = read_plist(&req.app_bundle.join("HyperBuild.plist"))
    {
        shader_chain = hb
            .get("shader_chain")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if !stamp_fw.is_empty()
            && hb.get("framework_id").and_then(Value::as_str) != Some(stamp_fw.as_str())
        {
            hb.set("framework_id", Value::String(stamp_fw));
            let bytes = hb.to_xml();
            sizes.app = sizes.app - entries[i].size + bytes.len() as u64;
            entries[i] = Entry {
                name: entries[i].name.clone(),
                mode: 0o100644,
                mtime: now,
                src: Src::Bytes(bytes.clone()),
                size: bytes.len() as u64,
            };
        }
    }
    let kept: String = stamp
        .lines()
        .filter(|l| !l.starts_with("signature="))
        .map(|l| format!("{l}\n"))
        .collect();
    let g = format!("{prefix}{FOLDER}/");
    sizes.game += kept.len() as u64;
    add_bytes(
        &mut entries,
        format!("{g}documents/gameapp.framework"),
        kept.into_bytes(),
    );

    // -- small files seeded into Documents
    let profile = need(docs.join("profile.tsv"), "le profil du jeu (profile.tsv)")?;
    let md = fs::metadata(&profile).map_err(io_err("profile.tsv"))?;
    sizes.game += add_file(
        &mut entries,
        format!("{g}documents/profile.tsv"),
        profile,
        &md,
    );
    let derived = docs.join("profile-derived").join(tid);
    if derived.is_dir() {
        for (rel, path, md) in walk(&derived)? {
            sizes.game += add_file_or_link(
                &mut entries,
                format!("{g}documents/profile-derived/{tid}/{rel}"),
                path,
                &md,
            )?;
        }
    }
    // the table fetched online for a game the app does not know, with the tables beside it, and the pack the derived one was made from: where the boot looks for them
    // (`tsv::game_table_sources`, `profilepack::base_table`), so that a table of upstream or of a publisher is not taken for a guessed one
    let from_pack = derived.join("from-pack.txt").is_file();
    for folder in ["profiles-cache", "profile-packs"] {
        if folder == "profile-packs" && !from_pack {
            continue;
        }
        sizes.game += add_tree(
            &mut entries,
            &docs.join(folder).join(tid),
            &format!("{g}documents/{folder}/{tid}/"),
            |_| true,
        )?;
    }
    // what the player made for every game: the touch buttons' layout (a game without its own uses it) and the settings profiles
    for name in ["touch_layout.json", "custom-profiles.json"] {
        let file = docs.join(name);
        let Ok(md) = fs::metadata(&file) else {
            continue;
        };
        if md.is_file() {
            sizes.game += add_file(&mut entries, format!("{g}documents/{name}"), file, &md);
        }
    }
    let mut system = Vec::new();
    let system_bytes = add_tree(
        &mut system,
        &docs.join("system"),
        &format!("{g}documents/system/"),
        is_system_data,
    )?;
    if req.include_system {
        sizes.game += system_bytes;
        entries.append(&mut system);
    }
    let game_dir = docs.join("games").join(tid);
    let (mut have_name, mut have_icon) = (false, false);
    let mut aoc_sparse: Vec<String> = Vec::new();
    if game_dir.is_dir() {
        for (rel, path, md) in walk(&game_dir)? {
            if !game_file_exported_for(&rel, &md, req.include_shaders) {
                continue;
            }
            // a full add-on image needs no descriptor: the one beside its sparse image stays home
            if rel
                .strip_suffix(".src")
                .is_some_and(|img| req.aoc_full.iter().any(|(r, _)| r == img))
            {
                continue;
            }
            if is_sparse_aoc(&rel, &path, &md)? {
                if let Some((_, full)) = req.aoc_full.iter().find(|(r, _)| *r == rel) {
                    let fmd = fs::metadata(full).map_err(io_err(format!("{}", full.display())))?;
                    sizes.game += add_file(
                        &mut entries,
                        format!("{g}documents/games/{tid}/{rel}"),
                        full.clone(),
                        &fmd,
                    );
                    continue;
                }
                let (piece, total_len, idx_off) = pack_sparse_dmromfs2(&path, md.len())?;
                sizes.game += piece.len() as u64;
                add_bytes(
                    &mut entries,
                    format!("{g}aoc-sparse/games/{tid}/{rel}.sparse"),
                    piece,
                );
                aoc_sparse.push(format!("games/{tid}/{rel}:{total_len}:{idx_off}"));
                continue;
            }
            have_name |= rel == "name.txt";
            have_icon |= rel == "icon.jpg";
            let n = add_file(
                &mut entries,
                format!("{g}documents/games/{tid}/{rel}"),
                path,
                &md,
            );
            if req.include_shaders && is_pipeline_archive_file(&rel) {
                sizes.pipeline_archive += n;
            } else if req.include_shaders && rel.starts_with("pso/") {
                sizes.shaders += n;
            } else {
                sizes.game += n;
            }
        }
    }
    // the player's library lists a game by its folder: a name, and the cover the build extracted when the folder has none
    if !have_name {
        let n = format!("{display}\n");
        sizes.game += n.len() as u64;
        add_bytes(
            &mut entries,
            format!("{g}documents/games/{tid}/name.txt"),
            n.into_bytes(),
        );
    }
    let extracted_icon = docs.join("extract").join("icon.jpg");
    if !have_icon && extracted_icon.is_file() {
        let md = fs::metadata(&extracted_icon).map_err(io_err("extract/icon.jpg"))?;
        sizes.game += add_file(
            &mut entries,
            format!("{g}documents/games/{tid}/icon.jpg"),
            extracted_icon,
            &md,
        );
    }

    // -- the rewritten modules
    let flat = need(
        docs.join("extract").join("flat"),
        "les modules réécrits (extract/flat)",
    )?;
    for (rel, path, md) in walk(&flat)? {
        sizes.game += add_file_or_link(&mut entries, format!("{g}extract/flat/{rel}"), path, &md)?;
    }
    let extracted_nacp = docs.join("extract").join("control.nacp");
    if extracted_nacp.is_file() {
        let md = fs::metadata(&extracted_nacp).map_err(io_err("extract/control.nacp"))?;
        sizes.game += add_file(
            &mut entries,
            format!("{g}extract/control.nacp"),
            extracted_nacp,
            &md,
        );
    }

    // -- the offline pages (`DM_HTML`): BioShock stops on its legal notice without them
    sizes.game += add_tree(
        &mut entries,
        &docs.join("extract").join("html"),
        &format!("{g}extract/html/"),
        |_| true,
    )?;

    // -- the game files the build changed, laid over the RomFS
    let new_defaults = docs.join("extract").join(ROMFS_DEFAULTS);
    let defaults = if new_defaults.is_dir() {
        new_defaults
    } else {
        game_dir.join(ROMFS_DEFAULTS) // a build from before they moved to extract/
    };
    sizes.game += add_tree(
        &mut entries,
        &defaults,
        &format!("{g}extract/{ROMFS_DEFAULTS}/"),
        |_| true,
    )?;

    // -- the other programs' RomFS (`extract/romfs_programs/<index>.img`, a Switch 2 Edition's upgrade beside its Switch 1 game): the engine mounts
    // them beside `extract/RomFS.img`. A full image travels whole; a DirectArchive one travels as its index and descriptor, rebuilt like a sparse add-on.
    let progs = docs.join("extract").join(ROMFS_PROGRAMS);
    let mut programs_sparse = false;
    if progs.is_dir() {
        for (rel, path, md) in walk(&progs)? {
            if !md.is_file() || rel.contains('/') {
                continue;
            }
            let as_docs = format!("extract/{ROMFS_PROGRAMS}/{rel}");
            if is_sparse_image(&rel, &path, &md)? {
                let (piece, total_len, idx_off) = pack_sparse_dmromfs2(&path, md.len())?;
                sizes.game += piece.len() as u64;
                add_bytes(
                    &mut entries,
                    format!("{g}aoc-sparse/{as_docs}.sparse"),
                    piece,
                );
                aoc_sparse.push(format!("{as_docs}:{total_len}:{idx_off}"));
                programs_sparse = true;
                continue;
            }
            sizes.game += add_file(&mut entries, format!("{g}documents/{as_docs}"), path, &md);
        }
    }
    if programs_sparse {
        warnings.push("les autres programmes du jeu (Switch 2 Edition) restent liés à son conteneur : importe-le (et prod.keys pour un .nsp/.xci) dans l'app exportée avec ses boutons d'import".into());
    }

    // the games of a collection (`extract/flat_multi`, `programs.tsv`) are not carried: only its menu boots in the exported app
    let programs =
        fs::read_to_string(docs.join("extract").join("programs.tsv")).unwrap_or_default();
    if let Some(row) = first_program_row(&programs) {
        sizes.game += row.len() as u64;
        add_bytes(
            &mut entries,
            format!("{g}extract/programs.tsv"),
            row.into_bytes(),
        );
    }
    if programs
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .count()
        > 1
    {
        warnings.push("ce jeu est une collection : l'app exportée n'emporte que son programme principal, les autres jeux du menu n'y démarrent pas".into());
    }

    // -- the shader library
    let shaders_partial = partial_library(req.shader_pack);
    let translates = req.keep_bridge && req.app_bundle.join(BRIDGE).is_file();
    if let Some((built, total)) = shaders_partial {
        let count = if built > 0 && total > built {
            format!(" ({} sur {})", grouped(built), grouped(total))
        } else {
            String::new()
        };
        warnings.push(if translates {
            format!("Bibliothèque de shaders incomplète{count} : l'app exportée traduira les shaders qui manquent pendant la partie, avec une courte pause la première fois.")
        } else {
            format!("Bibliothèque de shaders incomplète{count} : l'app exportée ne sait pas traduire les shaders qui manquent, des objets resteront invisibles en jeu. Touche d'abord « Reconstruire » sur la fiche du jeu : ce build la termine.")
        });
    }
    let mut shader_rows: Option<usize> = None;
    let pack_rel;
    if req.include_shaders {
        let pack = need(
            req.shader_pack.to_path_buf(),
            "la bibliothèque de shaders du jeu",
        )?;
        pack_rel = pack_relative(&pack, docs)?;
        let mut pack_files = 0usize;
        for (rel, path, md) in walk(&pack)? {
            // a link would be followed when the archive is written, with the link's own size: a broken archive
            if !md.is_file() {
                continue;
            }
            sizes.shaders += md.len();
            if is_shader_table(&rel, &md) {
                sizes.shader_tables += md.len();
            }
            pack_files += 1;
            add_file(&mut entries, format!("{g}pack/{rel}"), path, &md);
        }
        if pack_files == 0 {
            return Err(Error::Missing(format!(
                "la bibliothèque de shaders {} est vide : construis le jeu",
                pack.display()
            )));
        }
        if let Some((list, md)) = downloaded_list(docs, tid, &pack) {
            sizes.shaders += md.len();
            sizes.shader_tables += add_file(
                &mut entries,
                format!("{g}pack/{}", SEED_LISTS[0]),
                list,
                &md,
            );
        }
    } else {
        // « sans les shaders »: the library stays out, its small tables and the stamps go beside the manifest. A library that is not there is not an error
        // here: nothing is promised.
        let pack = req.shader_pack;
        pack_rel = pack_relative(pack, docs)?;
        if pack.is_dir() {
            for (rel, path, md) in walk(pack)? {
                if !is_shader_table(&rel, &md) {
                    sizes.shaders_omitted += md.len();
                    continue;
                }
                if rel == "shader_map.tsv" {
                    shader_rows = Some(
                        fs::read_to_string(&path)
                            .map(|t| {
                                t.lines()
                                    .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
                                    .count()
                                    .saturating_sub(1) // the header row
                            })
                            .unwrap_or(0),
                    );
                }
                sizes.game += add_file(
                    &mut entries,
                    format!("{g}{SHADER_TABLES_DIR}/{rel}"),
                    path,
                    &md,
                );
            }
            if let Some((list, md)) = downloaded_list(docs, tid, pack) {
                sizes.game += add_file(
                    &mut entries,
                    format!("{g}{SHADER_TABLES_DIR}/{}", SEED_LISTS[0]),
                    list,
                    &md,
                );
            }
        }
        warnings.push("export sans les shaders : la bibliothèque de shaders n'est pas dans l'IPA ; l'app exportée a besoin du fichier <identifiant>.shaders.tar fait par iBuilderNX (Fichiers › Sur mon iPhone › cette app) avant de jouer".into());
    }

    // -- the game's files
    let img = need(
        docs.join("extract").join("RomFS.img"),
        "les fichiers du jeu (extract/RomFS.img)",
    )?;
    let img_md = fs::metadata(&img).map_err(io_err("RomFS.img"))?;
    let mut magic = [0u8; 8];
    {
        use std::io::Read;
        File::open(&img)
            .and_then(|mut f| f.read_exact(&mut magic))
            .map_err(io_err("RomFS.img"))?;
    }
    let full_image_meta = |full: &Path| -> Result<fs::Metadata> {
        let mut m = [0u8; 8];
        {
            use std::io::Read;
            File::open(full)
                .and_then(|mut f| f.read_exact(&mut m))
                .map_err(io_err("image complète"))?;
        }
        if &m != b"DMROMFS1" {
            return Err(Error::Unsupported(format!(
                "{} n'est pas une image DMROMFS1 complète",
                full.display()
            )));
        }
        fs::metadata(full).map_err(io_err(format!("image complète {}", full.display())))
    };
    let mut romfs_kv: Vec<(String, String)> = Vec::new();
    // « sans RomFS.img » of a DirectArchive game: the caller wrote its full image beside the IPA (the one file the player imports), so nothing of the game travels
    // and neither the container nor prod.keys is asked for
    let omitted_full = match (&magic, &req.romfs) {
        (b"DMROMFS2", Romfs::Full(full)) if !req.include_romfs => {
            Some(full_image_meta(full)?.len())
        }
        _ => None,
    };
    if !req.include_romfs && (&magic == b"DMROMFS1" || omitted_full.is_some()) {
        let omitted = omitted_full.unwrap_or(img_md.len());
        sizes.romfs = 0;
        sizes.romfs_omitted = omitted;
        romfs_kv.push(("romfs".into(), "absent".into()));
        romfs_kv.push(("romfs_omitted_bytes".into(), omitted.to_string()));
        warnings.push("export sans RomFS.img : les fichiers du jeu ne sont pas dans l'IPA ; importe RomFS.img dans l'app exportée avec son bouton d'import avant de jouer".into());
    } else {
        let effective_romfs = if req.include_romfs {
            &req.romfs
        } else {
            &Romfs::Reference
        };
        match (&magic, effective_romfs) {
            (b"DMROMFS1", _) => {
                sizes.romfs = img_md.len();
                romfs_kv.push(("romfs".into(), "full".into()));
                add_file(&mut entries, format!("{g}extract/RomFS.img"), img, &img_md);
            }
            (b"DMROMFS2", Romfs::Full(full)) => {
                let fm = full_image_meta(full)?;
                sizes.romfs = fm.len();
                romfs_kv.push(("romfs".into(), "full".into()));
                add_file(
                    &mut entries,
                    format!("{g}extract/RomFS.img"),
                    full.clone(),
                    &fm,
                );
            }
            (b"DMROMFS2", Romfs::Reference) => {
                let sidecar = need(
                    docs.join("extract").join("RomFS.img.src"),
                    "le descripteur DirectArchive (RomFS.img.src)",
                )?;
                let (piece, total_len, idx_off) = pack_sparse_dmromfs2(&img, img_md.len())?;
                sizes.romfs = piece.len() as u64;
                romfs_kv.push(("romfs".into(), "reference".into()));
                romfs_kv.push(("romfs_len".into(), total_len.to_string()));
                romfs_kv.push(("romfs_index_off".into(), idx_off.to_string()));
                let smd = fs::metadata(&sidecar).map_err(io_err("RomFS.img.src"))?;
                sizes.romfs += smd.len();
                add_bytes(&mut entries, format!("{g}extract/RomFS.img.sparse"), piece);
                add_file(
                    &mut entries,
                    format!("{g}extract/RomFS.img.src"),
                    sidecar,
                    &smd,
                );
                if !req.containers.is_empty() {
                    warnings.push(format!(
                        "le jeu n'est pas dans l'IPA : importe {}{} dans l'app exportée avec ses boutons d'import",
                        req.containers.join(", "),
                        if req.containers.iter().any(|c| !c.to_ascii_lowercase().ends_with(".nup")) { " (et prod.keys)" } else { "" }
                    ));
                } else {
                    warnings.push("le jeu n'est pas dans l'IPA : importe son conteneur (et prod.keys pour un .nsp/.xci) dans l'app exportée avec ses boutons d'import".into());
                }
            }
            _ => {
                return Err(Error::Unsupported(
                    "extract/RomFS.img n'est ni DMROMFS1 ni DMROMFS2".into(),
                ));
            }
        }
    }

    // -- icons
    for (n, b) in &req.icons {
        let n = safe_name(n, "icon.png").replace(' ', "");
        sizes.app += b.len() as u64;
        add_bytes(&mut entries, format!("{prefix}{n}"), b.clone());
    }

    // -- the manifest
    let mut manifest = String::new();
    let mut kv = |k: &str, v: &str| {
        let clean: String = v
            .chars()
            .map(|c| {
                if matches!(c, '\t' | '\n' | '\r') {
                    ' '
                } else {
                    c
                }
            })
            .collect();
        manifest.push_str(&format!("{k}\t{clean}\n"));
    };
    kv("format", "1");
    kv("title_id", tid);
    kv("name", &display);
    kv("bundle_id", &bundle_id);
    kv("exported", &iso_now());
    kv("app_build", &text_kv(&stamp, "app_build"));
    kv("framework_id", &text_kv(&stamp, "framework_id"));
    kv("game", &text_kv(&stamp, "game"));
    kv("shader_pack", &pack_rel);
    if req.include_shaders {
        kv("shaders", "present");
    } else {
        // the player reads these rows to tell the person what is missing and how much (`ExportedGame.shadersAbsent`)
        kv("shaders", "absent");
        kv("shaders_omitted_bytes", &sizes.shaders_omitted.to_string());
        if let Some(n) = shader_rows {
            kv("shader_map_rows", &n.to_string());
        }
    }
    kv("shader_chain", &shader_chain);
    // Réglages › Expérimental › « Shaders OpenGL gardés d'une session à l'autre » of the app: the player turns it on at its first launch (`ExportedGame.installIfNeeded`)
    if app_setting_on(&docs.join("gameapp.settings.tsv"), "shader_gl_capture") {
        kv("gl_capture", "on");
    }
    // Réglages › Build › « Préparation des pipelines » (`pipeline_prepare_mode`): carried into the exported app
    if let Some(prep) =
        app_setting_value(&docs.join("gameapp.settings.tsv"), "pipeline_prepare_mode")
        && matches!(prep.as_str(), "none" | "base" | "all")
    {
        kv("pipeline_prepare", &prep);
    }
    kv(
        "app_version",
        src_info
            .get("CFBundleShortVersionString")
            .and_then(Value::as_str)
            .unwrap_or(""),
    );
    match req.host_sha.filter(|h| !h.is_empty()) {
        Some(sha) => {
            kv("host", "ota");
            kv("host_sha", sha);
            kv("host_label", req.host_label.unwrap_or(""));
        }
        None => kv("host", "bundled"),
    }
    let is_reference = romfs_kv
        .iter()
        .any(|(k, v)| k == "romfs" && v == "reference");
    for (k, v) in &romfs_kv {
        kv(k, v);
    }
    if !aoc_sparse.is_empty() {
        kv("aoc_sparse", &aoc_sparse.join(";"));
    }
    if !req.containers.is_empty() && (is_reference || !aoc_sparse.is_empty()) {
        kv("containers", &container_list(&req.containers));
    }
    add_bytes(
        &mut entries,
        format!("{g}manifest.tsv"),
        manifest.into_bytes(),
    );

    // -- the Info.plist, last: it needs to know whether icons came
    let info =
        player_info_plist(&src_info, &bundle_id, &display, tid, !req.icons.is_empty()).to_xml();
    entries.push(Entry {
        name: format!("{prefix}Info.plist"),
        mode: 0o100644,
        mtime: now,
        src: Src::Bytes(info.clone()),
        size: info.len() as u64,
    });
    sizes.app += info.len() as u64;

    sizes.files = entries.len();
    sizes.total = entries.iter().map(|e| e.size).sum();
    let ipa = unique_ipa_path(req.out_dir, &name, tid);
    Ok(Plan {
        entries,
        app_dir,
        bundle_id,
        display_name: display,
        sizes,
        warnings,
        shaders_partial,
        translates,
        system_bytes,
        ipa,
        app_prefix: prefix,
        info_plist: info,
        entitlements,
        main_exe,
    })
}

// ---- export ---------------------------------------------------------------------------------------------------------

struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

trait ModeExt {
    fn permissions_mode(&self) -> u32;
}
impl ModeExt for fs::Metadata {
    fn permissions_mode(&self) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        self.permissions().mode()
    }
}

type SignedOutputs = (
    Vec<(usize, PathBuf, String, String)>,
    Option<Vec<u8>>,
    Vec<(String, Vec<u8>)>,
);

/// Signs every Mach-O of the plan on a copy in `scratch`; returns the staged path per entry index.
fn sign_all(
    plan: &Plan,
    signing: &Signing<'_>,
    scratch: &Path,
    progress: &mut dyn FnMut(Progress<'_>),
    cancelled: &dyn Fn() -> bool,
) -> Result<SignedOutputs> {
    let machos: Vec<usize> = plan
        .entries
        .iter()
        .enumerate()
        .filter(|(_, e)| matches!(e.src, Src::Macho { .. }))
        .map(|(i, _)| i)
        .collect();
    let total = machos.len() as u64;
    let mut out = Vec::new();
    let mut seal_file: Option<Vec<u8>> = None;
    let mut extra_seals: Vec<(String, Vec<u8>)> = Vec::new();
    // the main executable last: its signature binds the seal, which hashes the others as signed
    let mut order: Vec<usize> = machos
        .iter()
        .copied()
        .filter(|&i| plan.entries[i].name != plan.main_exe)
        .collect();
    order.extend(
        machos
            .iter()
            .copied()
            .filter(|&i| plan.entries[i].name == plan.main_exe),
    );
    // the staged copies come first: the seal of the app hashes the signed ones
    let mut staged: Vec<(usize, PathBuf, PathBuf)> = Vec::new(); // (entry, staged exe, its stage dir)
    for &i in &order {
        let e = &plan.entries[i];
        let Src::Macho {
            orig, role, thin, ..
        } = &e.src
        else {
            unreachable!()
        };
        let dir_name = match role {
            Role::Main => format!("m{i}.app"),
            Role::Framework(_) => format!("m{i}.framework"),
            Role::Loose => format!("m{i}"),
        };
        let dir = scratch.join(dir_name);
        fs::create_dir_all(&dir).map_err(io_err("scratch"))?;
        let file_name = Path::new(&e.name)
            .file_name()
            .map(|n| n.to_os_string())
            .unwrap_or_default();
        let dst = dir.join(&file_name);
        let what = format!("copie de {} pour la signature", orig.display());
        match thin {
            None => {
                fs::copy(orig, &dst).map_err(io_err(what))?;
            }
            Some((off, len)) => {
                // the arm64 slice of a universal binary, as a thin file
                use std::io::{Read, Seek, SeekFrom};
                let mut src = File::open(orig).map_err(io_err(what.clone()))?;
                src.seek(SeekFrom::Start(*off))
                    .map_err(io_err(what.clone()))?;
                let mut out = File::create(&dst).map_err(io_err(what.clone()))?;
                io::copy(&mut src.take(*len), &mut out).map_err(io_err(what))?;
            }
        }
        if *role == Role::Main {
            // iBuilderNX running inside LiveContainer: its executable was turned into a dylib on install, undo that or iOS
            // refuses to open the player (« doit être mis à jour »)
            macho::undo_live_container_patch(&dst).map_err(|er| Error::Sign {
                file: e.name.clone(),
                why: format!(
                    "exécutable modifié par LiveContainer, impossible de le rétablir : {er}"
                ),
            })?;
        }
        staged.push((i, dst, dir));
    }
    // nothing hashes the main executable's staged copy until it is signed; the others are signed first
    let mut seal_cache: Option<Vec<u8>> = None;
    let signed_paths: std::collections::HashMap<usize, PathBuf> =
        staged.iter().map(|(i, p, _)| (*i, p.clone())).collect();
    for (done, (i, path, dir)) in staged.iter().enumerate() {
        if cancelled() {
            return Err(Error::Cancelled);
        }
        let e = &plan.entries[*i];
        let Src::Macho { role, .. } = &e.src else {
            unreachable!()
        };
        let (ident, mode) = sign_one(
            plan,
            signing,
            e,
            role,
            path,
            dir,
            &mut seal_cache,
            &mut extra_seals,
            &signed_paths,
            cancelled,
        )?;
        if *role == Role::Main {
            seal_file = seal_cache.clone();
        }
        out.push((*i, path.clone(), ident, mode));
        progress(Progress {
            phase: "signature",
            done: (done + 1) as u64,
            total,
        });
    }
    Ok((out, seal_file, extra_seals))
}

fn link_or_copy(src: &Path, dst: &Path) -> io::Result<()> {
    if let Some(p) = dst.parent() {
        fs::create_dir_all(p)?;
    }
    if dst.exists() {
        let _ = fs::remove_file(dst);
    }
    if fs::hard_link(src, dst).is_ok() {
        return Ok(());
    }
    fs::copy(src, dst).map(|_| ())
}

fn stage_plan_entry(
    dst: &Path,
    idx: usize,
    e: &Entry,
    staged: &std::collections::HashMap<usize, PathBuf>,
) -> Result<()> {
    if let Some(p) = dst.parent() {
        fs::create_dir_all(p).map_err(io_err("préparation du bundle pour signature"))?;
    }
    match &e.src {
        Src::Bytes(b) => fs::write(dst, b).map_err(io_err("écriture du bundle pour signature"))?,
        Src::File(p) => link_or_copy(p, dst).map_err(io_err("copie du bundle pour signature"))?,
        Src::Link(target) => {
            if dst.symlink_metadata().is_ok() {
                let _ = fs::remove_file(dst);
            }
            #[cfg(unix)]
            std::os::unix::fs::symlink(target, dst)
                .map_err(io_err("lien symbolique du bundle pour signature"))?;
            #[cfg(not(unix))]
            fs::write(dst, target.as_bytes())
                .map_err(io_err("lien symbolique du bundle pour signature"))?;
        }
        Src::Macho { .. } => {
            if let Some(p) = staged.get(&idx) {
                link_or_copy(p, dst).map_err(io_err("binaire signé pour signature"))?;
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn sign_one(
    plan: &Plan,
    signing: &Signing<'_>,
    e: &Entry,
    role: &Role,
    path: &Path,
    dir: &Path,
    seal_cache: &mut Option<Vec<u8>>,
    extra_seals: &mut Vec<(String, Vec<u8>)>,
    staged: &std::collections::HashMap<usize, PathBuf>,
    cancelled: &dyn Fn() -> bool,
) -> Result<(String, String)> {
    let ident: Option<String> = match role {
        Role::Main => Some(plan.bundle_id.clone()),
        Role::Framework(id) => Some(id.clone()),
        // a loose dylib: the bundle id and its name (its own install name can be the path it was built at)
        Role::Loose => Path::new(&e.name)
            .file_stem()
            .map(|n| format!("{}.{}", plan.bundle_id, n.to_string_lossy())),
    };
    let fail = |why: String| Error::Sign {
        file: e.name.clone(),
        why,
    };
    match signing {
        Signing::Adhoc => {
            let opts = ibuilder_sign::SignOptions {
                shrink_linkedit: true,
            };
            let mut bind = ibuilder_sign::Binding::default();
            let resources;
            if *role == Role::Main {
                bind.main_binary = true;
                bind.entitlements = if plan.entitlements.is_empty() {
                    None
                } else {
                    Some(&plan.entitlements)
                };
                bind.info_plist = Some(&plan.info_plist);
                resources = build_seal(plan, staged, extra_seals, cancelled)?;
                bind.code_resources = Some(&resources);
                *seal_cache = Some(resources.clone());
                let info = ibuilder_sign::sign_file_bound(path, ident.as_deref(), &opts, &bind)
                    .map_err(|er| fail(er.to_string()))?;
                return Ok((
                    info.identifier,
                    "adhoc(ibuilder-sign, no certificate)".into(),
                ));
            }
            let info = ibuilder_sign::sign_file_bound(path, ident.as_deref(), &opts, &bind)
                .map_err(|er| fail(er.to_string()))?;
            Ok((
                info.identifier,
                "adhoc(ibuilder-sign, no certificate)".into(),
            ))
        }
        Signing::Identity(signer) => {
            let target = SignTarget {
                framework: Some(dir),
                executable: path,
                identifier: ident.as_deref(),
            };
            let sign = || {
                signer.sign(&target).map_err(|er| {
                    if cancelled() {
                        Error::Cancelled
                    } else {
                        fail(er.to_string())
                    }
                })
            };
            if *role == Role::Main {
                // Stage every bundle entry (via hard links for large files) so identity signers (codesign / zsign) generate and bind the bundle's CodeResources in a single pass, without hashing the multi-GB bundle twice.
                for (idx, entry) in plan.entries.iter().enumerate() {
                    if cancelled() {
                        return Err(Error::Cancelled);
                    }
                    let Some(rel) = entry.name.strip_prefix(&plan.app_prefix) else {
                        continue;
                    };
                    if entry.name == plan.main_exe || rel.starts_with("_CodeSignature/") {
                        continue;
                    }
                    stage_plan_entry(&dir.join(rel), idx, entry, staged)?;
                }
                for (seal_name, seal_bytes) in extra_seals.iter() {
                    if cancelled() {
                        return Err(Error::Cancelled);
                    }
                    if let Some(rel) = seal_name.strip_prefix(&plan.app_prefix) {
                        let dst = dir.join(rel);
                        if let Some(p) = dst.parent() {
                            fs::create_dir_all(p).map_err(io_err("sceau de framework"))?;
                        }
                        fs::write(&dst, seal_bytes).map_err(io_err("sceau de framework"))?;
                    }
                }
                if cancelled() {
                    return Err(Error::Cancelled);
                }
                let rep = sign()?;
                // The signer must have written _CodeSignature/CodeResources over the staged bundle and bound it into the main executable's signature; never synthesize a post-hoc seal the signature does not cover.
                let seal_path = dir.join("_CodeSignature").join("CodeResources");
                let final_seal = match fs::read(&seal_path) {
                    Ok(bytes) if !bytes.is_empty() => bytes,
                    _ => {
                        return Err(fail(
                            "le signeur n'a pas écrit de sceau _CodeSignature/CodeResources".into(),
                        ));
                    }
                };
                *seal_cache = Some(final_seal);
                return Ok((rep.identifier, rep.mode));
            } else if let Role::Framework(_) = role {
                // Stage the framework's exact plan entries (notably the rewritten Info.plist bytes from plan()) into dir so the framework signature binds the exact plist shipped in the IPA.
                let fw_prefix = e
                    .name
                    .rsplit_once('/')
                    .map(|(p, _)| format!("{p}/"))
                    .unwrap_or_default();
                let mut wrote_plist = false;
                for (idx, entry) in plan.entries.iter().enumerate() {
                    if entry.name == e.name || !entry.name.starts_with(&fw_prefix) {
                        continue;
                    }
                    let rel = &entry.name[fw_prefix.len()..];
                    if rel.is_empty() || rel.starts_with("_CodeSignature/") {
                        continue;
                    }
                    if rel == "Info.plist" {
                        wrote_plist = true;
                    }
                    stage_plan_entry(&dir.join(rel), idx, entry, staged)?;
                }
                if !wrote_plist {
                    let src_dir = match &e.src {
                        Src::Macho { orig, .. } => orig.parent().map(Path::to_path_buf),
                        _ => None,
                    };
                    if let Some(p) = src_dir
                        .map(|d| d.join("Info.plist"))
                        .filter(|p| p.is_file())
                    {
                        fs::copy(p, dir.join("Info.plist"))
                            .map_err(io_err("Info.plist du framework"))?;
                    }
                }
                let rep = sign()?;
                if !fw_prefix.is_empty()
                    && let Ok(b) = fs::read(dir.join("_CodeSignature").join("CodeResources"))
                {
                    extra_seals.push((format!("{fw_prefix}_CodeSignature/CodeResources"), b));
                }
                return Ok((rep.identifier, rep.mode));
            }
            let rep = sign()?;
            Ok((rep.identifier, rep.mode))
        }
    }
}

/// What one archived entry's copy came to: a copy stopped by « Annuler » (`ZipWriter::with_cancel` returns `ErrorKind::Interrupted`) is the cancel; any
/// other error is the write's own, named, even when « Annuler » was pressed in the same instant (a full disk stays a full disk).
fn copy_outcome<T>(res: io::Result<T>, cancelled: &dyn Fn() -> bool, name: &str) -> Result<T> {
    match res {
        Err(e) if e.kind() == io::ErrorKind::Interrupted && cancelled() => Err(Error::Cancelled),
        r => r.map_err(io_err(format!("écriture de {name}"))),
    }
}

fn build_seal(
    plan: &Plan,
    staged: &std::collections::HashMap<usize, PathBuf>,
    extra_seals: &[(String, Vec<u8>)],
    cancelled: &dyn Fn() -> bool,
) -> Result<Vec<u8>> {
    let mut files: Vec<seal::Sealed<'_>> = Vec::new();
    for (i, e) in plan.entries.iter().enumerate() {
        let Some(rel) = e.name.strip_prefix(&plan.app_prefix) else {
            continue;
        };
        if e.name == plan.main_exe || rel.starts_with("_CodeSignature/") {
            continue;
        }
        let content = match &e.src {
            Src::File(p) => seal::SealSource::File(p),
            Src::Bytes(b) => seal::SealSource::Bytes(b),
            Src::Link(t) => seal::SealSource::Symlink(t.clone()),
            Src::Macho { .. } => match staged.get(&i) {
                Some(p) => seal::SealSource::File(p),
                None => continue,
            },
        };
        files.push(seal::Sealed {
            path: rel.to_string(),
            content,
        });
    }
    for (seal_name, seal_bytes) in extra_seals {
        if let Some(rel) = seal_name.strip_prefix(&plan.app_prefix)
            && !rel.starts_with("_CodeSignature/")
        {
            files.push(seal::Sealed {
                path: rel.to_string(),
                content: seal::SealSource::Bytes(seal_bytes),
            });
        }
    }
    // the seal hashes the game's data too (gigabytes): « Annuler » stops it, not only the steps around it
    seal::code_resources_until(files, &[], cancelled).map_err(|e| {
        if e.kind() == io::ErrorKind::Interrupted && cancelled() {
            Error::Cancelled
        } else {
            io_err("sceau des ressources")(e)
        }
    })
}

/// Exports the app: the `.ipa` (and its report). Every byte of every file is read from where it is NOW and hashed as it is written; an earlier `.ipa` is never trusted for a file's bytes
/// (an incremental re-export that copied a large stored entry of the previous archive by name, size and modification time served stale bytes for a file changed in place, with the old CRC).
pub fn export(
    req: &Request<'_>,
    signing: &Signing<'_>,
    progress: &mut dyn FnMut(Progress<'_>),
    cancelled: &dyn Fn() -> bool,
) -> Result<Report> {
    let mut plan = plan(req)?;
    fs::create_dir_all(req.out_dir)
        .map_err(io_err(format!("création de {}", req.out_dir.display())))?;
    if let Some(free) = req.free_bytes {
        let need = plan.bytes_needed() + (64 << 20);
        if free < need {
            return Err(Error::Space { need, free });
        }
    }
    static EXPORT_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = EXPORT_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let scratch = Scratch(
        req.out_dir
            .join(format!(".export-{}-{}", std::process::id(), seq)),
    );
    let _ = fs::remove_dir_all(&scratch.0);
    fs::create_dir_all(&scratch.0).map_err(io_err("scratch"))?;

    // what signs it, said in the manifest (the app's "Apps exportées" reads it back)
    {
        let mode = match signing {
            Signing::Adhoc => "adhoc",
            Signing::Identity(_) => "identity",
        };
        let name = format!("{}{FOLDER}/manifest.tsv", plan.app_prefix);
        if let Some(e) = plan.entries.iter_mut().find(|e| e.name == name)
            && let Src::Bytes(b) = &mut e.src
        {
            b.extend_from_slice(format!("signing\t{mode}\n").as_bytes());
            e.size = b.len() as u64;
        }
    }
    let (signed, seal_file, extra_seals) =
        sign_all(&plan, signing, &scratch.0, progress, cancelled)?;
    let mut signed_report = Vec::new();
    for (i, staged_path, ident, mode) in &signed {
        let md = fs::metadata(staged_path).map_err(io_err("binaire signé"))?;
        let e = &mut plan.entries[*i];
        e.size = md.len();
        signed_report.push((e.name.clone(), ident.clone(), mode.clone()));
    }
    let staged_by_entry: std::collections::HashMap<usize, PathBuf> =
        signed.iter().map(|(i, p, _, _)| (*i, p.clone())).collect();

    for (seal_name, seal_bytes) in extra_seals {
        plan.entries.push(Entry {
            name: seal_name,
            mode: 0o100644,
            mtime: now_unix(),
            size: seal_bytes.len() as u64,
            src: Src::Bytes(seal_bytes),
        });
    }

    // the resource seal travels with the bundle (it is what the main executable's signature binds)
    if let Some(seal_bytes) = seal_file {
        plan.entries.push(Entry {
            name: format!("{}_CodeSignature/CodeResources", plan.app_prefix),
            mode: 0o100644,
            mtime: now_unix(),
            size: seal_bytes.len() as u64,
            src: Src::Bytes(seal_bytes),
        });
    }

    let total: u64 = plan.entries.iter().map(|e| e.size).sum();
    let part = PathBuf::from(format!("{}.part", plan.ipa.display()));
    let file = File::create(&part).map_err(io_err(format!("création de {}", part.display())))?;
    let result = (|| -> Result<u64> {
        let mut z =
            zip::ZipWriter::new(BufWriter::with_capacity(1 << 20, file)).with_cancel(cancelled);
        let mut dirs: BTreeSet<String> = BTreeSet::new();
        let mut done = 0u64;
        let now = now_unix();
        // Payload/ and the .app folder first, then every folder as it is first needed
        let mut ensure_dirs =
            |z: &mut zip::ZipWriter<'_, BufWriter<File>>, name: &str| -> io::Result<()> {
                let mut acc = String::new();
                let parts: Vec<&str> = name.split('/').collect();
                for p in &parts[..parts.len().saturating_sub(1)] {
                    acc.push_str(p);
                    acc.push('/');
                    if dirs.insert(acc.clone()) {
                        z.add(&acc, 0o040755, now, zip::Content::Dir, &mut |_| {})?;
                    }
                }
                Ok(())
            };
        let mut idx = 0usize;
        // Info.plist first inside the app (an importer that sniffs the archive finds it early)
        let mut order: Vec<usize> = (0..plan.entries.len()).collect();
        order.sort_by_key(|&i| {
            (
                plan.entries[i].name != format!("{}Info.plist", plan.app_prefix),
                i,
            )
        });
        for i in order {
            if cancelled() {
                return Err(Error::Cancelled);
            }
            let e = &plan.entries[i];
            ensure_dirs(&mut z, &e.name).map_err(io_err("écriture de l'IPA"))?;
            let mut tick = |n: u64| {
                done += n;
                progress(Progress {
                    phase: "archive",
                    done,
                    total,
                });
            };
            let res = match &e.src {
                Src::Bytes(b) => {
                    let r = z.add(
                        &e.name,
                        e.mode,
                        e.mtime,
                        zip::Content::Bytes(b),
                        &mut |_| {},
                    );
                    tick(b.len() as u64);
                    r
                }
                Src::Link(t) => z.add(
                    &e.name,
                    e.mode,
                    e.mtime,
                    zip::Content::Bytes(t.as_bytes()),
                    &mut |_| {},
                ),
                Src::File(p) => {
                    let mut f = File::open(p)?;
                    let len = f.metadata()?.len();
                    z.add_seekable(
                        &e.name,
                        e.mode,
                        e.mtime,
                        zip::Content::File {
                            reader: &mut f,
                            len,
                        },
                        &mut tick,
                    )
                }
                Src::Macho { .. } => {
                    let p = staged_by_entry.get(&i).expect("every Mach-O was staged");
                    let mut f = File::open(p)?;
                    let len = f.metadata()?.len();
                    z.add_seekable(
                        &e.name,
                        e.mode,
                        e.mtime,
                        zip::Content::File {
                            reader: &mut f,
                            len,
                        },
                        &mut tick,
                    )
                }
            };
            copy_outcome(res, cancelled, &e.name)?;
            idx += 1;
        }
        let _ = idx;
        let mut w = z.finish().map_err(io_err("fin de l'IPA"))?;
        w.flush().map_err(io_err("fin de l'IPA"))?;
        let f = w
            .into_inner()
            .map_err(|e| Error::Io("fin de l'IPA".into(), e.into_error()))?;
        f.sync_all().ok();
        Ok(fs::metadata(&part).map(|m| m.len()).unwrap_or(0))
    })();
    match result {
        Ok(size) => {
            // `rename` replaces an earlier `.ipa` atomically (no remove first: a failure then left neither); a failed rename takes the `.part` with it
            if let Err(e) = fs::rename(&part, &plan.ipa) {
                let _ = fs::remove_file(&part);
                return Err(Error::Io("renommage de l'IPA".into(), e));
            }
            Ok(Report {
                ipa: plan.ipa.clone(),
                size,
                bundle_id: plan.bundle_id.clone(),
                app_dir: plan.app_dir.clone(),
                entries: plan.entries.len(),
                sizes: plan.sizes.clone(),
                signed: signed_report,
                warnings: plan.warnings.clone(),
            })
        }
        Err(e) => {
            let _ = fs::remove_file(&part);
            Err(e)
        }
    }
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Error::Io("entrée/sortie".into(), e)
    }
}

fn is_dmromfs2(path: &Path) -> Result<bool> {
    use std::io::Read;
    let mut magic = [0u8; 8];
    File::open(path)
        .and_then(|mut f| f.read_exact(&mut magic))
        .map_err(io_err(path.display().to_string()))?;
    Ok(&magic == b"DMROMFS2")
}

fn pack_sparse_dmromfs2(img: &Path, img_len: u64) -> Result<(Vec<u8>, u64, u64)> {
    use std::io::{Read, Seek, SeekFrom};
    let name = img
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "RomFS.img".into());
    let mut head = [0u8; 32];
    File::open(img)
        .and_then(|mut f| f.read_exact(&mut head))
        .map_err(io_err(&name))?;
    let idx_off = u64::from_le_bytes(head[8..16].try_into().unwrap());
    let idx_len = u64::from_le_bytes(head[16..24].try_into().unwrap());
    if idx_off.checked_add(idx_len) != Some(img_len) || idx_len > 1 << 30 {
        return Err(Error::Unsupported(format!(
            "l'index de {name} ({idx_off}+{idx_len}) ne finit pas à la fin du fichier ({img_len} octets) : image coupée"
        )));
    }
    let mut piece = head.to_vec();
    let mut f = File::open(img).map_err(io_err(&name))?;
    f.seek(SeekFrom::Start(idx_off)).map_err(io_err(&name))?;
    f.take(idx_len)
        .read_to_end(&mut piece)
        .map_err(io_err(&name))?;
    Ok((piece, img_len, idx_off))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// « Shaders OpenGL gardés d'une session à l'autre » of the app travels in the manifest only when it is on
    #[test]
    fn the_gl_capture_setting_is_read_from_the_app_settings() {
        let d = std::env::temp_dir().join(format!("export-glcap-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        let p = d.join("gameapp.settings.tsv");
        assert!(!app_setting_on(&p, "shader_gl_capture"), "no file");
        fs::write(&p, "shader_carve\t1\nshader_gl_capture\t0\n").unwrap();
        assert!(!app_setting_on(&p, "shader_gl_capture"));
        fs::write(&p, "shader_gl_capture\t1 # note\n").unwrap();
        assert!(app_setting_on(&p, "shader_gl_capture"));
        assert!(!app_setting_on(&p, "shader_gl"), "the whole key");
        let _ = fs::remove_dir_all(&d);
    }

    /// A real write error that coincides with « Annuler » is still reported as itself, not as a cancel; only the copy's own stop is one.
    #[test]
    fn a_write_error_is_not_turned_into_a_cancel() {
        let full = || Err::<(), _>(io::Error::from_raw_os_error(28)); // ENOSPC
        let e = copy_outcome(full(), &|| true, "a.img").unwrap_err();
        assert!(matches!(e, Error::Io(..)), "{e}");
        assert!(e.to_string().contains("a.img"), "{e}");
        let stopped = || Err::<(), _>(seal::cancelled_error());
        assert!(matches!(
            copy_outcome(stopped(), &|| true, "a.img"),
            Err(Error::Cancelled)
        ));
        // an Interrupted that no « Annuler » asked for stays an error of the write
        assert!(matches!(
            copy_outcome(stopped(), &|| false, "a.img"),
            Err(Error::Io(..))
        ));
        assert!(copy_outcome(Ok(()), &|| true, "a.img").is_ok());
    }

    #[test]
    fn safe_names() {
        assert_eq!(
            safe_name("Grizzy and the Lemmings - Crazy Party", "x"),
            "Grizzy and the Lemmings - Crazy Party"
        );
        assert_eq!(safe_name("a/b:c*d?", "x"), "a b c d");
        assert_eq!(
            safe_name("Astérix & Obélix - Mission Babylone", "x"),
            "Astérix Obélix - Mission Babylone"
        );
        assert_eq!(safe_name("A & B #1 100%", "x"), "A B 1 100");
        assert_eq!(
            safe_display_name("Astérix & Obélix - Mission Babylone", "0100"),
            "Astérix Obélix - Mission Babylone"
        );
        assert_eq!(safe_display_name("A <B> & C #1%", "0100"), "A B C 1");
        assert_eq!(safe_display_name("  &<>  ", "0100"), "0100");
        assert_eq!(safe_name("..", "0100"), "0100");
        assert_eq!(safe_name("   ", "0100"), "0100");
        assert!(safe_name(&"é".repeat(200), "x").chars().count() <= 60);
    }

    #[test]
    fn entitlements_are_reduced_to_the_memory_ones() {
        let src = br#"<?xml version="1.0"?><plist version="1.0"><dict>
<key>application-identifier</key><string>TEAM.dev.x</string>
<key>com.apple.developer.kernel.increased-memory-limit</key><true/>
<key>get-task-allow</key><true/></dict></plist>"#;
        let out = filtered_entitlements(Some(src.to_vec()), None);
        let v = Value::parse(&out).unwrap();
        assert_eq!(
            v.get("com.apple.developer.kernel.increased-memory-limit"),
            Some(&Value::Bool(true))
        );
        assert!(v.get("application-identifier").is_none());
        assert!(v.get("get-task-allow").is_none());
        // no entitlements at all: the engine's one
        let d = Value::parse(&filtered_entitlements(None, None)).unwrap();
        assert_eq!(d.get(KEPT_ENTITLEMENTS[0]), Some(&Value::Bool(true)));
        // custom mask = 0 yields empty entitlements
        assert!(filtered_entitlements(Some(src.to_vec()), Some(0)).is_empty());
        // custom mask selects exact bits
        let custom = Value::parse(&filtered_entitlements(
            None,
            Some(ENT_INCREASED_MEMORY | ENT_EXTENDED_VA),
        ))
        .unwrap();
        assert_eq!(custom.get(KEPT_ENTITLEMENTS[0]), Some(&Value::Bool(true)));
        assert_eq!(custom.get(KEPT_ENTITLEMENTS[1]), Some(&Value::Bool(true)));
        assert!(custom.get(KEPT_ENTITLEMENTS[2]).is_none());
        let all = Value::parse(&filtered_entitlements(
            None,
            Some(ENT_INCREASED_MEMORY | ENT_EXTENDED_VA | ENT_DEBUG_MEMORY),
        ))
        .unwrap();
        assert_eq!(all.get(KEPT_ENTITLEMENTS[2]), Some(&Value::Bool(true)));
    }

    #[test]
    fn stamp_comparison() {
        assert_eq!(
            text_kv("app_build=1\nframework_id=ab\ngame=g\n", "framework_id"),
            "ab"
        );
        assert_eq!(text_kv("app_build=1\n", "framework_id"), "");
    }

    #[test]
    fn game_file_exported_excludes_save_device() {
        let dir = std::env::temp_dir().join(format!("ibuilder-export-g115-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let f = dir.join("dummy");
        fs::write(&f, b"x").unwrap();
        let md = fs::symlink_metadata(&f).unwrap();
        assert!(!game_file_exported("save_device/main.sav", &md));
        assert!(!game_file_exported("save/slot0", &md));
        assert!(!game_file_exported(".save_sync_state", &md));
        assert!(!game_file_exported(".save_sync_tmp/cloud.zip", &md));
        assert!(!game_file_exported("captures/shot01.png", &md));
        assert!(!game_file_exported("sessions.json", &md));
        assert!(!game_file_exported("save.size", &md));
        assert!(!game_file_exported("save_device.size", &md));
        assert!(!game_file_exported("save_user2/slot0", &md));
        assert!(!game_file_exported("save_user8.size", &md));
        assert!(!game_file_exported("save.users", &md));
        // the save as the engine writes it while the game runs
        assert!(!game_file_exported("save.work/GameData.bin", &md));
        assert!(!game_file_exported("save.lock", &md));
        // its copies: at each start of the game, and both sides of a sync
        assert!(!game_file_exported(
            "save-backups/2026-12-24 18.00.00 start/save/slot0",
            &md
        ));
        assert!(!game_file_exported(
            "save-backups/2026-12-24 18.00.00 cloud/save/slot0",
            &md
        ));
        assert!(!game_file_exported(
            "save_user2-backups/2026-12-24 18.00.00 start/save/slot0",
            &md
        ));
        assert!(game_file_exported("settings.tsv", &md));
        // the game sheet's language and HDR rows read it in the exported app
        assert!(game_file_exported("launcher.json", &md));
        // what a killed mod import leaves, and the patched modules of a build that did not finish
        assert!(!game_file_exported("mods/.import-12-0/Big/romfs/a", &md));
        assert!(!game_file_exported(
            "mods/.import-12-0.old/Big/romfs/a",
            &md
        ));
        assert!(!game_file_exported("mods-exefs/main", &md));
        assert!(game_file_exported("mods/Big/romfs/a", &md));
        assert!(game_file_exported("mods.tsv", &md));
        assert!(game_file_exported("mods-ref/main", &md));
        // what this device's Metal cache holds: the exported app has its own, empty, and would say « Shaders prêts » with nothing to offer
        assert!(!game_file_exported("prepare.tsv", &md));
        assert!(!game_file_exported("prepare.pack", &md));
        assert!(!game_file_exported("prepare.done", &md));
        assert!(!game_file_exported("prepare.start.done", &md));
        assert!(game_file_exported("mods/prepare.more/romfs/a", &md));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn player_info_plist_strips_url_schemes_and_queries() {
        let mut src = Value::dict();
        src.set(
            "CFBundleIdentifier",
            Value::String("dev.ibuilder.app".into()),
        );
        src.set(
            "CFBundleURLTypes",
            Value::Array(vec![Value::String("ibuildernx".into())]),
        );
        src.set(
            "LSApplicationQueriesSchemes",
            Value::Array(vec![Value::String("sidestore".into())]),
        );
        src.set("UIFileSharingEnabled", Value::Bool(true));
        src.set(
            "NSBonjourServices",
            Value::Array(vec![Value::String("_ibuildernx._tcp".into())]),
        );
        src.set(
            "IBNXReportEmail",
            Value::String("maintainer@example.com".into()),
        );
        let out = player_info_plist(&src, "dev.ibuildernx.game.0100", "Game", "0100", false);
        assert!(out.get("CFBundleURLTypes").is_none());
        assert!(out.get("LSApplicationQueriesSchemes").is_none());
        assert!(out.get("UIFileSharingEnabled").is_none());
        // local multiplayer stays the player's choice: the discovery's declaration travels
        assert!(out.get("NSBonjourServices").is_some());
        // the log mail of the exported game goes to the app's own report address
        assert_eq!(out.get("IBNXReportEmail"), src.get("IBNXReportEmail"));
        assert!(out.get("IBNXReportEmail").is_some());
    }

    #[test]
    fn player_info_plist_strings_rewrites_name_and_usage_descriptions() {
        let mut src = Value::dict();
        src.set("CFBundleDisplayName", Value::String("iBuilderNX".into()));
        src.set("CFBundleName", Value::String("iBuilderNX".into()));
        src.set(
            "NSLocalNetworkUsageDescription",
            Value::String("iBuilderNX accède au réseau local.".into()),
        );
        src.set(
            "NSPhotoLibraryAddUsageDescription",
            Value::String("iBuilderNX enregistre des captures.".into()),
        );
        src.set(
            "NSBluetoothAlwaysUsageDescription",
            Value::String("iBuilderNX utilise le Bluetooth.".into()),
        );
        src.set("OtherKey", Value::String("kept".into()));

        let game = "The Legend of  Zelda";
        let rewritten = player_info_plist_strings(&src.to_xml(), game).unwrap();
        let out = Value::parse(&rewritten).unwrap();
        assert_eq!(
            out.get("CFBundleDisplayName").and_then(Value::as_str),
            Some(game)
        );
        assert_eq!(
            out.get("CFBundleName").and_then(Value::as_str),
            Some("The Legend of")
        );
        assert_eq!(
            out.get("NSLocalNetworkUsageDescription")
                .and_then(Value::as_str),
            Some("The Legend of  Zelda accède au réseau local.")
        );
        assert_eq!(
            out.get("NSPhotoLibraryAddUsageDescription")
                .and_then(Value::as_str),
            Some("The Legend of  Zelda enregistre des captures.")
        );
        assert_eq!(
            out.get("NSBluetoothAlwaysUsageDescription")
                .and_then(Value::as_str),
            Some("The Legend of  Zelda utilise le Bluetooth.")
        );
        assert_eq!(out.get("OtherKey").and_then(Value::as_str), Some("kept"));

        // Root Info.plist rewrites all three usage descriptions too.
        let root_out = player_info_plist(&src, "dev.ibuildernx.game.0100", game, "0100", false);
        assert_eq!(
            root_out
                .get("NSLocalNetworkUsageDescription")
                .and_then(Value::as_str),
            Some("The Legend of  Zelda accède au réseau local.")
        );
        assert_eq!(
            root_out
                .get("NSPhotoLibraryAddUsageDescription")
                .and_then(Value::as_str),
            Some("The Legend of  Zelda enregistre des captures.")
        );
        assert_eq!(
            root_out
                .get("NSBluetoothAlwaysUsageDescription")
                .and_then(Value::as_str),
            Some("The Legend of  Zelda utilise le Bluetooth.")
        );

        // Usage description keys are not invented when absent (in either strings or root Info.plist).
        let mut minimal = Value::dict();
        minimal.set("CFBundleDisplayName", Value::String("iBuilderNX".into()));
        let minimal_out =
            Value::parse(&player_info_plist_strings(&minimal.to_xml(), "Pikmin").unwrap()).unwrap();
        assert_eq!(
            minimal_out
                .get("CFBundleDisplayName")
                .and_then(Value::as_str),
            Some("Pikmin")
        );
        assert_eq!(
            minimal_out.get("CFBundleName").and_then(Value::as_str),
            Some("Pikmin")
        );
        let minimal_root = player_info_plist(
            &minimal,
            "dev.ibuildernx.game.0100",
            "Pikmin",
            "0100",
            false,
        );
        for k in USAGE_DESCRIPTION_KEYS {
            assert!(minimal_out.get(k).is_none());
            assert!(minimal_root.get(k).is_none());
        }

        // Invalid plist returns None so the exporter keeps the original file.
        assert!(player_info_plist_strings(b"not a plist", "Pikmin").is_none());
    }

    #[test]
    fn skip_app_entry_preserves_app_icons_only_when_no_custom_icons() {
        for icon in [
            "Assets.car",
            "AppIcon60x60@2x.png",
            "AppIcon76x76@2x~ipad.png",
        ] {
            assert!(
                !skip_app_entry(icon, false, false),
                "{icon} must be kept when req.icons is empty"
            );
            assert!(
                skip_app_entry(icon, true, false),
                "{icon} must be skipped when custom icons replace it"
            );
        }
        assert!(skip_app_entry("Info.plist", false, false));
        assert!(skip_app_entry("ExportedGame/manifest.tsv", false, false));
        assert!(skip_app_entry(
            "Frameworks/RyujinxShaderBridge.framework/RyujinxShaderBridge",
            false,
            false
        ));
        assert!(!skip_app_entry(
            "Frameworks/RyujinxShaderBridge.framework/RyujinxShaderBridge",
            false,
            true
        ));
    }

    #[test]
    fn plan_preserves_app_icons_when_request_has_no_custom_icons() {
        let root =
            std::env::temp_dir().join(format!("ibuilder-export-g24-icons-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let app = root.join("App.app");
        let docs = root.join("Documents");
        let pack = docs.join("shaders/p");
        let out = root.join("out");
        fs::create_dir_all(&app).unwrap();
        fs::create_dir_all(docs.join("DmGameProbe.framework")).unwrap();
        fs::create_dir_all(docs.join("extract/flat")).unwrap();
        fs::create_dir_all(&pack).unwrap();

        let fake_macho = |filetype: u32| {
            let mut b = vec![0u8; 32];
            b[0..4].copy_from_slice(&0xFEED_FACFu32.to_le_bytes());
            b[12..16].copy_from_slice(&filetype.to_le_bytes());
            b
        };
        let mut info = Value::dict();
        info.set("CFBundleExecutable", Value::String("HyperCore".into()));
        info.set("CFBundleIconName", Value::String("AppIcon".into()));
        fs::write(app.join("Info.plist"), info.to_xml()).unwrap();
        fs::write(app.join("HyperCore"), fake_macho(2)).unwrap();
        fs::write(app.join("Assets.car"), b"car-bytes").unwrap();
        fs::write(app.join("AppIcon60x60@2x.png"), b"png-bytes").unwrap();

        fs::write(
            docs.join("DmGameProbe.framework/DmGameProbe"),
            fake_macho(6),
        )
        .unwrap();
        fs::write(docs.join("gameapp.framework"), "app_build=1\n").unwrap();
        fs::write(docs.join("profile.tsv"), "title_id\t0100DFA027504000\n").unwrap();
        fs::write(docs.join("extract/flat/main.bin"), b"m").unwrap();
        let mut romfs = b"DMROMFS1".to_vec();
        romfs.resize(32, 0);
        fs::write(docs.join("extract/RomFS.img"), &romfs).unwrap();
        fs::write(pack.join("a.bin"), b"s").unwrap();

        let mk_req = |icons| Request {
            app_bundle: &app,
            documents: &docs,
            out_dir: &out,
            title_id: "0100DFA027504000",
            game_name: "Game",
            shader_pack: &pack,
            romfs: Romfs::Reference,
            icons,
            keep_bridge: false,
            bundle_id: None,
            containers: Vec::new(),
            free_bytes: None,
            expected_framework_id: None,
            host_sha: None,
            host_label: None,
            include_shaders: true,
            include_romfs: true,
            include_system: false,
            entitlement_mask: None,
            aoc_full: Vec::new(),
        };

        let keep_plan = plan(&mk_req(Vec::new())).unwrap();
        assert!(
            keep_plan
                .entries
                .iter()
                .any(|e| e.name == "Payload/Game.app/Assets.car")
        );
        assert!(
            keep_plan
                .entries
                .iter()
                .any(|e| e.name == "Payload/Game.app/AppIcon60x60@2x.png")
        );
        let keep_plist = Value::parse(&keep_plan.info_plist).unwrap();
        assert_eq!(
            keep_plist.get("CFBundleIconName").and_then(Value::as_str),
            Some("AppIcon")
        );

        let replace_plan = plan(&mk_req(vec![(
            "GameIcon60x60@2x.png".into(),
            b"custom".to_vec(),
        )]))
        .unwrap();
        assert!(
            !replace_plan
                .entries
                .iter()
                .any(|e| e.name == "Payload/Game.app/Assets.car")
        );
        assert!(
            !replace_plan
                .entries
                .iter()
                .any(|e| e.name == "Payload/Game.app/AppIcon60x60@2x.png")
        );
        assert!(
            replace_plan
                .entries
                .iter()
                .any(|e| e.name == "Payload/Game.app/GameIcon60x60@2x.png")
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn unique_ipa_path_disambiguates_homonyms_and_replaces_same_title() {
        let root =
            std::env::temp_dir().join(format!("ibuilder-export-g2-12-3-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let tid1 = "01002D601ADBA000";
        let tid2 = "04003FB022F4E000";
        let primary = root.join("RAIDOU Remastered.ipa");
        assert_eq!(unique_ipa_path(&root, "RAIDOU Remastered", tid1), primary);

        let f = File::create(&primary).unwrap();
        let mut z = zip::ZipWriter::new(f);
        let manifest = format!("format\t1\ntitle_id\t{tid1}\n");
        z.add(
            "Payload/RAIDOU Remastered.app/ExportedGame/manifest.tsv",
            0o100644,
            0,
            zip::Content::Bytes(manifest.as_bytes()),
            &mut |_| {},
        )
        .unwrap();
        z.finish().unwrap();

        assert_eq!(
            read_ipa_title_id(&primary).as_deref(),
            Some(tid1),
            "reads title_id back from manifest"
        );
        assert_eq!(
            unique_ipa_path(&root, "RAIDOU Remastered", tid1),
            primary,
            "same title_id replaces its own IPA"
        );
        assert_eq!(
            unique_ipa_path(&root, "RAIDOU Remastered", tid2),
            root.join(format!("RAIDOU Remastered ({tid2}).ipa")),
            "different title_id gets a distinct filename"
        );
        // A directory or non-IPA at primary keeps the primary path so rename fails cleanly
        let blocker = root.join("Blocked.ipa");
        fs::create_dir_all(&blocker).unwrap();
        assert_eq!(unique_ipa_path(&root, "Blocked", tid1), blocker);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn pipeline_archive_follows_shaders_and_always_drops_stale_files() {
        let dir =
            std::env::temp_dir().join(format!("ibuilder-export-c2-24-5-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let f = dir.join("dummy");
        fs::write(&f, b"x").unwrap();
        let md = fs::symlink_metadata(&f).unwrap();

        for rel in [
            "pso_archive/a.mtl4a",
            "pso_archive/a.keys",
            "pso_archive/chain.tsv",
            "pso_archive/prebuilt.tsv",
            "pso_archive/prebuild_at.tsv",
            "pso_archive/prebuild_failed.tsv",
            "pso_archive/arch_compat.tsv",
            "pso_archive/compact-cuts",
            "pso_tail.tsv",
            "pipelines-abc.mtlarchive",
            "pipelines-abc.mtlarchive.hdr",
            "pipelines-abc.mtlarchive.fail",
            "layer-pipelines-abc.mtlarchive",
            "layer-pipelines-abc.mtlarchive.hdr",
        ] {
            assert!(
                !game_file_exported_for(rel, &md, false),
                "must exclude {rel} without shaders"
            );
            assert!(
                game_file_exported_for(rel, &md, true),
                "must keep {rel} with shaders"
            );
            assert!(
                is_pipeline_archive_file(rel),
                "must count {rel} in pipeline_archive"
            );
        }

        // Offline pso/ excluded without shaders, kept with shaders (not pipeline_archive)
        assert!(!game_file_exported_for("pso/offline.bin", &md, false));
        assert!(game_file_exported_for("pso/offline.bin", &md, true));
        assert!(!is_pipeline_archive_file("pso/offline.bin"));

        // Portable user list always kept
        assert!(game_file_exported_for("pso_user.tsv", &md, false));
        assert!(game_file_exported_for("pso_user.tsv", &md, true));
        assert!(!is_pipeline_archive_file("pso_user.tsv"));

        // Scratch/local-inode files always excluded even with shaders
        for rel in [
            "pso_archive/a.mtl4a.tmp",
            "pso_archive/compact-in-progress",
            "pso_archive/warm_keys.bin",
            "pipelines-abc.mtlarchive.tmp",
            "layer-pipelines-abc.mtlarchive.tmp",
        ] {
            assert!(
                !game_file_exported_for(rel, &md, false),
                "must always exclude {rel}"
            );
            assert!(
                !game_file_exported_for(rel, &md, true),
                "must always exclude {rel}"
            );
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stale_stamp_suggests_reassemble_only_when_safe() {
        let root =
            std::env::temp_dir().join(format!("ibuilder-export-c2-20-2-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let app = root.join("App.app");
        let docs = root.join("docs");
        let flat = docs.join("extract/flat");
        let pack = docs.join("shaders/0100");
        fs::create_dir_all(&app).unwrap();
        fs::create_dir_all(&flat).unwrap();
        fs::create_dir_all(&pack).unwrap();
        fs::write(flat.join("main"), b"m").unwrap();

        let mut hb = Value::dict();
        hb.set("app_build", Value::String("B2".into()));
        hb.set("framework_id", Value::String("FW2".into()));
        hb.set("shader_chain", Value::String("chainA".into()));
        fs::write(app.join("HyperBuild.plist"), hb.to_xml()).unwrap();

        // Matching chain + non-empty flat -> reassemble
        let same_chain = "app_build=B1\nframework_id=FW1\nshader_chain=chainA\n";
        let err = stamp_matches(same_chain, &app, None, &docs, &pack, None)
            .unwrap_err()
            .to_string();
        assert!(err.contains("Réassembler le moteur"), "{err}");

        // Different chain or missing chain -> rebuild
        let other_chain = "app_build=B1\nframework_id=FW1\nshader_chain=chainB\n";
        assert!(
            stamp_matches(other_chain, &app, None, &docs, &pack, None)
                .unwrap_err()
                .to_string()
                .contains("reconstruis-le")
        );
        let no_chain = "app_build=B1\nframework_id=FW1\n";
        assert!(
            stamp_matches(no_chain, &app, None, &docs, &pack, None)
                .unwrap_err()
                .to_string()
                .contains("reconstruis-le")
        );

        // GL/VK pack or .none marker allows reassemble even with old/missing chain
        fs::create_dir_all(pack.join("vk")).unwrap();
        fs::write(pack.join("vk/vk_shaders.tsv"), "#\n").unwrap();
        assert!(
            stamp_matches(no_chain, &app, None, &docs, &pack, None)
                .unwrap_err()
                .to_string()
                .contains("Réassembler le moteur")
        );
        fs::remove_dir_all(pack.join("vk")).unwrap();

        let mut none_marker = pack.as_os_str().to_os_string();
        none_marker.push(".none");
        fs::write(&none_marker, "1\n").unwrap();
        assert!(
            stamp_matches(no_chain, &app, None, &docs, &pack, None)
                .unwrap_err()
                .to_string()
                .contains("Réassembler le moteur")
        );
        fs::remove_file(&none_marker).unwrap();

        // Packed DMROMFS1 library (entry flag 4) with OTA host -> rebuild
        let mut img = b"DMROMFS1".to_vec();
        img.extend_from_slice(&32u64.to_le_bytes()); // ioff
        img.extend_from_slice(&24u64.to_le_bytes()); // isz
        img.extend_from_slice(&1u64.to_le_bytes()); // n
        let mut ent = [0u8; 24];
        ent[22] = 1;
        ent[23] = 4; // ENTRY_FLAG_LZ4
        img.extend_from_slice(&ent);
        fs::write(pack.join("b-chainA.img"), &img).unwrap();
        assert!(pack_holds_lz4_records(&pack));
        assert!(
            stamp_matches(same_chain, &app, None, &docs, &pack, Some("deadbeef"))
                .unwrap_err()
                .to_string()
                .contains("reconstruis-le")
        );
        assert!(
            stamp_matches(same_chain, &app, None, &docs, &pack, None)
                .unwrap_err()
                .to_string()
                .contains("Réassembler le moteur")
        );

        // Empty extract/flat -> rebuild
        fs::remove_file(flat.join("main")).unwrap();
        assert!(
            stamp_matches(same_chain, &app, None, &docs, &pack, None)
                .unwrap_err()
                .to_string()
                .contains("reconstruis-le")
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn app_setting_value_reads_pipeline_prepare_mode_from_gameapp_settings() {
        let root =
            std::env::temp_dir().join(format!("ibuilder-export-prep-mode-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let p = root.join("gameapp.settings.tsv");
        assert_eq!(app_setting_value(&p, "pipeline_prepare_mode"), None);

        fs::write(
            &p,
            "# settings\npipeline_prepare_mode\tbase\nother\t1\npipeline_prepare_mode\tall # comment\n",
        )
        .unwrap();
        assert_eq!(
            app_setting_value(&p, "pipeline_prepare_mode").as_deref(),
            Some("all"),
            "last matching row wins"
        );

        fs::write(&p, "pipeline_prepare_mode\tnone\n").unwrap();
        assert_eq!(
            app_setting_value(&p, "pipeline_prepare_mode").as_deref(),
            Some("none")
        );
        let _ = fs::remove_dir_all(&root);
    }
}
