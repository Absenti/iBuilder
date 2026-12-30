//! Stage 3 on the phone: the game's shaders become a library THIS host takes, with no Mac (docs/GAME-APP.md §8.7), and everything around it that survives a
//! kill: the resumable work folder (trap 74), the memory/thermal-gated threads (traps 71 and 76), the shared translation cache (trap 51), the "this game holds
//! no shader" marker, stale libraries (traps 33, 67) and the live shaders (trap 68). The split and the translation themselves are `ShaderBackend`.

use crate::adapters::{
    BuildRequest, LiveEntry, LiveRequest, LiveResult, ShaderBackend, ShaderTools, SplitReader,
    SplitRequest,
};
use crate::ctx::Ctx;
use crate::error::{PipelineError, Result};
use crate::gate::ShaderMemoryGate;
use crate::layout::Docs;
use crate::live::LiveQueue;
use crate::log::Log;
use crate::memory::{MemSource, SHADER_PER_JOB, mem_line, release_memory, shader_jobs_for_memory};
use crate::seedstore::BuildList;
use crate::settings::shader_pulling_wanted;
use crate::shaderpack::{
    SHADER_PACK_SUFFIX, aoc_images, cache_keep_effective, cache_limit_bytes, dlc_signature,
    prune_lru, set_cache_keep, set_tool_memo, shader_cache_folder, stale_dlc, tool_memo_wanted,
    top_up_pack,
};
use crate::stage::write_stage;
use crate::stop;
use crate::tsv::map_has_rows;
use crate::util::{
    MIB, folder_bytes, gib_text, is_dir, is_file, list_names, read_text, rmtree, utc_now_iso,
    write_atomic,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// What stage 3 leaves in its work folder when a person paused or cancelled the build (`stop`), `<pause|cancel> <time>`: the next run does not take the folder
/// for one an earlier run DIED under (which makes it read and translate on one thread, below), and goes on at full speed.
pub const STOPPED_BY_USER: &str = "stopped.by.user";
/// In the work folder of a FINISHED build whose cache is kept (`shader_cache_keep=1`): the folder holds only the split, which the next build of the same game,
/// DLC, split version and chain takes as it is. The marker makes the next run take the folder for what it is, not for one the system ended (which would run at
/// half speed and say so)
pub const KEPT_SPLIT: &str = "kept.split";
/// In the work folder of a build that was paused once its library was whole ([`mark_paused`]); `kept` in it when the folder held [`KEPT_SPLIT`], which goes back when the build goes on
const PAUSED_DONE: &str = "paused.after.library";
/// In the work folder: how many runs in a row ended under it without a person stopping them (a kill: memory, a crash, the background time running out). Removed with the folder,
/// and when a person stops the build.
pub const KILLED_RUNS: &str = "killed.runs";
/// A build takes every shader whose digest did not change from the game's previous library of this chain (`b-<chain>.img` and its `.digests`) instead of
/// translating it again. `ibuilder_shaderbuild::cache::Store` finds it as `<out_dir>/prev/` (hard links): the pack in place, or the one waiting under this name
/// in the work folder (a library that could not be installed, `keep_failed_library`).
pub const PREV_LIBRARY: &str = "prev";
/// In the work folder: the library a rebuild made, whole, while the game still has its old one beside it. It takes its place when stage 4 has made the
/// framework that goes with it ([`commit_library`]): a build stopped or killed in between leaves an old framework with its old library, and the next build
/// finds this one here. The app removes the folder when a build is cancelled.
pub const STAGED: &str = "staged";
/// The one file of [`STAGED`] when the split of a game that has a library finds no shader any more: the marker that replaces it
const STAGED_NONE: &str = "none";
/// What stage 4 may need of the drive (the flat modules, the framework twice over while it is signed). With less left, the new library takes the old one's place at once.
const STAGE_4_ROOM: i64 = 1 << 30;
/// How a build's error starts when it refused to start for lack of space (`ibuilder_shaderbuild::build`): nothing is broken, so its work is kept
pub const NO_SPACE: &str = "not enough free space:";

fn is_disk_full_text(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    lower.contains("no space left")
        || lower.contains("disk quota")
        || lower.contains("os error 28")
        || lower.contains("os error 69")
        || s.contains("StorageFull")
        || s.contains("QuotaExceeded")
}
/// What the build leaves in `<out_dir>/prev/` about the previous library (`ibuilder_shaderbuild::cache::REUSE_FILE`): `state`, `entries`, `looked`, `hits` rows
pub const PREV_REUSE: &str = "reuse.tsv";

/// The split's tables the build reads from the profile folder (and that ride with the pack, as every `.tsv` of it does). `geo_pairs.tsv`: every vertex /
/// geometry pair of a shader variation, whose mesh libraries the build composes; `mesh_pairs.tsv`: the task / mesh / pixel triples the host prebuilds mesh
/// pipeline bases for.
pub const SHADER_TABLES: [&str; 6] = [
    "shader_map.tsv",
    "shader_facts.tsv",
    "shader_pairs.tsv",
    "pso_pairs.tsv",
    "geo_pairs.tsv",
    "mesh_pairs.tsv",
];

fn hex(d: &[u8]) -> String {
    d.iter().map(|b| format!("{b:02x}")).collect()
}

/// A file's identity for "the same input as last time": its size and a hash of its first and last 4 MiB. A RomFS.img is many GB, and its modification time
/// would not do: a new extraction rewrites the same bytes. "-" when unreadable.
pub fn file_fingerprint(path: &Path) -> String {
    const FOUR: u64 = 4 * MIB;
    let go = || -> std::io::Result<String> {
        let size = fs::metadata(path)?.len();
        let mut f = fs::File::open(path)?;
        let mut h = Sha256::new();
        let mut buf = vec![0u8; FOUR as usize];
        let mut read_up_to = |f: &mut fs::File, h: &mut Sha256| -> std::io::Result<()> {
            let mut total = 0usize;
            while total < buf.len() {
                let n = f.read(&mut buf[total..])?;
                if n == 0 {
                    break;
                }
                total += n;
            }
            h.update(&buf[..total]);
            Ok(())
        };
        read_up_to(&mut f, &mut h)?;
        if size > 2 * FOUR {
            f.seek(SeekFrom::Start(size - FOUR))?;
        }
        read_up_to(&mut f, &mut h)?;
        Ok(format!("{size}:{}", &hex(&h.finalize())[..16]))
    };
    go().unwrap_or_else(|_| "-".to_string())
}

/// The `ExeFS/main` beside a sibling RomFS that is a program of its own (`program/<n>/`, a collection): the split reads that program from both.
/// `None` for a Switch 2 Edition's `romfs_programs/<n>.img`, which has none.
pub fn program_main(sibling: &Path) -> Option<PathBuf> {
    let dir = sibling.parent()?;
    let main = dir.join("ExeFS").join("main");
    (dir.parent()?.file_name()? == "program" && is_file(&main)).then_some(main)
}

/// One fingerprint of the sibling program RomFS [`discover_sibling_roms`] finds beside `romfs` (their names and [`file_fingerprint`]s), `"-"` when there is none.
///
/// A collection's programs count with their `main` too, and their form (`<n>p:`) is its own: a library split before the split read them is made again, and no other game's.
///
/// A path counts as it is under the extraction folder: an update of the app moves its container, and the same images must keep the same fingerprint.
pub fn siblings_fingerprint(romfs: &Path) -> String {
    siblings_fingerprint_from(romfs, romfs.parent())
}

/// [`siblings_fingerprint`] with the paths taken under `base`; `None`: absolute paths, the form earlier versions recorded.
fn siblings_fingerprint_from(romfs: &Path, base: Option<&Path>) -> String {
    let sibs = discover_sibling_roms(romfs);
    if sibs.is_empty() {
        return "-".into();
    }
    let mut h = Sha256::new();
    let mut programs = "";
    for p in &sibs {
        let name = base.and_then(|b| p.strip_prefix(b).ok()).unwrap_or(p);
        h.update(name.to_string_lossy().as_bytes());
        h.update(b"\0");
        h.update(file_fingerprint(p).as_bytes());
        h.update(b"\0");
        if let Some(main) = program_main(p) {
            programs = "p";
            h.update(file_fingerprint(&main).as_bytes());
            h.update(b"\0");
        }
    }
    format!("{}{programs}:{}", sibs.len(), &hex(&h.finalize())[..16])
}

/// `shader_work_signature`: what an interrupted stage 3's work folder is valid for: the game (its RomFS and main), its DLC images, the shader split and translation chain of this
/// app, and the game's profile tables. Anything else changing means the work is not reused.
pub fn shader_work_signature(
    split_version: &str,
    tid: &str,
    chain: &str,
    dlc: &[PathBuf],
    romfs: &Path,
    main_nso: &Path,
    derived: Option<&Path>,
) -> String {
    work_signature_with(
        split_version,
        tid,
        chain,
        dlc,
        romfs,
        main_nso,
        derived,
        None,
    )
}

/// [`shader_work_signature`] with `extra`, a table read as if it were in `derived` under that name.
#[allow(clippy::too_many_arguments)]
fn work_signature_with(
    split_version: &str,
    tid: &str,
    chain: &str,
    dlc: &[PathBuf],
    romfs: &Path,
    main_nso: &Path,
    derived: Option<&Path>,
    extra: Option<(String, PathBuf)>,
) -> String {
    let mut h = Sha256::new();
    let mut parts: Vec<String> = vec![
        "shader-work-1".into(),
        split_version.into(),
        tid.into(),
        chain.into(),
        dlc_signature(dlc),
        file_fingerprint(romfs),
        file_fingerprint(main_nso),
    ];
    parts.extend(dlc.iter().map(|p| file_fingerprint(p)));
    // R9-M1: the other programs' RomFS the split reads too (`--sibling-roms`); a game without any keeps the signature it had
    let siblings = siblings_fingerprint(romfs);
    if siblings != "-" {
        parts.push(format!("siblings {siblings}"));
    }
    for p in parts {
        h.update(p.as_bytes());
        h.update(b"\0");
    }
    if let Some(d) = derived.filter(|d| is_dir(d)) {
        let mut tables: Vec<(String, PathBuf)> = list_names(d)
            .into_iter()
            .map(|n| (n.clone(), d.join(n)))
            .collect();
        if let Some(t) = extra {
            tables.push(t);
            tables.sort();
        }
        for (name, path) in tables {
            if (name.ends_with(".tsv") || name == crate::seedlist::SEED_GZ) && is_file(&path) {
                h.update(name.as_bytes());
                h.update(b"\0");
                if let Ok(b) = fs::read(&path) {
                    h.update(&b);
                }
            }
        }
    }
    hex(&h.finalize())[..24].to_string()
}

/// The game's stage 3 work folder (`Documents/shaders/<id>.work`), made resumable: iOS can end the app under stage 3 with nothing logged. It holds what was
/// finished:
///   * `splitjobs/`: every finished job of the split, so the next split runs only the others, with the same output;
///   * `split.ok`: the split finished (its shader count): `pkg/` and `tables/` are complete;
///   * the finished shaders are in the shader cache, kept here (`cas/`) when the shared cache is off.
///
/// `resume.json` holds the signature of the inputs (`shader_work_signature`); a different one empties the folder. A partial job file is a temp name and is
/// dropped.
pub struct ShaderResume {
    pub work: PathBuf,
    sig: String,
    /// a signature the same inputs had under an earlier version of the app ([`ShaderResume::or_signed`])
    earlier: Option<String>,
    pub resumed: bool,
}

impl ShaderResume {
    pub const FILE: &'static str = "resume.json";
    pub const OK: &'static str = "split.ok";

    pub fn new(work: &Path, sig: &str) -> ShaderResume {
        ShaderResume {
            work: work.to_path_buf(),
            sig: sig.to_string(),
            earlier: None,
            resumed: false,
        }
    }

    /// A folder signed `sig` is one of these inputs too: it is taken, and keeps that signature.
    pub fn or_signed(mut self, sig: Option<String>) -> ShaderResume {
        self.earlier = sig;
        self
    }

    pub fn jobs_dir(&self) -> PathBuf {
        self.work.join("splitjobs")
    }

    fn read(&self, name: &str) -> Option<Value> {
        serde_json::from_str(&read_text(&self.work.join(name)).ok()?).ok()
    }

    fn write(&self, name: &str, v: &Value) -> std::io::Result<()> {
        write_atomic(&self.work.join(name), v.to_string().as_bytes())
    }

    /// True when `work` already holds a resume record signed for these inputs (so [`ShaderResume::open`] will keep its files rather than drop them).
    pub fn matches_existing(&self) -> bool {
        let Some(info) = is_dir(&self.work).then(|| self.read(Self::FILE)).flatten() else {
            return false;
        };
        let signed = info.get("sig").and_then(|s| s.as_str());
        signed == Some(self.sig.as_str()) || (signed.is_some() && signed == self.earlier.as_deref())
    }

    /// Keeps the folder when it was left by a run of the same inputs, else starts it empty. True when kept.
    pub fn open(&mut self) -> bool {
        let info = if is_dir(&self.work) {
            self.read(Self::FILE)
        } else {
            None
        };
        let signed = info
            .as_ref()
            .and_then(|i| i.get("sig"))
            .and_then(|s| s.as_str());
        if signed.is_some() && signed == self.earlier.as_deref() {
            self.sig = self.earlier.take().unwrap_or_default();
        }
        if signed == Some(self.sig.as_str()) {
            self.resumed = true;
            let mut stack = vec![self.work.clone()];
            while let Some(d) = stack.pop() {
                let Ok(rd) = fs::read_dir(&d) else { continue };
                for e in rd.flatten() {
                    let p = e.path();
                    if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                        stack.push(p);
                    } else if e.file_name().to_string_lossy().contains(".tmp") {
                        let _ = fs::remove_file(&p);
                    }
                }
            }
        } else {
            // everything goes but the previous library (B6: a game update changes the inputs, and its unchanged shaders are what that library is kept for)
            for name in list_names(&self.work) {
                if name != PREV_LIBRARY && name != STAGED {
                    remove_path(&self.work.join(name));
                }
            }
            let _ = fs::create_dir_all(&self.work);
            let _ = self.write(
                Self::FILE,
                &json!({"sig": self.sig, "started": utc_now_iso()}),
            );
        }
        let _ = fs::create_dir_all(self.jobs_dir());
        self.resumed
    }

    /// The shader count of a finished split, when its pkg/ and tables/ are there; else `None`.
    pub fn split_done(&self) -> Option<usize> {
        let ok = self.read(Self::OK)?;
        if ok.get("sig").and_then(|s| s.as_str()) != Some(self.sig.as_str()) {
            return None;
        }
        let n = ok.get("n").and_then(|n| n.as_i64()).filter(|n| *n > 0)? as usize;
        let pkg = self.work.join("pkg");
        if !list_names(&pkg).iter().any(|n| n.ends_with(".bin")) {
            return None;
        }
        let tables = self.work.join("tables");
        if !["shader_map.tsv", "shader_facts.tsv"]
            .iter()
            .all(|t| is_file(&tables.join(t)))
        {
            return None;
        }
        Some(n)
    }

    pub fn mark_split(&self, n: usize) {
        let _ = self.write(Self::OK, &json!({"sig": self.sig, "n": n}));
    }

    /// The split's finished jobs go once the split is recorded as done (`split_done`): only another split reads them, and they are as big as the split (~5 GiB for Pokopia) while the
    /// translation needs the room. Kept when the record is not there: the next run then splits again, from them.
    pub fn drop_split_jobs(&self) {
        if self.split_done().is_some() {
            rmtree(&self.jobs_dir());
        }
    }
}

/// A `<pack>.none` marker ("this game holds no shader this split reads") is only believed when the split that wrote it reads the game as this app's would (`split_verdict`):
/// a newer split may read the game (Beach Buggy Racing 2's Vector Unit .apf archive: 0 shaders, then 496 with SPLIT_REV 3).
/// A marker without a `split` line was written before the version was recorded and is stale for the same reason. Its rows are `<key> <value>` lines.
fn marker_rows(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter_map(|l| l.split_once(' '))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// Beside `pack.txt`: every reason a shader stayed `.metal` in an AIR build, written by the build (`ibuilder_shaderbuild::build::AIR_FALLBACK_TSV`,
/// the same name: a test there checks it) into its out folder and kept in the pack.
pub const AIR_FALLBACK_TSV: &str = "air_fallback.tsv";

/// Beside `pack.txt`: the shaders this library holds as Metal text because Metal had refused their converted libraries (a key a line). Their texts made in play are then of no more use.
pub const AIR_REFUSED_KEPT: &str = "air_refused.txt";

/// `pack.txt`'s rows (`<key> TAB <value>`)
pub(crate) fn pack_rows(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter_map(|l| l.split_once('\t'))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// GL / Vulkan (crate::layers): the backend's layer library version, `-` without one
fn layer_version(ctx: &Ctx) -> String {
    ctx.adapters
        .shaders
        .as_ref()
        .map(|b| b.layer_version())
        .unwrap_or_else(|| "-".to_string())
}

fn split_version(ctx: &Ctx) -> String {
    ctx.adapters
        .shaders
        .as_ref()
        .map(|b| b.split_version())
        .unwrap_or_else(|| "-".to_string())
}

/// The rows of a split's record (`split_record_path`: `revs`, `uses`, `unknown`, and `ota` when a format reader installed over the air read the game) as the library keeps them: `split-revs`,
/// `split-uses`, `split-unknown`, `split-ota`
pub fn record_rows(record: &str) -> Vec<(String, String)> {
    record
        .lines()
        .filter_map(|l| l.split_once('\t'))
        .filter(|(k, _)| matches!(*k, "revs" | "uses" | "unknown" | "ota"))
        .map(|(k, v)| (format!("split-{k}"), v.to_string()))
        .collect()
}

/// What `split_verdict` says of a library (or a no-shader marker) made on this device
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SplitVerdict {
    /// split by this app's split, or by one that reads the game the same way
    Current,
    /// current, after a look at what changed: these record rows replace the library's (this app's revisions, what the game uses), so the next run does not look again
    Kept(Vec<(String, String)>),
    /// split again: why
    Stale(String),
    /// probe could not run due to a transient I/O or RomFS preparation error: keep the existing library/marker untouched
    Unavailable(String),
}

fn revs_of(t: &str) -> BTreeMap<String, u32> {
    t.split_whitespace()
        .filter_map(|w| w.split_once('='))
        .filter_map(|(n, r)| r.parse().ok().map(|r| (n.to_string(), r)))
        .collect()
}

/// `<ext>#<magic>` read by a reader that claims `.ext` or `#<hex prefix>` (`<ext>#*`: more first-byte kinds than the record keeps, any magic claim matches)
fn claims_kind(claims: &[String], kind: &str) -> bool {
    let (ext, magic) = kind.split_once('#').unwrap_or((kind, ""));
    claims.iter().any(|c| match c.strip_prefix('#') {
        Some(hex) => magic == "*" || (!hex.is_empty() && magic.starts_with(hex)),
        None => !c.is_empty() && ext == c,
    })
}

/// Is the split a library (`rows`: its `pack.txt`, or a no-shader marker's lines) was made with current for this app? Another GLOBAL split version makes every
/// library stale. With per-reader revisions (`ShaderBackend::split_revisions`) only a library whose game needs a reader that changed is split again: one its
/// record uses, or one that claims a kind of file its record lists as read by no reader. A library older than records has the legacy revisions, and what its
/// game needs is asked of the backend once (`split_probe`, `Kept`).
pub fn split_verdict(
    backend: Option<&dyn ShaderBackend>,
    rows: &BTreeMap<String, String>,
    split_ver: &str,
    romfs: &Path,
    dlc: &[PathBuf],
    shader_map: Option<&Path>,
) -> SplitVerdict {
    let have = rows.get("split").map(String::as_str).unwrap_or("none");
    if split_ver == "-" {
        return SplitVerdict::Current;
    }
    if have != split_ver {
        return SplitVerdict::Stale(format!(
            "split by another version of the shader split ({have}, this app {split_ver})"
        ));
    }
    let Some(now) = backend.and_then(|b| b.split_revisions()) else {
        return SplitVerdict::Current;
    };
    let recorded = rows.get("split-revs").map(|t| revs_of(t));
    let pack_revs = recorded.clone().unwrap_or_else(|| now.legacy.clone());
    let changed: Vec<&SplitReader> = now
        .readers
        .iter()
        .filter(|r| pack_revs.get(&r.name).copied().unwrap_or(0) != r.rev)
        .collect();
    if changed.is_empty() {
        return SplitVerdict::Current;
    }
    // `<reader>-late`, or `<reader>-late-<what>` once a reader has one, not named by the record: files that `<reader>` left out without a word when the library was split. A game that uses
    // `<reader>` is asked, its files are the only ones to tell
    let uses_reader = |n: &str| {
        rows.get("split-uses")
            .is_some_and(|u| u.split_whitespace().any(|x| x == n))
    };
    let untold: Vec<&str> = changed
        .iter()
        .filter(|r| recorded.is_some() && !pack_revs.contains_key(&r.name))
        .filter(|r| {
            r.name
                .split_once("-late")
                .is_some_and(|(n, _)| uses_reader(n))
        })
        .map(|r| r.name.as_str())
        .collect();
    let mut unasked: Vec<&str> = Vec::new();
    let (uses, unknown) = match (rows.get("split-uses"), recorded.is_some()) {
        (Some(u), true) => {
            let mut uses = u.clone();
            if !untold.is_empty() {
                match backend.and_then(|b| b.split_probe(romfs, dlc, shader_map)) {
                    Some(text) => {
                        let r: BTreeMap<String, String> = record_rows(&text).into_iter().collect();
                        let found = r.get("split-uses").map(String::as_str).unwrap_or("");
                        for n in found.split_whitespace().filter(|n| untold.contains(n)) {
                            uses = format!("{uses} {n}").trim().to_string();
                        }
                    }
                    None => unasked = untold, // no game files here: asked again the next time, not written down as looked at
                }
            }
            (uses, rows.get("split-unknown").cloned().unwrap_or_default())
        }
        _ => {
            let probed = backend.and_then(|b| b.split_probe(romfs, dlc, shader_map));
            let Some(text) = probed else {
                return SplitVerdict::Stale(format!(
                    "split before the split recorded its readers, and reader {} changed since",
                    changed
                        .iter()
                        .map(|r| r.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            };
            let r: BTreeMap<String, String> = record_rows(&text).into_iter().collect();
            (
                r.get("split-uses").cloned().unwrap_or_default(),
                r.get("split-unknown").cloned().unwrap_or_default(),
            )
        }
    };
    let used: Vec<&str> = uses.split_whitespace().collect();
    for r in &changed {
        let was = pack_revs.get(&r.name).copied().unwrap_or(0);
        if used.contains(&r.name.as_str()) {
            return SplitVerdict::Stale(format!(
                "its game needs reader {}, which is at revision {} in this app ({was} when it was split)",
                r.name, r.rev
            ));
        }
        if let Some(k) = unknown
            .split_whitespace()
            .find(|k| claims_kind(&r.claims, k))
        {
            return SplitVerdict::Stale(format!(
                "reader {} (revision {} in this app, {was} when it was split) may read its files of kind {k}, which no reader read then",
                r.name, r.rev
            ));
        }
    }
    if changed.iter().all(|r| unasked.contains(&r.name.as_str())) {
        return SplitVerdict::Current;
    }
    let revs: BTreeMap<&str, u32> = now
        .readers
        .iter()
        .filter(|r| !unasked.contains(&r.name.as_str()))
        .map(|r| (r.name.as_str(), r.rev))
        .collect();
    SplitVerdict::Kept(vec![
        (
            "split-revs".into(),
            revs.iter()
                .map(|(n, r)| format!("{n}={r}"))
                .collect::<Vec<_>>()
                .join(" "),
        ),
        ("split-uses".into(), uses),
        ("split-unknown".into(), unknown),
    ])
}

/// `text` with the record rows replaced by `rows` (`sep`: a tab in `pack.txt`, a space in a marker)
fn with_record_rows(text: &str, rows: &[(String, String)], sep: char) -> String {
    let mut out: String = text
        .lines()
        .filter(|l| {
            !rows
                .iter()
                .any(|(k, _)| l.split_once(sep).is_some_and(|(x, _)| x == k))
        })
        .map(|l| format!("{l}\n"))
        .collect();
    for (k, v) in rows {
        out.push_str(&format!("{k}{sep}{v}\n"));
    }
    out
}

/// The record a finished split left in the work folder, as library rows (empty without one)
fn work_record_rows(work: &Path) -> Vec<(String, String)> {
    read_text(&crate::adapters::split_record_path(&work.join("tables")))
        .map(|t| record_rows(&t))
        .unwrap_or_default()
}

/// [`ShaderBackend::prepare_romfs`](crate::adapters::ShaderBackend::prepare_romfs) for the config's `romfs`, before stage 3 reads it (a DirectArchive image's
/// sidecar opened and registered: the split, the probe and the GL / Vulkan layer then read the game's bytes); what it did goes to the log. Nothing to do
/// without a backend or an image.
pub fn prepare_romfs(ctx: &Ctx) -> Result<()> {
    if let Some(line) = prepare_romfs_quiet(ctx)? {
        ctx.log(&format!("stage 3 shaders: {line}"));
    }
    Ok(())
}

fn prepare_romfs_quiet(ctx: &Ctx) -> Result<Option<String>> {
    let Some(backend) = ctx.adapters.shaders.as_deref() else {
        return Ok(None);
    };
    let romfs = Path::new(ctx.cfg.get_or("romfs", ""));
    if romfs.as_os_str().is_empty() || !romfs.is_file() {
        return Ok(None);
    }
    backend.prepare_romfs(romfs, &ctx.view())
}

/// [`prepare_romfs`] before a verdict may probe the RomFS (a library split before records existed), without a line on success (a verdict has no
/// side effects worth a log line): a transient failure returns `Err` so the caller does not mistake an unreadable RomFS for a stale library.
fn prepare_romfs_for_verdict(ctx: &Ctx) -> Result<()> {
    prepare_romfs_quiet(ctx).map(|_| ())
}

/// `split_verdict` of the game's library (`pack.txt`), or None when there is none or it was not made on this device (an imported pack is never second-guessed)
fn pack_verdict(ctx: &Ctx, tid: &str, pack: &Path) -> Option<SplitVerdict> {
    let rows = pack_rows(&read_text(&pack.join("pack.txt")).ok()?);
    if !rows
        .get("made")
        .is_some_and(|m| m.starts_with("on this device"))
    {
        return None;
    }
    if let Err(e) = prepare_romfs_for_verdict(ctx) {
        return Some(SplitVerdict::Unavailable(e.to_string()));
    }
    Some(readers_verdict(
        ctx,
        tid,
        &rows,
        split_verdict(
            ctx.adapters.shaders.as_deref(),
            &rows,
            &split_version(ctx),
            Path::new(ctx.cfg.get_or("romfs", "")),
            &aoc_images(ctx, tid),
            Some(&pack.join("shader_map.tsv")),
        ),
    ))
}

/// The format readers installed over the air this run may use: none without the config's `format_readers`, which the app writes when a pack of them is installed
fn format_readers(ctx: &Ctx) -> Option<crate::adapters::FormatReaders<'_>> {
    Some(crate::adapters::FormatReaders {
        docs: ctx.docs.root(),
        trusted: ctx.cfg.get_nonempty("format_readers")?,
    })
}

/// `verdict`, unless the library is to be split again for a format reader installed over the air. `rows`: the library's, or a split's record as the library keeps it.
/// A game whose profile names its layer (Vulkan, OpenGL) is not asked: its files are not read for NVN shaders, so its library would never remember the reader.
fn readers_verdict(
    ctx: &Ctx,
    tid: &str,
    rows: &BTreeMap<String, String>,
    verdict: SplitVerdict,
) -> SplitVerdict {
    let row = |k: &str| rows.get(k).map(String::as_str);
    let again = || {
        let readers = format_readers(ctx)?;
        if crate::layers::named_by_profile(ctx, tid, &layer_version(ctx)).is_some() {
            return None;
        }
        ctx.adapters.shaders.as_ref()?.format_readers_verdict(
            &readers,
            row("split-ota").unwrap_or(""),
            // a record without the row knows of no such file; a library without a record says nothing
            row("split-unknown").or(row("split-revs").map(|_| "")),
            Path::new(ctx.cfg.get_or("romfs", "")),
            &aoc_images(ctx, tid),
        )
    };
    let mut kept = match verdict {
        SplitVerdict::Current => Vec::new(),
        SplitVerdict::Kept(rows) => rows,
        v => return v,
    };
    match again() {
        Some(SplitVerdict::Kept(more)) => kept.extend(more),
        Some(SplitVerdict::Stale(why)) => return SplitVerdict::Stale(why),
        _ => {}
    }
    if kept.is_empty() {
        SplitVerdict::Current
    } else {
        SplitVerdict::Kept(kept)
    }
}

/// `split_verdict` of a no-shader marker's text
fn marker_verdict(ctx: &Ctx, tid: &str, text: &str) -> SplitVerdict {
    if let Err(e) = prepare_romfs_for_verdict(ctx) {
        return SplitVerdict::Unavailable(e.to_string());
    }
    let rows = marker_rows(text);
    readers_verdict(
        ctx,
        tid,
        &rows,
        split_verdict(
            ctx.adapters.shaders.as_deref(),
            &rows,
            &split_version(ctx),
            Path::new(ctx.cfg.get_or("romfs", "")),
            &aoc_images(ctx, tid),
            None,
        ),
    )
}

/// Whether an on-device pack disagrees with `shader_air_emit`: wanted, and the pack was built as `.metal` or with an older AIR compiler fingerprint; or not
/// wanted, and it holds AIR libraries (switching the experimental compiler off is how a player gets back to `.metal` when an AIR library draws wrong). Imported
/// Mac packs are never invalidated.
fn stale_air_emit(ctx: &Ctx, pack: &Path) -> Option<String> {
    let wanted = crate::shaderpack::air_emit_wanted(ctx);
    let rows = pack_rows(&read_text(&pack.join("pack.txt")).ok()?);
    if !rows
        .get("made")
        .is_some_and(|m| m.starts_with("on this device"))
    {
        return None;
    }
    // the same reading as the live translations' (`pack_air_emit`)
    let air = pack_air_emit(pack);
    if !wanted {
        return air.then(|| "built with the AIR compiler (.metallib), now off".into());
    }
    if !air {
        return Some("built without AIR (.metallib)".into());
    }
    if let Some(want_fp) = ctx
        .adapters
        .shaders
        .as_deref()
        .and_then(|s| s.air_compiler_fp())
        && rows.get("air_emit_fp").map(String::as_str) != Some(want_fp.as_str())
    {
        return Some(format!("AIR compiler updated ({want_fp})"));
    }
    None
}

/// Whether an on-device pack was built with other shader options than the settings ask for now, read through `*_wanted(ctx)` as the build reads them (the
/// process-wide switches of `shaderpack` are off until a build sets them). Not compared: `single_file_cas` and `lib_dedup` (how things are stored, not what the
/// library holds). `lib_pack` only one way: a compressed library is written plain again when this build's engine cannot read it, and the library itself is
/// asked too (one from another device is plain).
/// Never invalidated: imported Mac packs (`made` does not start with `"on this device"`) and GL / Vulkan layer packs, whose `pack.txt` does not record these
/// options.
fn stale_build_options(ctx: &Ctx, pack: &Path) -> Option<String> {
    let rows = pack_rows(&read_text(&pack.join("pack.txt")).ok()?);
    if rows
        .get(crate::shaderpack::APPLE10_ONLY_ROW)
        .map(String::as_str)
        == Some("1")
        && crate::shaderpack::pv_fallback_wanted(ctx)
    {
        return Some(
            "apple10_only pack on a pre-Apple10 device (missing _bpv/_bm libraries)".into(),
        );
    }
    if !rows
        .get("made")
        .is_some_and(|m| m.starts_with("on this device"))
    {
        return None;
    }
    if crate::layers::layer_of(pack).is_some() {
        return None;
    }
    for (row, wanted) in [
        ("msl_minify", crate::shaderpack::msl_minify_wanted(ctx)),
        ("fp16_relax", crate::shaderpack::fp16_relax_wanted(ctx)),
        ("struct_dedup", crate::shaderpack::struct_dedup_wanted(ctx)),
        (
            "xlate_optimized",
            crate::shaderpack::xlate_optimized_wanted(ctx),
        ),
        ("shader_carve", crate::shaderpack::shader_carve_wanted(ctx)),
    ] {
        let had = rows.get(row).map(String::as_str) == Some("1");
        if had != wanted {
            return Some(format!(
                "{row} changed ({} -> {})",
                if had { "on" } else { "off" },
                if wanted { "on" } else { "off" }
            ));
        }
    }
    if rows.get("lib_pack").map(String::as_str) == Some("1")
        && crate::shaderpack::lib_pack_asked(ctx) == Some(false)
        && crate::shaderpack::library_is_packed(pack)
    {
        return Some("lib_pack changed (on -> off)".into());
    }
    None
}

/// The one row of a game's profile whose change is worth making a library again: `shader_first_sample_kill`, which Plants vs. Zombies has since 0.2.8 (engine-patches-next/0771: 8 to 9 % of a
/// frame's GPU time). The pack holds the `game.tsv` it was built with, so the library made again is current. A library that was not made on a device is left as it is, like every other check.
fn stale_first_sample_kill(ctx: &Ctx, tid: &str, pack: &Path) -> Option<String> {
    let rows = pack_rows(&read_text(&pack.join("pack.txt")).ok()?);
    if !rows
        .get("made")
        .is_some_and(|m| m.starts_with("on this device"))
        || crate::layers::layer_of(pack).is_some()
    {
        return None;
    }
    const ROW: &str = "shader_first_sample_kill";
    let of = |d: &Path| Some(crate::tsv::Game::load(d).ok()?.get_or(ROW, "keep"));
    let (had, want) = (of(pack)?, of(&crate::profile::table_dir(ctx, tid)?)?);
    // only towards the option, never back: two devices that share their libraries, one of them with an older table of its own, would each redo what the other made
    (had != want && want != "keep").then(|| format!("{ROW} changed ({had} -> {want})"))
}

/// A guessed profile that gained `shader_key_skip` (a Frostbite game's) since the library was made: the host hashes its keys with it,
/// so the library keyed without it is made again. A library not made on a device is left as it is, as is a registered game's.
fn stale_key_skip(ctx: &Ctx, tid: &str, pack: &Path) -> Option<String> {
    let rows = pack_rows(&read_text(&pack.join("pack.txt")).ok()?);
    if !rows
        .get("made")
        .is_some_and(|m| m.starts_with("on this device"))
        || crate::layers::layer_of(pack).is_some()
    {
        return None;
    }
    const ROW: &str = "shader_key_skip";
    let table = crate::profile::table_dir(ctx, tid)?;
    if !read_text(&table.join("game.tsv"))
        .is_ok_and(|t| t.starts_with(crate::preflight::PROVISIONAL_HEAD))
    {
        return None;
    }
    let of = |d: &Path| Some(crate::tsv::Game::load(d).ok()?.get_or(ROW, ""));
    let (had, want) = (of(pack)?, of(&table)?);
    (had.is_empty() && !want.is_empty()).then(|| format!("{ROW} changed (none -> {want})"))
}

/// An NVN library, or the other layer's, made on this device for a game whose profile says which layer it draws through (`layers::named_by_profile`): the host never asks for its
/// shaders.
fn wrong_api(ctx: &Ctx, tid: &str, pack: &Path) -> bool {
    read_text(&pack.join("pack.txt")).is_ok_and(|t| {
        pack_rows(&t)
            .get("made")
            .is_some_and(|m| m.starts_with("on this device"))
    }) && crate::layers::named_by_profile(ctx, tid, &layer_version(ctx))
        .is_some_and(|named| !crate::layers::holds(pack, named))
}

/// Whether stage 3 (`do_shaders`) would translate this game's shaders (no side effects): no library of this host's chain, no "holds none" marker, and its
/// inputs are there. The pack judged is the one the build judges after `recover_pack` and `install_shader_packs` ([`crate::shaderpack::pending_install_view`]).
/// `tests/contract_equivalence.rs` compares it with `do_shaders` over random states.
fn is_valid_title_id(tid: &str) -> bool {
    tid.len() == 16 && tid.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Current fingerprints (`file_fingerprint`) of the game's RomFS.img and main NSO from `ctx`.
/// Either is `"-"` when the file is absent or unreadable.
fn input_fingerprints(ctx: &Ctx) -> (String, String) {
    let romfs = PathBuf::from(ctx.cfg.get_or("romfs", ""));
    let main_nso = Path::new(ctx.cfg.get_or("exe_dir", "")).join("main");
    (file_fingerprint(&romfs), file_fingerprint(&main_nso))
}

/// Whether `pack.txt` records `romfs_fp` or `main_fp` that differ from the current game files (e.g. after a game update).
/// A pack without those rows is kept; a missing current file (`"-"`) is not compared.
fn stale_inputs(ctx: &Ctx, pack: &Path) -> Option<String> {
    let rows = pack_rows(&read_text(&pack.join("pack.txt")).ok()?);
    let (romfs_now, main_now) = input_fingerprints(ctx);
    if let Some(why) = siblings_stale(ctx, rows.contains_key("romfs_fp"), rows.get("siblings_fp")) {
        return Some(why);
    }
    if let Some(why) = captures_stale(ctx, rows.get("captures_fp")) {
        return Some(why);
    }
    // the layer libraries of a collection's programs beside the NVN library (`layers::add_programs`): another layer version makes them again
    if let Some(had) = rows.get("layers") {
        let now = layer_version(ctx);
        if now != "-" && *had != now {
            return Some(format!("layers changed ({had} -> {now})"));
        }
    }
    for (k, now) in [("romfs_fp", &romfs_now), ("main_fp", &main_now)] {
        if now == "-" {
            continue;
        }
        if let Some(had) = rows.get(k)
            && had != "-"
            && had != now
        {
            return Some(format!("{k} changed ({had} -> {now})"));
        }
    }
    None
}

/// R9-M1: whether the sibling program RomFS beside the game's changed since a pack / marker was made. `had`: its `siblings_fp` row; a record that has a
/// `romfs_fp` row but no `siblings_fp` was made with no sibling seen (an earlier build looked in the wrong folder, R9-H10), so siblings there now make it stale.
/// A record with neither row (an old pack) is kept, as `stale_inputs` keeps it.
fn siblings_stale(ctx: &Ctx, has_romfs_fp: bool, had: Option<&String>) -> Option<String> {
    let romfs = Path::new(ctx.cfg.get_or("romfs", ""));
    let now = siblings_fingerprint(romfs);
    match had {
        // recorded by a version that hashed the absolute paths, nothing moved since: the pack is still good
        Some(had) if had == &siblings_fingerprint_from(romfs, None) => None,
        Some(had) if had != &now => Some(format!("siblings_fp changed ({had} -> {now})")),
        None if has_romfs_fp && now != "-" => Some(format!(
            "sibling program RomFS now beside the game ({now}), not split before"
        )),
        _ => None,
    }
}

/// Fingerprint of per-game runtime shader capture inputs (`vk_capture/*.spv` and `glslc_play.json`).
/// Returns `"-"` when neither is present so games without captures keep existing packs untouched.
/// `<count>:<total bytes>:<FNV-1a of the sorted names and sizes>` of the plain files in `dir` that `keep` accepts (None: no such file)
fn dir_files_fingerprint(dir: &Path, keep: impl Fn(&str) -> bool) -> Option<String> {
    let mut files: Vec<(String, u64)> = fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            if !keep(&name) {
                return None;
            }
            let md = e.metadata().ok()?;
            md.is_file().then_some((name, md.len()))
        })
        .collect();
    if files.is_empty() {
        return None;
    }
    files.sort();
    let mut hash: u64 = 0xcbf29ce484222325;
    let mut total_bytes: u64 = 0;
    for (name, len) in &files {
        total_bytes = total_bytes.saturating_add(*len);
        for b in name.as_bytes().iter().chain(len.to_le_bytes().iter()) {
            hash ^= u64::from(*b);
            hash = hash.wrapping_mul(0x100000001b3);
        }
    }
    Some(format!("{}:{total_bytes}:{hash:016x}", files.len()))
}

pub(crate) fn captures_fingerprint(ctx: &Ctx) -> String {
    let Some(tid) = ctx.title_id() else {
        return "-".to_string();
    };
    let game_dir = ctx.docs.game_dir(&tid);
    let mut parts: Vec<String> = Vec::new();
    if let Some(fp) = dir_files_fingerprint(&game_dir.join("vk_capture"), |n| {
        n.rsplit_once('.')
            .is_some_and(|(_, e)| e.eq_ignore_ascii_case("spv"))
    }) {
        parts.push(format!("vk:{fp}"));
    }
    // a collection's other programs capture each into its own game folder (`boot::set_programs_env`), for the libraries `layers::add_programs` makes
    for p in crate::layers::other_programs(ctx) {
        if let Some(fp) =
            dir_files_fingerprint(&ctx.docs.game_dir(&p.title_id).join("vk_capture"), |n| {
                n.rsplit_once('.')
                    .is_some_and(|(_, e)| e.eq_ignore_ascii_case("spv"))
            })
        {
            parts.push(format!("vk:{}:{fp}", p.title_id));
        }
    }
    // GLSLC outputs the game compiled at play time (hle_glslc.c), read by the split as `/glslc_capture/<name>.glslc`
    if let Some(fp) = dir_files_fingerprint(&game_dir.join("glslc_capture"), |n| {
        n.ends_with(".glslc") && !n.starts_with("._")
    }) {
        // `glslc:` was written by builds that could keep a split without them (2026-12-22): their libraries are made again once
        parts.push(format!("glslc2:{fp}"));
    }
    let gp_game = game_dir.join("glslc_play.json");
    let gp_derived = ctx.docs.derived_dir(&tid).join("glslc_play.json");
    let gp = if is_file(&gp_game) {
        Some(gp_game)
    } else if is_file(&gp_derived) {
        Some(gp_derived)
    } else {
        None
    };
    if let Some(p) = gp {
        let fp = file_fingerprint(&p);
        if fp != "-" {
            parts.push(format!("gp:{fp}"));
        }
    }
    if parts.is_empty() {
        "-".to_string()
    } else {
        parts.join(";")
    }
}

/// Whether the captures on this device are others than those the library was made with. None here at all (a pack that came from another device: they live in the game's folder and do not travel
/// with it) is no reason to make it again: the new library would lack the shaders the captures gave.
fn captures_stale(ctx: &Ctx, had: Option<&String>) -> Option<String> {
    let now = captures_fingerprint(ctx);
    if now == "-" {
        return None;
    }
    match had {
        Some(had) if had != &now => Some(format!("captures_fp changed ({had} -> {now})")),
        None => Some(format!("new shader captures present ({now})")),
        _ => None,
    }
}

/// Whether a `.none` marker records `romfs_fp` or `main_fp` that differ from the current game files.
/// A marker without those lines is kept; a missing current file (`"-"`) is not compared.
fn none_marker_stale_inputs(ctx: &Ctx, text: &str) -> Option<String> {
    let (romfs_now, main_now) = input_fingerprints(ctx);
    let row = |key: &str| {
        text.lines().find_map(|l| {
            l.split_once(' ')
                .filter(|(k, _)| *k == key)
                .map(|(_, v)| v.to_string())
        })
    };
    if let Some(why) = siblings_stale(ctx, row("romfs_fp").is_some(), row("siblings_fp").as_ref()) {
        return Some(why);
    }
    if let Some(why) = captures_stale(ctx, row("captures_fp").as_ref()) {
        return Some(why);
    }
    // the wider search may find what this one did not; one that found nothing with it finds nothing without
    if crate::shaderpack::shader_carve_wanted(ctx) && row("shader_carve").as_deref() != Some("1") {
        return Some("shader_carve changed (off -> on)".into());
    }
    for line in text.lines() {
        let Some((k, had)) = line.split_once(' ') else {
            continue;
        };
        let now = match k {
            "romfs_fp" => &romfs_now,
            "main_fp" => &main_now,
            _ => continue,
        };
        if now != "-" && had != "-" && had != now {
            return Some(format!("{k} changed ({had} -> {now})"));
        }
    }
    None
}

/// The single-file cache of a finished build that was to be removed: [`ShaderBackend::compact_left_cache`] when stage 3 ends and it is still there
struct LeftCache<'a> {
    backend: &'a dyn ShaderBackend,
    cas: &'a Path,
    chain: &'a str,
    removed: bool,
}

impl Drop for LeftCache<'_> {
    fn drop(&mut self) {
        if !self.removed {
            self.backend.compact_left_cache(self.cas, self.chain);
        }
    }
}

/// Returns `true` when another game has an active paused work folder (`<other>.work/resume.json`, without `kept.split`)
/// under `shader_packs`, so finishing this build does not wipe the shared shader cache that paused build still needs.
pub(crate) fn other_paused_work_exists(shader_packs: &Path, own_tid: &str) -> bool {
    let own = format!("{own_tid}.work");
    let Ok(rd) = fs::read_dir(shader_packs) else {
        return false;
    };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if !name.ends_with(".work") || name.eq_ignore_ascii_case(&own) {
            continue;
        }
        let p = e.path();
        if p.is_dir() && is_file(&p.join(ShaderResume::FILE)) && !is_file(&p.join("kept.split")) {
            return true;
        }
    }
    false
}

/// A library a build has nothing to do for: none of the build's checks calls it stale (`needs_rebuild`), it is of this chain (or a GL / Vulkan layer's) and whole
/// `partial_ok`: a fast-boot PARTIAL library will do, for the build that made it and was paused before its framework ([`PAUSED_DONE`])
fn library_is_current(
    ctx: &Ctx,
    tid: &str,
    pack: &Path,
    chain: &str,
    dlc_sig: &str,
    partial_ok: bool,
) -> bool {
    let stale = || {
        matches!(pack_verdict(ctx, tid, pack), Some(SplitVerdict::Stale(_)))
            || stale_dlc(pack, dlc_sig).is_some()
            || stale_inputs(ctx, pack).is_some()
            || stale_air_emit(ctx, pack).is_some()
            || stale_build_options(ctx, pack).is_some()
            || stale_first_sample_kill(ctx, tid, pack).is_some()
            || stale_key_skip(ctx, tid, pack).is_some()
            || wrong_api(ctx, tid, pack)
    };
    let whole = || {
        list_names(pack)
            .iter()
            .any(|n| *n == format!("b-{chain}.img") || *n == format!("b-{chain}"))
            && map_has_rows(&pack.join("shader_map.tsv"))
            && (partial_ok || partial_pack(pack).is_none())
    };
    is_dir(pack)
        && !stale()
        && (crate::layers::current(pack, &layer_version(ctx)).is_some() || whole())
}

pub fn shaders_will_build(ctx: &Ctx) -> bool {
    let Some(tid) = ctx.title_id().filter(|t| is_valid_title_id(t)) else {
        return false;
    };
    let chain = ctx.cfg.get_or("shader_chain", "");
    if chain.is_empty()
        || ctx.cfg.get_or("shader_build", "1") == "0"
        || ctx
            .cfg
            .get_nonempty("shader_manifest")
            .map(|m| is_dir(Path::new(m)))
            .unwrap_or(false)
    {
        return false;
    }
    let pack = ctx.shader_packs.join(&tid);
    let none_marker = with_ext(&pack, ".none");
    let view = crate::shaderpack::pending_install_view(ctx, &tid);
    let pack = match &view {
        Some(v) => v.path().to_path_buf(),
        None => recovered_pack(&pack),
    };
    let dlc_sig = dlc_signature(&aoc_images(ctx, &tid));
    if is_file(&none_marker) {
        let t = read_text(&none_marker).unwrap_or_default();
        if !matches!(marker_verdict(ctx, &tid, &t), SplitVerdict::Stale(_))
            && (dlc_sig == "-" || t.contains(&format!("dlc {dlc_sig}\n")))
            && !crate::layers::none_marker_misses_layers(&t, &layer_version(ctx))
            && none_marker_stale_inputs(ctx, &t).is_none()
            && crate::layers::named_by_profile(ctx, &tid, &layer_version(ctx)).is_none()
        // GL / Vulkan (crate::layers)
        {
            return false;
        }
    }
    let work = with_ext_dir(&ctx.shader_packs, &format!("{tid}.work"));
    let paused_done = is_file(&work.join(PAUSED_DONE));
    if library_is_current(ctx, &tid, &pack, chain, &dlc_sig, paused_done)
        || library_is_current(ctx, &tid, &work.join(STAGED), chain, &dlc_sig, paused_done)
    {
        return false;
    }
    crate::profile::table_dir(ctx, &tid).is_some()
        && Path::new(ctx.cfg.get_or("romfs", "")).exists()
        && Path::new(ctx.cfg.get_or("exe_dir", ""))
            .join("main")
            .exists()
}

fn with_ext(p: &Path, suffix: &str) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

/// The game's profile the build reads, `work/profile/<tid>`: its game.tsv is copied there, so the pulling decision reads it there too (it used to read `work/profile`, which never
/// holds one: a profile turning pso_mtl4 on got no Metal 4 libraries)
fn work_profile(work: &Path, tid: &str) -> PathBuf {
    work.join("profile").join(tid)
}

/// `app_setting`: a row of `Documents/gameapp.settings.tsv` (the app's settings screen writes it), or `default`.
pub fn app_setting(ctx: &Ctx, key: &str) -> Option<String> {
    let text = read_text(&ctx.docs.app_settings()).ok()?;
    for line in text.lines() {
        if let Some((k, v)) = line.split_once('\t')
            && k.trim() == key
        {
            return Some(v.split('#').next().unwrap_or("").trim().to_string());
        }
    }
    None
}

/// The app's "Fast build" setting (`fast_build`, default off): when on, the build's worker threads keep the QoS of the thread that runs the chain instead of utility (`sys::qos`),
/// so the build is faster and hotter and the UI may lag. Timing only, never a result.
pub fn fast_build_setting(ctx: &Ctx) -> bool {
    matches!(
        app_setting(ctx, "fast_build")
            .unwrap_or_default()
            .to_lowercase()
            .as_str(),
        "1" | "on" | "yes" | "true"
    )
}

/// The app's "Gentle background build" setting (`build_gentle_bg`, default off): 1 worker at background QoS, pauses on serious heat.
pub fn gentle_build_setting(ctx: &Ctx) -> bool {
    matches!(
        app_setting(ctx, "build_gentle_bg")
            .unwrap_or_default()
            .to_lowercase()
            .as_str(),
        "1" | "on" | "yes" | "true"
    )
}

/// `shader_parallelism`: whether stage 3 finishes its shaders on several cores at once: on unless the player turned "Parallel shader preparation" off (`parallel_shaders 0`).
/// (The CPython build also needed a free-threaded runtime for this to mean anything; Rust threads always run in parallel.)
pub fn shader_parallelism(ctx: &Ctx) -> (bool, &'static str) {
    let on = !matches!(
        app_setting(ctx, "parallel_shaders")
            .unwrap_or_else(|| "1".into())
            .to_lowercase()
            .as_str(),
        "0" | "off" | "no" | "false"
    );
    if on {
        (true, "on")
    } else {
        (
            false,
            "off (the app setting \"Parallel shader preparation\")",
        )
    }
}

struct SplitLog<'a> {
    inner: &'a dyn Log,
    mem: &'a dyn MemSource,
    last: Mutex<Instant>,
}

impl Log for SplitLog<'_> {
    fn line(&self, line: &str) {
        self.inner.line(line);
        if let Some(rest) = line.strip_prefix("progress:") {
            // the decision is taken under the lock, the app's log is called outside it (a callback that logs back would deadlock)
            let due = {
                let mut last = self.last.lock().unwrap();
                if last.elapsed().as_secs() >= 15 {
                    *last = Instant::now();
                    true
                } else {
                    false
                }
            };
            if due {
                mem_line(&format!("reading {}", rest.trim()), self.inner, self.mem);
            }
        }
    }
}

/// The build's lines that count shaders and are not the translation's progress: the look into the cache, which ends at n/n before the first shader is translated (the build screen then
/// showed the whole stage as done, C2-C-3.23), and the ray-tracing libraries made after the last one, which count themselves.
const NOT_THE_TRANSLATION: [&str; 2] = ["cache check", "compiling RT library"];

/// `^\s*([\w .-]+): (\d+)/(\d+) shaders`: the translation's progress line ([`NOT_THE_TRANSLATION`] left out).
pub fn parse_progress(line: &str) -> Option<(u64, u64)> {
    let t = line.trim_start();
    let (prefix, rest) = t.split_once(':')?;
    if NOT_THE_TRANSLATION.contains(&prefix) {
        return None;
    }
    if prefix.is_empty()
        || !prefix
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | ' ' | '.' | '-'))
    {
        return None;
    }
    let rest = rest.strip_prefix(' ')?;
    let (a, rest) = rest.split_once('/')?;
    let b: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if a.is_empty()
        || !a.chars().all(|c| c.is_ascii_digit())
        || b.is_empty()
        || !rest[b.len()..].starts_with(" shaders")
    {
        return None;
    }
    Some((a.parse().ok()?, b.parse().ok()?))
}

/// `b-<chain>.img`: the library of the host's chain
fn library_file(chain: &str) -> String {
    format!("b-{chain}.img")
}

/// `b-<chain>.img.digests`: the library's digests table (`ibuilder_shaderbuild::library::digests_path`), what lets a rebuild take its unchanged shaders from it (B6)
fn digests_file(chain: &str) -> String {
    format!("{}.digests", library_file(chain))
}

fn has_library_and_table(dir: &Path, chain: &str) -> bool {
    is_file(&dir.join(library_file(chain))) && is_file(&dir.join(digests_file(chain)))
}

/// The library files of other chains in a pack (an app update moved the chain): this host refuses them, the game's own engine may still take them (`previous_engine`)
fn other_chain_libraries(pack: &Path, chain: &str) -> Vec<String> {
    let own = [
        format!("b-{chain}"),
        library_file(chain),
        digests_file(chain),
    ];
    list_names(pack)
        .into_iter()
        .filter(|n| n.starts_with("b-") && !own.contains(n))
        .collect()
}

/// What the new library replaces, with its size, the least missed first: a library waiting in the work folder (no game is played with it), those of other chains, then this chain's own
/// (`own`: not while a fast-boot partial one is completed, which is good as it is)
fn old_libraries(pack: &Path, work: &Path, chain: &str, own: bool) -> Vec<(PathBuf, u64)> {
    let mut names = other_chain_libraries(pack, chain);
    if own {
        names.extend([
            format!("b-{chain}"),
            library_file(chain),
            digests_file(chain),
        ]);
    }
    [work.join(PREV_LIBRARY), work.join(STAGED)]
        .into_iter()
        .chain(names.iter().map(|n| pack.join(n)))
        .filter_map(|p| {
            let m = fs::metadata(&p).ok()?;
            let bytes = if m.is_dir() {
                folder_bytes(&p)
            } else {
                m.len()
            };
            Some((p, bytes))
        })
        .collect()
}

/// `pack.txt`'s row for a library far below what the game is known to draw with (`crate::seedlist::too_few`): `<found> <known>`. The app warns after the build, before the game starts and before an
/// export (System/DrawNothing.swift); a build that finds them leaves the row out.
pub const TOO_FEW: &str = "too_few_shaders";

/// `pack.txt`'s row for a compressed library: the bytes of the plain image it stands for
pub const LIB_PLAIN_BYTES: &str = "lib_plain_bytes";

/// The file a fast-boot build leaves in its profile folder when it built a subset of the shader map (`ibuilder_shaderbuild::build`): `mode`, `built`, `total` rows. The pipeline reads
/// "partial" from it, and writes it to `pack.txt` as `partial 1` (+ `fast_boot_*`).
pub const FAST_BOOT_MARKER: &str = "fast_boot.tsv";

/// `(built, total)` when the pack's `pack.txt` says the library is a fast-boot PARTIAL one (`partial 1`)
pub fn partial_pack(pack: &Path) -> Option<(String, String)> {
    let rows = pack_rows(&read_text(&pack.join("pack.txt")).ok()?);
    if rows.get("partial").map(String::as_str) != Some("1") {
        return None;
    }
    let get = |k: &str| {
        rows.get(&format!("fast_boot_{k}"))
            .cloned()
            .unwrap_or_else(|| "?".to_string())
    };
    Some((get("built"), get("total")))
}

/// Bytes already held by this build's own resumable work folder, excluding [`PREV_LIBRARY`] and [`STAGED`] which [`old_libraries`] counts separately.
fn resumed_work_bytes(work: &Path) -> u64 {
    let Ok(rd) = fs::read_dir(work) else {
        return 0;
    };
    let mut total = 0u64;
    for e in rd.flatten() {
        let name = e.file_name();
        if name == PREV_LIBRARY || name == STAGED {
            continue;
        }
        let p = e.path();
        let Ok(m) = fs::symlink_metadata(&p) else {
            continue;
        };
        let b = if m.is_dir() {
            folder_bytes(&p)
        } else {
            m.len()
        };
        total = total.saturating_add(b);
    }
    total
}

/// The free-space gate let the build in with the room of the old libraries only (`Room::WithoutTheOld`): they go one by one, the least missed first, until it fits
fn make_room(ctx: &Ctx, old: Vec<(PathBuf, u64)>, have: i64, need: u64) {
    let mut free = have.max(0) as u64;
    for (path, bytes) in old {
        if free >= need {
            break;
        }
        remove_path(&path);
        free = free.saturating_add(bytes);
        ctx.log(&format!(
            "stage 3 shaders: [ORANGE] {} ({}) is removed to make room for the new library, the build does not fit beside it: until it finishes the game has none",
            path.display(),
            gib_text(bytes as f64)
        ));
    }
}

/// The « no shader » marker `nvn_library` found out of date goes, once what replaces it is there
fn drop_stale_marker(marker: &Path, stale: bool) {
    if stale {
        let _ = fs::remove_file(marker);
    }
}

/// C2-C-2.15: a launch that has to make the library itself reads `extract/ExeFS`, which is still another game's when that one's build ended early and this game's slot was put in place
/// since (`BuildSlots.activate` swaps the RomFS, not the ExeFS). Why it must not be read, from the program id of its `main.npdm`; `None` when it is this game's or says nothing.
fn another_games_exefs(ctx: &Ctx, tid: &str) -> Option<String> {
    let npdm = fs::read(Path::new(ctx.cfg.get_or("exe_dir", "")).join("main.npdm")).ok()?;
    let aci = u32::from_le_bytes(npdm.get(0x70..0x74)?.try_into().ok()?) as usize;
    let aci = npdm.get(aci..aci.checked_add(0x18)?)?;
    if !npdm.starts_with(b"META") || !aci.starts_with(b"ACI0") {
        return None;
    }
    let program = u64::from_le_bytes(aci[0x10..].try_into().ok()?);
    // the application, not the program of a collection nor the Switch 2 edition's prefix (as `assemble::discover_extracted_siblings`)
    const APP: u64 = 0x00FF_FFFF_FFFF_F000;
    let ours = u64::from_str_radix(tid, 16).ok()?;
    (program & APP != ours & APP).then(|| {
        format!(
            "extract/ExeFS holds the game {program:016X}, not {tid}: its shaders are not read for this one -- build {tid} again"
        )
    })
}

/// When a rebuild finishes early with nothing to build, a leftover `resume.json` work folder without `kept.split` would stay forever and block cache pruning for other games (C2-17-2).
fn drop_stale_resume_work(ctx: &Ctx, mode: ShaderBuildMode, work: &Path) {
    if mode == ShaderBuildMode::Build
        && !ctx.cancelled()
        && is_file(&work.join(ShaderResume::FILE))
        && !is_file(&work.join(KEPT_SPLIT))
    {
        rmtree(work);
    }
}

/// The libraries waiting in the work folder go (the pack in place is the game's); the work folder too when nothing else is in it
fn drop_previous_library(work: &Path) {
    for n in [PREV_LIBRARY, STAGED] {
        rmtree(&work.join(n));
    }
    if list_names(work).iter().all(|n| n == KEPT_SPLIT) {
        rmtree(work);
    }
}

/// `made` (a whole pack, just built) waits in the work folder until stage 4 is done; or takes the old library's place at once when the drive has no room for both and stage 4.
/// Returns where it is.
fn stage_library(
    ctx: &mut Ctx,
    made: &Path,
    pack: &Path,
    work: &Path,
    marker: &Path,
) -> Result<PathBuf> {
    let free = crate::sys::free_bytes(ctx.docs.root());
    let put = if (0..STAGE_4_ROOM).contains(&free) {
        ctx.log(&format!(
            "stage 3 shaders: {} free: the new library takes the place of the old one before the framework is made",
            gib_text(free as f64)
        ));
        put_in_place(ctx, made, pack, marker).map(|()| pack.to_path_buf())
    } else {
        let staged = work.join(STAGED);
        rmtree(&staged);
        fs::create_dir_all(work)
            .and_then(|()| write_atomic(&work.join(KEPT_SPLIT), utc_now_iso().as_bytes()))
            .and_then(|()| fs::rename(made, &staged))
            .map(|()| {
                ctx.staged_library = true;
                ctx.log("stage 3 shaders: the new library waits for the framework (stage 4): the game keeps the one it has until then");
                staged
            })
    };
    put.map_err(|e| {
        rmtree(made);
        let why = format!("the pack could not be installed: {e}");
        ctx.log(&format!("stage 3 shaders: [RED] {why}"));
        PipelineError::failed(why)
    })
}

/// `made` (a pack, or the [`STAGED_NONE`] that says the game has no shader any more) becomes what the game has, in the place of its library and its marker
fn put_in_place(ctx: &Ctx, made: &Path, pack: &Path, marker: &Path) -> std::io::Result<()> {
    if is_file(&made.join(STAGED_NONE)) {
        fs::rename(made.join(STAGED_NONE), marker)?;
        rmtree(pack); // the library an earlier split made: the marker says from here on that it is not this game's
        rmtree(made);
        return Ok(());
    }
    let chain = ctx.cfg.get_or("shader_chain", "");
    let of_other_chains = other_chain_libraries(pack, chain);
    install_pack(made, pack)?;
    let _ = fs::remove_file(marker);
    for name in of_other_chains {
        ctx.log(&format!(
            "stage 3 shaders: {name} removed (chain {}, this host takes {chain})",
            name[2..].split('.').next().unwrap_or("")
        ));
    }
    Ok(())
}

/// Stage 4 is done: what stage 3 staged ([`STAGED`]) becomes the game's library, with what goes with a pack in place (the OpenGL shaders beside it, the sheet's draw-wait default).
/// Nothing when stage 3 staged nothing. `Err`: the old library is still the game's, and is not the one of the framework just made.
pub fn commit_library(ctx: &mut Ctx) -> Result<()> {
    if !std::mem::take(&mut ctx.staged_library) {
        return Ok(());
    }
    let Some(tid) = ctx.title_id() else {
        return Ok(());
    };
    let pack = ctx.shader_packs.join(&tid);
    let work = with_ext_dir(&ctx.shader_packs, &format!("{tid}.work"));
    put_in_place(ctx, &work.join(STAGED), &pack, &with_ext(&pack, ".none"))
        .map_err(|e| PipelineError::failed(format!("the pack could not be installed: {e}")))?;
    drop_previous_library(&work);
    if is_dir(&pack) {
        ctx.log(&format!(
            "stage 3 shaders: the new library is in place in Documents/shaders/{tid}"
        ));
        gl_from_game(ctx);
        crate::settings::sync_launcher_pso_nowait(ctx, &tid);
    }
    Ok(())
}

/// [`commit_library`] for a stage 3 that no stage 4 follows; the pack where it is now
fn commit_now(ctx: &mut Ctx, built: Option<PathBuf>) -> Result<Option<PathBuf>> {
    if !ctx.staged_library {
        return Ok(built);
    }
    commit_library(ctx)?;
    Ok(built.and_then(|_| Some(ctx.shader_packs.join(ctx.title_id()?))))
}

/// An NVN game that also draws through OpenGL (crate::glcapture): its GLSL is in `main`, still there at build time, so `gl/` is made before the first boot
fn gl_from_game(ctx: &Ctx) {
    let exe_dir = ctx.cfg.get_or("exe_dir", "");
    if let (Some(tid), false) = (ctx.title_id(), exe_dir.is_empty()) {
        crate::glcapture::from_game(ctx, &tid, &Path::new(exe_dir).join("main"));
    }
}

/// The pack could not be put together (a full disk): the library that took the build, with its digests table, waits in `<work>/prev`, where the next build takes its shaders from. It
/// went back to `<work>/out`, which the next build empties first (G-1.6). The split is kept as after a build that found no room, and not as one the OS ended.
fn keep_failed_library(work: &Path, tmp: &Path, out: &Path, chain: &str) {
    let prev = work.join(PREV_LIBRARY);
    rmtree(&prev);
    let kept = fs::create_dir_all(&prev).is_ok()
        && [library_file(chain), digests_file(chain)].iter().all(|n| {
            [tmp, out]
                .iter()
                .any(|from| fs::rename(from.join(n), prev.join(n)).is_ok())
        });
    if !kept {
        rmtree(&prev); // without its table no build can take anything from it
    }
    rmtree(out);
    let _ = write_atomic(&work.join(KEPT_SPLIT), utc_now_iso().as_bytes());
}

/// A finished build with a kept cache (`shader_cache_keep=1`): the work folder keeps the split only (`pkg/`, `tables/`, `split.ok`, `resume.json`) and the
/// `KEPT_SPLIT` marker, so the next build of the same inputs does not read the game's shaders again (`ShaderResume::split_done`).
fn keep_split_only(ctx: &Ctx, work: &Path) {
    let keep = ["pkg", "tables", ShaderResume::OK, ShaderResume::FILE];
    if !keep.iter().all(|n| exists(&work.join(n))) {
        rmtree(work); // no whole split in it (a build whose split was not marked): nothing to keep
        return;
    }
    // which readers the split used (`split_record_path`) stays too: the next library's `pack.txt` says it again
    let record = crate::adapters::split_record_path(&work.join("tables"));
    for name in list_names(work) {
        if !keep.contains(&name.as_str()) && work.join(&name) != record {
            remove_path(&work.join(name));
        }
    }
    match write_atomic(&work.join(KEPT_SPLIT), utc_now_iso().as_bytes()) {
        Ok(()) => ctx.log(&format!(
            "shader split: {} kept after the build ({}): the next build of the same game does not read its shaders again",
            work.display(),
            gib_text(folder_bytes(work) as f64)
        )),
        Err(e) => {
            ctx.log(&format!("shader split: could not be kept ({e})"));
            rmtree(work);
        }
    }
}

/// A work folder an earlier run left: anything in it but the previous library (B6), which an earlier app put there before any build started
fn work_left_behind(work: &Path) -> bool {
    is_dir(work) && list_names(work).iter().any(|n| n != PREV_LIBRARY)
}

/// B6: hard links of the previous library (`src`: `<work>/prev`, or the pack in place when it is rebuilt) in `<out>/prev/`, where the build looks for it; a symlink where a hard link
/// cannot be made. Returns the library's size.
fn link_previous_library(src: &Path, out: &Path, chain: &str) -> Option<u64> {
    let dst = out.join(PREV_LIBRARY);
    rmtree(&dst);
    fs::create_dir_all(&dst).ok()?;
    for n in [library_file(chain), digests_file(chain)] {
        let (a, b) = (src.join(&n), dst.join(&n));
        if fs::hard_link(&a, &b).is_err() && std::os::unix::fs::symlink(&a, &b).is_err() {
            rmtree(&dst);
            return None;
        }
    }
    fs::metadata(src.join(library_file(chain)))
        .ok()
        .map(|m| m.len())
}

/// B6: the line about the previous library, from what the build left beside it (`PREV_REUSE`); `None` when the build did not get that far
fn previous_library_line(out: &Path) -> Option<String> {
    let text = read_text(&out.join(PREV_LIBRARY).join(PREV_REUSE)).ok()?;
    let rows: BTreeMap<&str, &str> = text.lines().filter_map(|l| l.split_once('\t')).collect();
    let state = rows.get("state").copied().unwrap_or("");
    if state != "used" {
        return Some(format!(
            "stage 3 shaders: the previous library was {state}: every shader is translated or restored from the shader cache"
        ));
    }
    Some(format!(
        "stage 3 shaders: {} of {} shaders taken from the previous library (unchanged since it was built; it held {})",
        rows.get("hits").copied().unwrap_or("0"),
        rows.get("looked").copied().unwrap_or("0"),
        rows.get("entries").copied().unwrap_or("0")
    ))
}

/// B2: the translator's and SPIRV-Cross's calls and the time spent in them, summed over the build's threads (inside the memory/thermal gate: a wait there is not counted)
#[derive(Default)]
struct ToolClock {
    xlate_calls: std::sync::atomic::AtomicU64,
    xlate_ns: std::sync::atomic::AtomicU64,
    cross_calls: std::sync::atomic::AtomicU64,
    cross_ns: std::sync::atomic::AtomicU64,
}

impl ToolClock {
    fn wrap(self: &Arc<Self>, tools: &ShaderTools) -> ShaderTools {
        let timed = |f: &crate::adapters::ToolFn, xlate: bool| -> crate::adapters::ToolFn {
            let (f, clock) = (f.clone(), self.clone());
            Arc::new(move |argv: &[String]| {
                let t = Instant::now();
                let r = f(argv);
                let ns = t.elapsed().as_nanos() as u64;
                let (calls, total) = if xlate {
                    (&clock.xlate_calls, &clock.xlate_ns)
                } else {
                    (&clock.cross_calls, &clock.cross_ns)
                };
                calls.fetch_add(1, Ordering::Relaxed);
                total.fetch_add(ns, Ordering::Relaxed);
                r
            })
        };
        let xlate_mem = tools.xlate_mem.as_ref().map(|f| {
            let (f, clock) = (f.clone(), self.clone());
            Arc::new(move |job: &str, codes: &[(&str, &[u8])]| {
                let t = Instant::now();
                let r = f(job, codes);
                clock.xlate_calls.fetch_add(1, Ordering::Relaxed);
                clock
                    .xlate_ns
                    .fetch_add(t.elapsed().as_nanos() as u64, Ordering::Relaxed);
                r
            }) as crate::adapters::XlateMemFn
        });
        let spirv_cross_mem = tools.spirv_cross_mem.as_ref().map(|f| {
            let (f, clock) = (f.clone(), self.clone());
            Arc::new(move |spv: &[u8], argv: &[String]| {
                let t = Instant::now();
                let r = f(spv, argv);
                clock.cross_calls.fetch_add(1, Ordering::Relaxed);
                clock
                    .cross_ns
                    .fetch_add(t.elapsed().as_nanos() as u64, Ordering::Relaxed);
                r
            }) as crate::adapters::SpvcMemFn
        });
        ShaderTools {
            xlate: timed(&tools.xlate, true),
            spirv_cross: timed(&tools.spirv_cross, false),
            glslang: tools.glslang.clone(), // GL games only: not counted in B2's two tool clocks
            xlate_mem,
            spirv_cross_mem,
        }
    }
}

/// B2: the process's user and system CPU seconds (`getrusage(RUSAGE_SELF)`: every thread, the in-process translator's too)
#[allow(unsafe_code)]
fn cpu_seconds() -> Option<(f64, f64)> {
    // SAFETY: `ru` is a zeroed rusage that getrusage fills; nothing else is read or written
    let ru = unsafe {
        let mut ru: libc::rusage = std::mem::zeroed();
        if libc::getrusage(libc::RUSAGE_SELF, &mut ru) != 0 {
            return None;
        }
        ru
    };
    let s = |t: libc::timeval| t.tv_sec as f64 + t.tv_usec as f64 / 1e6;
    Some((s(ru.ru_utime), s(ru.ru_stime)))
}

/// What the free-space gate says of a build (`room_for_build`)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Room {
    Fits,
    /// only with the room of the old libraries
    WithoutTheOld,
    TooLittle,
}

/// The free-space gate: a build that needs `need` bytes, `have` free (-1: unknown, the gate is skipped), `old` more in the libraries it replaces. Those stay until the new one is in
/// place, the game is played with them if the build is stopped or refused: they go only when the build fits thanks to their room, never when it would not fit even then.
fn room_for_build(have: i64, need: u64, old: u64) -> Room {
    match u64::try_from(have) {
        Ok(have) if have >= need => Room::Fits,
        Ok(have) if have.saturating_add(old) >= need => Room::WithoutTheOld,
        Ok(_) => Room::TooLittle,
        Err(_) => Room::Fits,
    }
}

/// `"shader cache: single-file CAS holds 1234 entries, 0.50 GiB"` -> `Some(1234)`
fn parse_single_file_cas_line(line: &str) -> Option<u64> {
    let rest = line.strip_prefix("shader cache: single-file CAS holds ")?;
    let (n, _) = rest.split_once(" entries")?;
    n.trim().parse().ok()
}

/// `"shader cache: hit 12, rebuilt 300"` (the build's summary line) -> (12, 300)
fn parse_cache_line(line: &str) -> Option<(u64, u64)> {
    let rest = line.strip_prefix("shader cache: hit ")?;
    let (h, r) = rest.split_once(", rebuilt ")?;
    Some((h.trim().parse().ok()?, r.trim().parse().ok()?))
}

/// `"air emit: 12 .metallib (...), 34 .metal fallback; top fallbacks: a=1, b=2"` -> `(12, 34, Some("a=1, b=2"))`
fn parse_air_emit_line(line: &str) -> Option<(u64, u64, Option<String>)> {
    let rest = line.strip_prefix("air emit: ")?;
    let (emitted_s, after_emitted) = rest.split_once(" .metallib")?;
    let emitted = emitted_s.trim().parse().ok()?;
    let after_comma = after_emitted.split_once("), ")?.1;
    let (fallback_s, tail) = after_comma.split_once(" .metal fallback")?;
    let fallback = fallback_s.trim().parse().ok()?;
    let top = tail
        .strip_prefix("; top fallbacks: ")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    Some((emitted, fallback, top))
}

pub fn build_shaders_on_device(ctx: &mut Ctx) -> Option<PathBuf> {
    build_shaders(ctx).ok().flatten()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShaderBuildMode {
    Build,
    BootOnly,
}

/// A pack the host can draw with, whatever made it. A GL / Vulkan one of an earlier layer version is: the version follows this app's own sources, and a game already installed has no
/// ExeFS left to make another from, so asking for the current one refused every such game after an app update. A build with the game's files at hand makes the new one.
fn has_playable_pack(pack: &Path, lib_names: &[String]) -> bool {
    crate::layers::layer_of(pack).is_some()
        || (list_names(pack).iter().any(|n| lib_names.contains(n))
            && map_has_rows(&pack.join("shader_map.tsv")))
}

/// Ensures a shader library is present for `boot_only`: if a playable pack of the host's chain (including a fast-boot partial pack, or a pack built under earlier split/DLC/AIR settings) is
/// already on disk, it is topped up and used directly without attempting a rebuild (the game's ExeFS is typically removed after build). Only when no playable pack exists does it fall back to
/// building one.
pub fn ensure_shaders_for_boot(ctx: &mut Ctx) -> Result<Option<PathBuf>> {
    build_shaders_with_mode(ctx, ShaderBuildMode::BootOnly)
}

/// `build_shaders_on_device`, with a failure told apart: `Ok(None)` there is nothing to build (no chain in the config, `shader_build=0`, a game whose split
/// finds no shader) or a stop ended the stage, `Err` the game was to get a library and has none. The chain goes on after an `Err` too; it counts as a failed
/// stage 3.
pub fn build_shaders(ctx: &mut Ctx) -> Result<Option<PathBuf>> {
    let built = build_shaders_with_mode(ctx, ShaderBuildMode::Build)?;
    commit_now(ctx, built)
}

fn build_shaders_with_mode(ctx: &mut Ctx, mode: ShaderBuildMode) -> Result<Option<PathBuf>> {
    ctx.staged_library = false;
    let r = nvn_library(ctx, mode);
    if matches!(r, Ok(Some(_))) && !ctx.staged_library {
        gl_from_game(ctx);
    }
    r
}

fn nvn_library(ctx: &mut Ctx, mode: ShaderBuildMode) -> Result<Option<PathBuf>> {
    let tid = ctx.title_id();
    let chain = ctx.cfg.get_or("shader_chain", "").to_string();
    let Some(tid) = tid.filter(|t| !chain.is_empty() && is_valid_title_id(t)) else {
        ctx.log("stage 3 shaders: no title id or no host chain in the config -- not built on this device");
        return Ok(None);
    };
    let pack = ctx.shader_packs.join(&tid);
    let work = with_ext_dir(&ctx.shader_packs, &format!("{tid}.work"));
    if let Some(what) = recover_pack(&pack) {
        ctx.log(&format!("stage 3 shaders: {what}"));
    }
    crate::shaderpack::install_shader_packs_for_build(ctx, mode == ShaderBuildMode::Build); // an imported pack is used, never rebuilt and then overwritten
    let none_marker = with_ext(&pack, ".none");
    let dlc = aoc_images(ctx, &tid);
    let dlc_sig = dlc_signature(&dlc);
    let split_ver = split_version(ctx);
    let lib_names = [format!("b-{chain}.img"), format!("b-{chain}")];
    if mode == ShaderBuildMode::BootOnly {
        if is_file(&none_marker) {
            let t = read_text(&none_marker).unwrap_or_default();
            ctx.log(&format!(
                "stage 3 shaders: {tid} holds no shader this split reads ({}) -- not tried again",
                t.trim()
            ));
            if !work_left_behind(&work) {
                drop_previous_library(&work);
            }
            return Ok(None);
        }
        if has_playable_pack(&pack, &lib_names) {
            if let Some((built, total)) = partial_pack(&pack) {
                ctx.log(&format!(
                    "stage 3 shaders: Documents/shaders/{tid} holds a fast-boot partial library ({built} of {total} shaders) of chain {chain} -- using it for boot"
                ));
            } else if let Some(api) = crate::layers::layer_of(&pack) {
                ctx.log(&format!(
                    "stage 3 shaders: Documents/shaders/{tid} already holds its {api} layer library -- nothing to build{}",
                    if crate::layers::current(&pack, &layer_version(ctx)).is_some() {
                        ""
                    } else {
                        // both hosts of today read every table since ABI 2 (hle_gl.m sh_read_abi); one that would not draws nothing, and this line says what to do
                        " (made by an earlier version of this app: if the game stays black, build it again)"
                    }
                ));
            } else {
                ctx.log(&format!(
                    "stage 3 shaders: Documents/shaders/{tid} already holds a library of chain {chain} -- nothing to build"
                ));
            }
            top_up_pack(ctx, &tid, &pack);
            if !work_left_behind(&work) {
                drop_previous_library(&work); // else a build the player goes on with later takes its shaders from it
            }
            return Ok(Some(pack));
        }
    }
    let can_rebuild = ctx.cfg.get_or("shader_build", "1") != "0";
    // C2-C-2.12: a marker or a pack that is out of date stays where it is until what replaces it is written: the game is played as it was if this build is cancelled, killed or refused
    let mut stale_marker = false;
    if can_rebuild && is_file(&none_marker) {
        let t = read_text(&none_marker).unwrap_or_default();
        match marker_verdict(ctx, &tid, &t) {
            SplitVerdict::Current => {}
            SplitVerdict::Unavailable(why) => {
                ctx.log(&format!(
                    "stage 3 shaders: {tid} split check skipped ({why}) -- keeping existing marker"
                ));
            }
            SplitVerdict::Kept(rows) => {
                ctx.log(&format!("stage 3 shaders: {tid} held no shader for an earlier split ({split_ver} now): no reader its files need changed since -- the marker is kept"));
                let _ = write_atomic(&none_marker, with_record_rows(&t, &rows, ' ').as_bytes());
            }
            SplitVerdict::Stale(why) => {
                ctx.log(&format!("stage 3 shaders: {tid} held no shader for another version of the shader split ({why}); this app's is {split_ver} -- split again"));
                stale_marker = true;
            }
        }
    }
    if can_rebuild && !stale_marker && is_file(&none_marker) {
        let t = read_text(&none_marker).unwrap_or_default();
        if !t.contains(&format!("dlc {dlc_sig}\n")) && dlc_sig != "-" {
            ctx.log(&format!("stage 3 shaders: {tid} held no shader without its DLC; DLC {dlc_sig} is installed now -- split again"));
            stale_marker = true;
        }
    }
    if can_rebuild && !stale_marker && is_file(&none_marker) {
        // GL / Vulkan (crate::layers): a marker written before this app could read the game's GLSL / SPIR-V
        let t = read_text(&none_marker).unwrap_or_default();
        if crate::layers::none_marker_misses_layers(&t, &layer_version(ctx)) {
            ctx.log(&format!("stage 3 shaders: {tid} held no NVN shader; this app also reads GL / Vulkan shaders -- split again"));
            stale_marker = true;
        }
    }
    if can_rebuild && !stale_marker && is_file(&none_marker) {
        let t = read_text(&none_marker).unwrap_or_default();
        if let Some(why) = none_marker_stale_inputs(ctx, &t) {
            ctx.log(&format!(
                "stage 3 shaders: {tid} held no shader before an update ({why}) -- split again"
            ));
            stale_marker = true;
        }
    }
    if can_rebuild
        && !stale_marker
        && is_file(&none_marker)
        && crate::layers::named_by_profile(ctx, &tid, &layer_version(ctx)).is_some()
    {
        // written before the profile named the layer: with a name, a build makes the layer's library or fails, it never says « none »
        ctx.log(&format!("stage 3 shaders: {tid} held no shader; its profile now says the game draws through Vulkan or OpenGL -- built for that layer"));
        stale_marker = true;
    }
    if !stale_marker && is_file(&none_marker) {
        let t = read_text(&none_marker).unwrap_or_default();
        ctx.log(&format!(
            "stage 3 shaders: {tid} holds no shader this split reads ({}) -- not tried again",
            t.trim()
        ));
        drop_previous_library(&work);
        return Ok(None);
    }
    let staged = work.join(STAGED);
    let paused_done = is_file(&work.join(PAUSED_DONE)); // the library is what this build was to make, partial or not: it goes on to its framework
    if mode == ShaderBuildMode::Build
        && is_dir(&staged)
        && !library_is_current(ctx, &tid, &pack, &chain, &dlc_sig, false)
        && (if can_rebuild {
            library_is_current(ctx, &tid, &staged, &chain, &dlc_sig, paused_done)
        } else {
            has_playable_pack(&staged, &lib_names)
        })
    {
        ctx.log(&format!("stage 3 shaders: the library of {tid} was made by the build this one follows, which ended before its framework was there -- nothing to build"));
        top_up_pack(ctx, &tid, &staged);
        end_pause_mark(ctx, &work);
        let _ = fs::remove_file(crate::shaderpack::failed_marker_path(
            &ctx.docs.shader_cache(),
            &tid,
        ));
        ctx.staged_library = true;
        return Ok(Some(staged));
    }
    let mut needs_rebuild = false;
    if can_rebuild {
        match pack_verdict(ctx, &tid, &pack) {
            None | Some(SplitVerdict::Current) => {}
            Some(SplitVerdict::Unavailable(why)) => {
                ctx.log(&format!(
                    "stage 3 shaders: Documents/shaders/{tid}: split check skipped ({why}) -- keeping existing library"
                ));
            }
            Some(SplitVerdict::Kept(rows)) => {
                ctx.log(&format!("stage 3 shaders: Documents/shaders/{tid}: the readers of the shader split changed since it was split, none its game needs -- kept"));
                let txt = pack.join("pack.txt");
                let t = read_text(&txt).unwrap_or_default();
                if let Err(e) = write_atomic(&txt, with_record_rows(&t, &rows, '\t').as_bytes()) {
                    ctx.log(&format!(
                        "stage 3 shaders: could not update {}: {e} (looked at again next run)",
                        txt.display()
                    ));
                }
            }
            Some(SplitVerdict::Stale(why)) => {
                ctx.log(&format!(
                    "stage 3 shaders: Documents/shaders/{tid} was {why}: it may miss shaders this version finds -- built again"
                ));
                needs_rebuild = true;
            }
        }
        if !needs_rebuild && let Some((had, want)) = stale_dlc(&pack, &dlc_sig) {
            ctx.log(&format!("stage 3 shaders: Documents/shaders/{tid} was split with DLC {had}, installed now {want}: split again so the DLC's own shaders are translated too"));
            needs_rebuild = true;
        }
        if !needs_rebuild && let Some(why) = stale_inputs(ctx, &pack) {
            ctx.log(&format!("stage 3 shaders: Documents/shaders/{tid} is stale for updated game files ({why}): rebuilding"));
            needs_rebuild = true;
        }
        if !needs_rebuild && let Some(why) = stale_air_emit(ctx, &pack) {
            let into = if crate::shaderpack::air_emit_wanted(ctx) {
                "into .metallib"
            } else {
                "as .metal"
            };
            ctx.log(&format!("stage 3 shaders: Documents/shaders/{tid} is stale for AIR ({why}): rebuilding {into}"));
            needs_rebuild = true;
        }
        if !needs_rebuild && let Some(why) = stale_build_options(ctx, &pack) {
            ctx.log(&format!("stage 3 shaders: Documents/shaders/{tid} is stale for build options ({why}): rebuilding"));
            needs_rebuild = true;
        }
        if !needs_rebuild
            && let Some(why) = stale_first_sample_kill(ctx, &tid, &pack)
                .or_else(|| stale_key_skip(ctx, &tid, &pack))
        {
            ctx.log(&format!("stage 3 shaders: Documents/shaders/{tid} is stale for the game's profile ({why}): rebuilding"));
            needs_rebuild = true;
        }
        if !needs_rebuild && wrong_api(ctx, &tid, &pack) {
            ctx.log(&format!("stage 3 shaders: Documents/shaders/{tid} does not hold the shaders of the layer (Vulkan or OpenGL) the profile says the game draws through: built again for it"));
            needs_rebuild = true;
        }
        if needs_rebuild {
            ctx.log(&format!("stage 3 shaders: Documents/shaders/{tid} stays in place until the new library is installed: the game keeps it if this build does not finish"));
        }
    }
    if !needs_rebuild && let Some(api) = crate::layers::current(&pack, &layer_version(ctx)) {
        // GL / Vulkan (crate::layers)
        drop_stale_marker(&none_marker, stale_marker);
        drop_previous_library(&work);
        end_pause_mark(ctx, &work);
        drop_stale_resume_work(ctx, mode, &work);
        let _ = fs::remove_file(crate::shaderpack::failed_marker_path(
            &ctx.docs.shader_cache(),
            &tid,
        ));
        ctx.log(&format!("stage 3 shaders: Documents/shaders/{tid} already holds its {api} layer library -- nothing to build"));
        return Ok(Some(pack));
    }
    // a fast-boot PARTIAL library (`pack.txt` `partial 1`) is playable but not finished: this build completes it (the shaders it holds come from it and from the kept cache), unless the app
    // does not build on this device (`shader_build=0`), where there is nothing to complete it with
    let partial = partial_pack(&pack).filter(|_| can_rebuild && !needs_rebuild && !paused_done);
    let complete_partial = partial.is_some();
    if let Some((built, total)) = &partial
        && list_names(&pack).iter().any(|n| lib_names.contains(n))
    {
        ctx.log(&format!("stage 3 shaders: Documents/shaders/{tid} holds a fast-boot PARTIAL library ({built} of {total} shaders, pack.txt partial 1): this build completes it, every shader of the game; those it holds are taken from it and from the cache"));
    }
    if !needs_rebuild
        && !complete_partial
        && list_names(&pack).iter().any(|n| lib_names.contains(n))
        && map_has_rows(&pack.join("shader_map.tsv"))
    {
        drop_stale_marker(&none_marker, stale_marker);
        ctx.log(&format!("stage 3 shaders: Documents/shaders/{tid} already holds a library of chain {chain} -- nothing to build"));
        write_stage(
            &ctx.docs,
            3,
            5,
            &format!("shaders: the library for {tid} is already here"),
            Some(&*ctx.log),
        );
        top_up_pack(ctx, &tid, &pack); // a pack built before the app carried the game's small input tables (pso_manifest.tsv, ...) gets them now
        drop_previous_library(&work);
        end_pause_mark(ctx, &work);
        drop_stale_resume_work(ctx, mode, &work);
        let _ = fs::remove_file(crate::shaderpack::failed_marker_path(
            &ctx.docs.shader_cache(),
            &tid,
        ));
        return Ok(Some(pack));
    }
    if ctx.cfg.get_or("shader_build", "1") == "0" {
        ctx.log("stage 3 shaders: shader_build=0 -- not built on this device");
        drop_previous_library(&work);
        return Ok(None);
    }
    let romfs = PathBuf::from(ctx.cfg.get_or("romfs", ""));
    let main_nso = Path::new(ctx.cfg.get_or("exe_dir", "")).join("main");
    let derived = crate::profile::table_dir(ctx, &tid); // the derived table, or the engine's own for a registered game
    let mut missing: Vec<String> = [&romfs, &main_nso]
        .into_iter()
        .filter(|p| !p.exists())
        .map(|p| p.display().to_string())
        .collect();
    if derived.is_none() {
        missing.push(format!("a profile table for {tid}"));
    }
    if mode == ShaderBuildMode::BootOnly
        && let Some(why) = another_games_exefs(ctx, &tid)
    {
        ctx.log(&format!("stage 3 shaders: [RED] {why}"));
        return Err(PipelineError::failed(why));
    }
    if !missing.is_empty() {
        let mut why = format!(
            "cannot build on this device, missing {}",
            missing.join(", ")
        );
        if !main_nso.exists() {
            // an exported game (« sans les shaders »): it carries the rewritten modules, never the game's original ExeFS the translation reads, so it cannot build its library
            why.push_str(&format!(
                " (an exported game does not translate its shaders: put {tid}{SHADER_PACK_SUFFIX}, made by iBuilderNX, in this app's Documents)"
            ));
        }
        ctx.log(&format!("stage 3 shaders: [RED] {why}"));
        return Err(PipelineError::failed(why));
    }
    let derived = derived.unwrap();
    rmtree(&with_ext(&pack, ".part")); // a pack an earlier run was killed while installing: never a valid one, and it holds a whole library's room
    rmtree(&work.join("out")); // a killed build's temp output: nothing in it is kept, and it can hold gigabytes
    // read once: the switch may be turned while the build runs, and what it was made with is what is recorded
    let shader_carve = crate::shaderpack::shader_carve_wanted(ctx);
    let make_resume = |ctx: &Ctx| {
        // the readers' revisions too: a work folder an older build left is not resumed by one whose readers changed (its memoised jobs would mix two splits)
        let mut split_ident = match ctx
            .adapters
            .shaders
            .as_ref()
            .and_then(|b| b.split_revisions())
        {
            Some(r) => {
                let mut v = split_ver.clone();
                for x in &r.readers {
                    v.push_str(&format!(" {}={}", x.name, x.rev));
                }
                v
            }
            None => split_ver.clone(),
        };
        // and what the game compiled while it was played: only the split reads it (`/glslc_capture/`), and a split kept from before it has none of it
        for p in captures_fingerprint(ctx)
            .split(';')
            .filter(|p| *p != "-" && !p.starts_with("vk:"))
        {
            split_ident.push_str(&format!(" {p}"));
        }
        if shader_carve {
            split_ident.push_str(" shader_carve=1"); // another search of the same files: a split kept from without it has not what this one finds
        }
        let sig = shader_work_signature(
            &split_ident,
            &tid,
            &chain,
            &dlc,
            &romfs,
            &main_nso,
            Some(&derived),
        );
        // an app that carried the seed lists signed its paused builds with the game's own: the same list, downloaded since, says it is the same build. The list never signs a new
        // one (the split does not read it): it may arrive between a pause and the resume.
        let earlier = crate::seedstore::once_bundled(ctx, &tid, &derived).map(|list| {
            work_signature_with(
                &split_ident,
                &tid,
                &chain,
                &dlc,
                &romfs,
                &main_nso,
                Some(&derived),
                Some(list),
            )
        });
        ShaderResume::new(&work, &sig).or_signed(earlier)
    };
    let mut need = (ctx.cfg.int_or("shader_free_gib", 8).max(0) as u64).saturating_mul(1 << 30); // ~4.4 GB of work at the peak + the 2.2 GB library (Grizzy) + margin
    let reuse_expected = !complete_partial
        && has_library_and_table(&pack, &chain)
        && stale_air_emit(ctx, &pack).is_none()
        && stale_build_options(ctx, &pack).is_none();
    if !complete_partial && has_library_and_table(&pack, &chain) && partial_pack(&pack).is_none() {
        let disk_bytes = fs::metadata(pack.join(library_file(&chain)))
            .map(|m| m.len())
            .unwrap_or(0);
        let plain_bytes = read_text(&pack.join("pack.txt"))
            .ok()
            .and_then(|t| {
                pack_rows(&t)
                    .get(LIB_PLAIN_BYTES)
                    .and_then(|v| v.parse().ok())
            })
            .unwrap_or(0);
        let lib_bytes = disk_bytes.max(plain_bytes);
        if lib_bytes > 0 {
            let bounded = lib_bytes.saturating_mul(2).saturating_add(2 << 30);
            if bounded < need {
                ctx.log(&format!(
                    "stage 3 shaders: space gate bounded from {} to {} for existing {} library (reuse kept)",
                    gib_text(need as f64),
                    gib_text(bounded as f64),
                    gib_text(lib_bytes as f64)
                ));
                need = bounded;
            }
        }
    }
    // The gate counts Apple's "important usage" capacity (iOS purges for a user-initiated task), not the strict `statvfs` value, which refused builds that fit
    // (24 GB said where Settings says over 100). Both are logged. `free_bytes` falls back to the strict one; -1 when neither can be read, and the gate is
    // skipped.
    let have = crate::sys::free_bytes(ctx.docs.root());
    if let Some(imp) = crate::sys::free_bytes_important(ctx.docs.root()) {
        let gb = |b: i64| b as f64 / (1u64 << 30) as f64;
        ctx.log(&format!(
            "stage 3 shaders: free: {:.1} GB for important use, {:.1} GB without purgeable space",
            gb(imp),
            gb(crate::sys::free_bytes_strict(ctx.docs.root()).max(0))
        ));
    }
    let mut resume_checked: Option<ShaderResume> = None;
    let work_bytes =
        if need > 0 && have >= 0 && (have as u64) < need && is_file(&work.join(ShaderResume::FILE))
        {
            let r = make_resume(ctx);
            let kept = r.matches_existing();
            resume_checked = Some(r);
            if kept { resumed_work_bytes(&work) } else { 0 }
        } else {
            0
        };
    let have_for_gate = if have >= 0 {
        have.saturating_add(i64::try_from(work_bytes).unwrap_or(i64::MAX))
    } else {
        have
    };
    let old = old_libraries(&pack, &work, &chain, !complete_partial && !reuse_expected);
    let old_bytes = old.iter().fold(0u64, |sum, l| sum.saturating_add(l.1));
    let room = room_for_build(have_for_gate, need, old_bytes);
    if room == Room::TooLittle {
        let why = format!(
            "{:.1} GB free, the translation needs about {} GB",
            have as f64 / (1u64 << 30) as f64,
            need >> 30
        );
        ctx.log(&format!("stage 3 shaders: [RED] {why} -- free some space (Files app: old games, Documents/shaders/<id> of games you no longer play) and run again: what this game had is kept"));
        return Err(PipelineError::failed(why));
    }
    let (Some(backend), Some(tools)) = (ctx.adapters.shaders.clone(), ctx.adapters.tools.clone())
    else {
        let why = "no shader backend or no translator tools in this build";
        ctx.log(&format!(
            "stage 3 shaders: [RED] {why} -- not built on this device"
        ));
        return Err(PipelineError::failed(why));
    };
    // the backend builds libraries of the chain it implements, and stamps them with it: a host of another chain would accept them by that stamp and read them wrong, so stage 3 stops
    // here, by name, before the split (the backend refuses such a build itself too)
    if let Some(own) = backend.shader_chain()
        && own != chain
    {
        let why = format!(
            "this app's stage 3 builds shader chain {own}, the host expects {chain}: a library built here would not be this host's"
        );
        ctx.log(&format!(
            "stage 3 shaders: [RED] {why} -- not built on this device (an app and a host of the same engine are needed)"
        ));
        return Err(PipelineError::failed(why));
    }
    // a DirectArchive image (DMROMFS2) is read through its sidecar from here on (the split, the GL / Vulkan layer); one that cannot be stops stage 3 by name
    if let Err(e) = prepare_romfs(ctx) {
        ctx.log(&format!("stage 3 shaders: [RED] {e}"));
        return Err(e);
    }
    ctx.thermal.set_log(ctx.log.clone());
    let gate = Arc::new(ShaderMemoryGate::new(
        ctx.mem.clone(),
        ctx.log.clone(),
        Some(ctx.thermal.clone()),
        ctx.clock.clone(),
    ));
    let clock = Arc::new(ToolClock::default());
    let gated = clock.wrap(&tools).gated(&gate); // timed inside the gate: what the tools took, not what the gate held them back
    let cpus = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    let shader_jobs = ctx.cfg.int_or("shader_jobs", 0).clamp(0, 256); // a negative or absurd value is not a thread count
    let auto_jobs = if cfg!(target_os = "macos") {
        crate::sys::qos::perf_core_count().max(6).min(cpus)
    } else {
        cpus.clamp(2, 6)
    };
    let mut jobs = if shader_jobs != 0 {
        shader_jobs as usize
    } else {
        auto_jobs
    };
    let (parallel, why) = shader_parallelism(ctx);
    let mut build_jobs = jobs;
    if parallel && shader_jobs == 0 {
        build_jobs = auto_jobs; // an explicit shader_jobs in the config still wins
    } else if !parallel && shader_jobs == 0 {
        build_jobs = 1;
    }
    // A work folder left behind is a translation that never finished: the process ended under it (iOS ended the app at 938 of 21,990 shaders on 2026-11-18, a memory kill: no signal in the
    // chain log). This one takes no chance. What that run finished is kept (ShaderResume): the same inputs resume, anything partial is done again.
    let stopped_marker = work.join(STOPPED_BY_USER);
    let kept_marker = work.join(KEPT_SPLIT);
    let by_user = is_file(&stopped_marker);
    let kept_split = is_file(&kept_marker);
    let _ = fs::remove_file(work.join(PAUSED_DONE)); // this build makes a library of its own: the one that was whole when it was paused is not taken
    let user_stopped = by_user || kept_split;
    let left_behind = work_left_behind(&work) && !user_stopped; // a build a person stopped is not one the OS ended
    // A resume after ONE kill keeps half its threads (at least 2): the kill is as often the background time or a crash as memory, and the memory gate below
    // still lowers the count when memory is short. Killed twice in a row it is 1 thread. A person's stop resets the count.
    let killed_path = work.join(KILLED_RUNS);
    if user_stopped {
        let _ = fs::remove_file(&killed_path);
    }
    if left_behind {
        let killed = fs::read_to_string(&killed_path)
            .ok()
            .and_then(|t| t.trim().parse::<u32>().ok())
            .unwrap_or(0)
            + 1;
        let _ = write_atomic(&killed_path, killed.to_string().as_bytes());
        if shader_jobs == 0 {
            if killed >= 2 {
                build_jobs = 1;
                jobs = 1;
                ctx.log(&format!("stage 3 shaders: [ORANGE] the shader build of {tid} was ended {killed} times in a row before it finished (its work folder was still there): this one reads and translates on 1 thread, slower but within memory"));
            } else {
                build_jobs = (build_jobs / 2).max(2);
                jobs = jobs.min(2);
                ctx.log(&format!("stage 3 shaders: [ORANGE] the previous shader build of {tid} never finished (its work folder was still there): this one reads on {jobs} and translates on {build_jobs} threads, half the usual (ended again, the next one uses 1)"));
            }
        }
    }
    if ctx.thermal.gentle() && shader_jobs == 0 {
        ctx.log("stage 3 shaders: Gentle background build mode is on: 1 worker at background QoS (pauses when iPhone gets serious/hot)");
        // the pool keeps its size: `ShaderMemoryGate` lets one worker through while the mode is on, and all of them once it is turned off
    } else if ctx.thermal.read().1 && shader_jobs == 0 {
        // Low performance mode: at most 2 at once
        if std::cmp::max(jobs, build_jobs) > 2 {
            ctx.log("stage 3 shaders: Low performance mode is on: at most 2 jobs at once");
        }
        jobs = jobs.min(2);
        build_jobs = build_jobs.min(2);
    }
    // Reading: a worker can hold a whole archive (South Park: iOS ended the app at 483 of 499 files, the big ones last, six at a time); translating: a few hundred MB each (Grizzy: ended at 938 of 21,990 shaders).
    jobs = shader_jobs_for_memory(jobs, &*ctx.mem, &*ctx.log, 900 * MIB, "reading");
    build_jobs = shader_jobs_for_memory(
        build_jobs,
        &*ctx.mem,
        &*ctx.log,
        SHADER_PER_JOB,
        "translation",
    );
    ctx.log(&format!("stage 3 shaders: parallel shader preparation {why}; the build finishes shaders on {build_jobs} thread{} (Rust threads: no interpreter lock)", if build_jobs == 1 { "" } else { "s" }));
    release_memory("before-shaders", &*ctx.log, &*ctx.mem);
    let mut resume = resume_checked.unwrap_or_else(|| make_resume(ctx));
    let resumed = resume.open();
    if by_user {
        let _ = fs::remove_file(&stopped_marker);
        ctx.log(&format!(
            "stage 3 shaders: the earlier run was stopped by the user: its work {}",
            if resumed { "is continued at full speed (nothing in it was lost: what it finished is not done again)" } else { "is dropped: the game, its DLC or this app changed since" }
        ));
    }
    if kept_split {
        let _ = fs::remove_file(&kept_marker);
        ctx.log(&format!(
            "stage 3 shaders: the earlier build kept its split (shader_cache_keep=1): {}",
            if resumed {
                "the same game, DLC and chain, so the shaders are not read again"
            } else {
                "the game, its DLC or this app changed since, so it is dropped"
            }
        ));
    }
    if left_behind {
        ctx.log(&format!(
            "stage 3 shaders: the earlier run's work {}",
            if resumed {
                "is kept: the same game, DLC and chain, so what it finished is not done again"
            } else {
                "is dropped: the game, its DLC or this app changed since"
            }
        ));
    }
    if ctx.cancelled() {
        keep_work_for_stop(ctx, &work, "before the game's shaders were read");
        return Err(PipelineError::Cancelled);
    }
    ctx.stats.clear();
    ctx.stats.set_int("resumed", resumed as i64);
    ctx.stats.set_int("read_jobs", jobs as i64);
    if let Some(l) = crate::sys::qos::log_line(3) {
        ctx.log(&l);
    }
    ctx.stats.set_int("jobs", build_jobs as i64);
    let t0 = Instant::now();
    write_stage(
        &ctx.docs,
        3,
        5,
        &format!(
            "shaders: reading the game's shaders ({tid}{})",
            if dlc.is_empty() {
                String::new()
            } else {
                format!(" and {} DLC", dlc.len())
            }
        ),
        Some(&*ctx.log),
    );
    if !dlc.is_empty() {
        ctx.log(&format!("stage 3 shaders: the DLC is read with the game ({dlc_sig}): its own shaders get a translation too"));
    }
    let layers_named = crate::layers::named_by_profile(ctx, &tid, &layer_version(ctx)).is_some();
    // the game is played with something: what this build makes waits for its framework ([`STAGED`])
    let staging = mode == ShaderBuildMode::Build && (exists(&pack) || is_file(&none_marker));
    let n: usize;
    {
        let log_arc = ctx.log.clone();
        let mem_arc = ctx.mem.clone();
        let split_log = SplitLog {
            inner: &*log_arc,
            mem: &*mem_arc,
            last: Mutex::new(Instant::now()),
        };
        let mut done = if resumed { resume.split_done() } else { None };
        if done.is_some() {
            let had = work_record_rows(&work).into_iter().collect();
            if let SplitVerdict::Stale(why) =
                readers_verdict(ctx, &tid, &had, SplitVerdict::Current)
            {
                ctx.log(&format!(
                    "stage 3 shaders: the split of the earlier run was {why}: read again"
                ));
                let _ = fs::remove_file(work.join(ShaderResume::OK)); // pkg/ and tables/ are written over
                done = None;
            }
        }
        if layers_named {
            ctx.log("stage 3 shaders: the profile says the game draws through Vulkan or OpenGL: its NVN shaders are not read");
            n = 0;
        } else if let Some(d) = done {
            ctx.log(&format!("stage 3 shaders: the split of the earlier run is complete ({d} shaders): not read again"));
            ctx.stats.set_int("split_reused", 1);
            n = d;
        } else {
            let sibling_roms = discover_sibling_roms(&romfs);
            if !sibling_roms.is_empty() {
                ctx.log(&format!(
                    "stage 3 shaders: {} sibling program RomFS found beside {} (passed as --sibling-roms)",
                    sibling_roms.len(),
                    romfs.display()
                ));
            }
            let (pkg, tables, memo) = (work.join("pkg"), work.join("tables"), resume.jobs_dir());
            let game_dir = ctx.docs.game_dir(&tid);
            let glslc_cap_dir = game_dir.join("glslc_capture");
            let glslc_capture = is_dir(&glslc_cap_dir).then_some(glslc_cap_dir.as_path());
            let glslc_play_game = game_dir.join("glslc_play.json");
            let glslc_play_prof = derived.join("glslc_play.json");
            let glslc_play = if is_file(&glslc_play_game) {
                Some(glslc_play_game.as_path())
            } else if is_file(&glslc_play_prof) {
                Some(glslc_play_prof.as_path())
            } else {
                None
            };
            let format_readers =
                format_readers(ctx).map(|r| (r.docs.to_path_buf(), r.trusted.to_string()));
            let make_req = |oodle: Option<crate::adapters::OodleDecodeFn>,
                            dlc_shaders_optional: bool| SplitRequest {
                romfs: &romfs,
                main_nso: &main_nso,
                pkg_dir: &pkg,
                tables_dir: &tables,
                profile_dir: derived.parent().unwrap_or(Path::new("")),
                game_id: &tid,
                dlc: &dlc,
                sibling_roms: &sibling_roms,
                jobs,
                memo_dir: &memo,
                gate: &gate,
                oodle,
                dlc_shaders_optional,
                glslc_capture,
                glslc_play,
                carve: shader_carve,
                format_readers: format_readers
                    .as_ref()
                    .map(|(docs, trusted)| crate::adapters::FormatReaders { docs, trusted }),
            };
            // the backend decodes Oodle / LZ5 with its built-in decoder first (no game binary, no certificate); the
            // game's own decoder below is only the fallback for what that one could not read
            let first = backend.split(&make_req(None, false), &split_log);
            let dlc_only = matches!(&first, Err(e) if e.to_string().contains(crate::adapters::DLC_MISSES_ONLY));
            // a collection's other programs may be all that needs the game's decoder
            let programs_wait = matches!(&first, Err(e) if is_oodle_split_err(e))
                && sibling_roms.iter().any(|r| program_main(r).is_some());
            let final_res = match first {
                Err(e) if is_oodle_split_err(&e) && ctx.adapters.oodle.is_some() => {
                    let provider = ctx.adapters.oodle.clone().unwrap();
                    ctx.log(&format!("stage 3 shaders: Oodle-compressed shaders the built-in decoder could not read ({e}) — opening game's own Oodle decoder"));
                    let modules_csv = ctx.cfg.modules().join(" ");
                    let session_res: Result<Box<dyn crate::adapters::OodleSession>> = if provider
                        .needs_framework()
                    {
                        // G-5.1: assemble and sign without stamping gameapp.framework yet — stage 3 has not finished
                        match crate::assemble::do_assemble_unstamped(ctx) {
                            Ok((fw, flat)) => {
                                ctx.preassembled = Some((fw.clone(), flat.clone()));
                                // the pre-assembly wrote stage 4's lines (assembling, signing): the reading through the game's decoder that follows is stage 3's, and
                                // the screen stayed on « étape 4 » for all of it (Hogwarts Legacy: minutes) until the translation wrote its own line
                                write_stage(
                                    &ctx.docs,
                                    3,
                                    5,
                                    &format!(
                                        "shaders: reading the game's shaders through its Oodle decoder ({tid})"
                                    ),
                                    Some(&*ctx.log),
                                );
                                if ctx.export_only {
                                    Err(PipelineError::failed(
                                        "Oodle-compressed shaders the built-in decoder could not read require a signing certificate (.p12) in this app to load the game's decoder on iOS -- import your .p12 (or SideStore / LiveContainer 1 tap) in Settings > Certificate and build again",
                                    ))
                                } else {
                                    provider.open(&fw, &flat, &modules_csv, &*ctx.log)
                                }
                            }
                            Err(ae) => Err(ae),
                        }
                    } else {
                        let flat = Path::new(ctx.cfg.get_or("extract_out", "")).join("flat");
                        let patched = crate::rewrite::patched_dir(ctx);
                        let modules = ctx.cfg.modules();
                        crate::assemble::make_flat(&patched, &flat, &modules)
                            .and_then(|_| provider.open(&flat, &flat, &modules_csv, &*ctx.log))
                    };
                    match session_res {
                        Ok(session) => {
                            let res = backend
                                .split(&make_req(Some(session.decode_fn()), false), &split_log);
                            drop(session);
                            res
                        }
                        Err(se) => Err(se),
                    }
                }
                other => other,
            };
            // the game's decoder cannot be had (no certificate) or failed, and only DLC shaders or those of a collection's other programs are at stake: the game is
            // built without them
            let final_res = match final_res {
                Err(e)
                    if (dlc_only || programs_wait) && !ctx.cancelled() && !is_cancelled_err(&e) =>
                {
                    let whose = if dlc_only {
                        "DLC shaders"
                    } else {
                        "shaders of the collection's other programs"
                    };
                    ctx.log(&format!("stage 3 shaders: [RED] no Oodle decoder for some {whose} ({e}): the game is built without them"));
                    match backend.split(&make_req(None, true), &split_log) {
                        // the game itself needs that decoder: say why it could not be had
                        Err(_) if !dlc_only => Err(e),
                        other => other,
                    }
                }
                other => other,
            };
            match final_res {
                Ok(r) => {
                    if r.jobs_reused > 0 {
                        ctx.log(&format!("stage 3 shaders: {} split job(s) came from the earlier run, {} ran now", r.jobs_reused, r.jobs_ran));
                    }
                    ctx.stats.set_int("split_jobs_reused", r.jobs_reused as i64);
                    if r.shaders > 0 {
                        resume.mark_split(r.shaders);
                    }
                    n = r.shaders;
                }
                Err(e) => {
                    if ctx.cancelled() || is_cancelled_err(&e) {
                        ctx.log(&format!("stage 3 shaders: the split ended early ({e})"));
                        keep_work_for_stop(
                            ctx,
                            &work,
                            "during the split (the jobs it finished are in splitjobs/)",
                        );
                        return Err(PipelineError::Cancelled);
                    }
                    ctx.log(&format!("stage 3 shaders: [RED] the split failed: {e}"));
                    rmtree(&work);
                    return Err(PipelineError::failed(format!("the split failed: {e}")));
                }
            }
        }
    }
    resume.drop_split_jobs();
    ctx.stats.set_float("split_s", t0.elapsed().as_secs_f64());
    ctx.stats.set_int("shaders", n as i64);
    release_memory("after-split", &*ctx.log, &*ctx.mem); // the split's buffers go back before the translation starts
    ctx.log(&format!(
        "stage 3 shaders: {n} shaders found in {:.0} s",
        t0.elapsed().as_secs_f64()
    ));
    let record = work_record_rows(&work); // which readers the game needed (the split's record): kept with the library or the marker
    if n == 0 {
        // a stop asked while the game was read: the GL / Vulkan library is a work of its own, and a long one, so it is not started
        if ctx.cancelled() && layer_version(ctx) != "-" {
            keep_work_for_stop(
                ctx,
                &work,
                "after the split, before the GL / Vulkan library",
            );
            return Err(PipelineError::Cancelled);
        }
        // GL / Vulkan (crate::layers): a game that draws through the host's GL or Vulkan layer compiles GLSL / SPIR-V at run time; its layer library is made instead
        let mut programs_failed = false;
        let made = if staging {
            with_ext(&pack, ".layer.part") // removed at the next start if this process ends here (`recover_interrupted_installs`)
        } else {
            pack.clone()
        };
        match crate::layers::try_layers(
            ctx,
            &backend,
            &gated,
            &tid,
            &chain,
            &romfs,
            &main_nso,
            &dlc,
            &dlc_sig,
            &split_ver,
            &record,
            &work,
            build_jobs,
            &made,
            &mut programs_failed,
        ) {
            Ok(Some(p)) => {
                rmtree(&work);
                let p = if staging {
                    stage_library(ctx, &p, &pack, &work, &none_marker)?
                } else {
                    p
                };
                // a pause asked while the library was made let it finish (the backend stops for a cancel only): the build ends paused here, before its framework
                if mode == ShaderBuildMode::Build && ctx.stop_kind() == stop::PAUSE {
                    mark_paused(ctx, &work);
                }
                return Ok(Some(p));
            }
            Err(why) => {
                // a pause keeps the folder that says the build is paused, as everywhere else; a cancel and a failure drop it
                if ctx.stop_kind() == stop::PAUSE {
                    keep_work_for_stop(ctx, &work, "while the GL / Vulkan library was made");
                    return Err(PipelineError::Cancelled);
                }
                rmtree(&work);
                if ctx.cancelled() {
                    return Err(PipelineError::Cancelled);
                }
                // Transient/backend/install failure: do NOT write `.none` so the next run retries instead of permanently skipping GL/Vulkan. An error, not « none »: the game was to get
                // a library and has none, and the build said it had worked (C-5.21).
                ctx.log(&format!(
                    "stage 3 shaders: GL / Vulkan layer build failed ({why}) -- not marking as shader-less so the next run retries"
                ));
                return Err(PipelineError::failed(why));
            }
            Ok(None) if layers_named => {
                rmtree(&work);
                let why = "the profile says the game draws through Vulkan or OpenGL and no such shader was found in it";
                ctx.log(&format!("stage 3 shaders: [RED] {why}"));
                return Err(PipelineError::failed(why));
            }
            Ok(None) => {}
        }
        for l in backend.unknown_containers(&romfs, &dlc) {
            ctx.log(&format!("stage 3 shaders: no reader for {l}"));
        }
        ctx.log("stage 3 shaders: the game ships no shader this split reads (it may compile them at run time: a Mac capture is needed for such a game) -- nothing built");
        rmtree(&work);
        let romfs_fp = file_fingerprint(&romfs);
        let main_fp = file_fingerprint(&main_nso);
        let mut marker = format!(
            "the split found 0 shaders in RomFS.img and main\ndlc {dlc_sig}\nsplit {}\n",
            split_version(ctx)
        );
        for (k, v) in &record {
            marker.push_str(&format!("{k} {v}\n"));
        }
        if romfs_fp != "-" {
            marker.push_str(&format!("romfs_fp {romfs_fp}\n"));
        }
        let siblings_fp = siblings_fingerprint(&romfs);
        if siblings_fp != "-" {
            marker.push_str(&format!("siblings_fp {siblings_fp}\n"));
        }
        let captures_fp = captures_fingerprint(ctx);
        if captures_fp != "-" {
            marker.push_str(&format!("captures_fp {captures_fp}\n"));
        }
        if main_fp != "-" {
            marker.push_str(&format!("main_fp {main_fp}\n"));
        }
        if shader_carve {
            marker.push_str("shader_carve 1\n");
        }
        // a collection whose program's library could not be made: no line, so the next build tries the layers again
        if !programs_failed {
            marker.push_str(&crate::layers::none_line(&layer_version(ctx))); // GL / Vulkan (crate::layers): which layer version tried too
        }
        if staging && exists(&pack) {
            let made = with_ext(&pack, ".part");
            rmtree(&made);
            let r = fs::create_dir_all(&made)
                .and_then(|()| fs::write(made.join(STAGED_NONE), marker.as_bytes()));
            if let Err(e) = r {
                rmtree(&made);
                return Err(PipelineError::io(format!("write {}", made.display()), e));
            }
            stage_library(ctx, &made, &pack, &work, &none_marker)?;
        } else if let Err(e) = write_atomic(&none_marker, marker.as_bytes()) {
            ctx.log(&format!(
                "stage 3 shaders: could not write {}: {e} (the next run splits again)",
                none_marker.display()
            ));
        }
        return Ok(None);
    }
    if ctx.cancelled() {
        keep_work_for_stop(ctx, &work, "after the split, before the translation");
        return Err(PipelineError::Cancelled);
    }
    rmtree(&work.join("profile")); // made again from the tables: a resumed run finds the last one's
    rmtree(&work.join("out")); // nothing in it is kept: the build's own work and image
    let prof = work_profile(&work, &tid);
    if let Err(e) = fs::create_dir_all(&prof) {
        ctx.log(&format!(
            "stage 3 shaders: [RED] the translation failed: {e}"
        ));
        rmtree(&work);
        return Err(PipelineError::failed(format!(
            "the translation failed: {e}"
        )));
    }
    for name in list_names(&derived) {
        // the table only (a registered game's folder in the bundle holds just game.tsv)
        if is_file(&derived.join(&name)) {
            let _ = fs::copy(derived.join(&name), prof.join(&name));
        }
    }
    // what else the build reads: a table corrected on this device has a folder that holds game.tsv alone, and the top-up brings the others to the pack when the library is already made
    for name in ["bf_want.tsv", "geo_mesh.tsv", "shader_facts_manual.tsv"] {
        if !exists(&prof.join(name))
            && let Some(from) =
                crate::tsv::game_table_sources(&ctx.docs.profile_derived(), &ctx.bundle, &tid)
                    .into_iter()
                    .map(|d| d.join(name))
                    .find(|p| is_file(p))
        {
            let _ = fs::copy(&from, prof.join(name));
        }
    }
    // the game's pipeline record, when its table folder does not have it: the downloaded list, else its mesh pairs
    match crate::seedstore::for_the_build(ctx, &tid, &derived) {
        Some(BuildList::Whole(list)) => {
            let _ = fs::copy(&list, prof.join(list.file_name().unwrap_or_default()));
        }
        Some(BuildList::MeshRows(rows)) => {
            let _ = fs::write(prof.join(crate::seedlist::SEED_TSV), rows);
        }
        None => {}
    }
    let known = crate::seedlist::shaders_named(&crate::seedlist::seed_in(&prof));
    let too_few = crate::seedlist::too_few(n, known);
    if too_few {
        ctx.log(&format!(
            "stage 3 shaders: [ORANGE] only {n} shaders found, and the game is known to use at least {known}: most of them are in files this version does not read, so much of the picture (or all of it) will be missing"
        ));
        for l in backend.unknown_containers(&romfs, &dlc) {
            ctx.log(&format!("stage 3 shaders: no reader for {l}"));
        }
    }
    for t in SHADER_TABLES {
        let src = work.join("tables").join(t);
        if is_file(&src) {
            let _ = fs::copy(&src, prof.join(t));
        }
    }
    write_stage(
        &ctx.docs,
        3,
        5,
        &format!("shaders: translating for this iPhone (0/{n} shaders)"),
        Some(&*ctx.log),
    );
    let out = work.join("out");
    let pulling = shader_pulling_wanted(&prof, &ctx.cfg);
    ctx.log(&format!(
        "stage 3 shaders: pulling libraries (Metal 4 pipelines) {}",
        if pulling {
            "built (Metal 4 pipelines)"
        } else {
            "skipped (pso_mtl4 off or shader_pull=0: about a quarter of the image and of the build)"
        }
    ));
    if room == Room::WithoutTheOld {
        // as late as can be: a build stopped or failed while it read the game's shaders has cost the game nothing
        make_room(ctx, old, have_for_gate, need);
    }
    let t_build = Instant::now();
    // B6: the previous library where the build looks for it: the one that waits in the work folder, or the pack in place that this build replaces
    let prev_src = [work.join(PREV_LIBRARY), staged, pack.clone()]
        .into_iter()
        .find(|d| has_library_and_table(d, &chain));
    if let Some(bytes) = prev_src
        .as_ref()
        .and_then(|src| link_previous_library(src, &out, &chain))
    {
        ctx.log(&format!("stage 3 shaders: the previous library of chain {chain} ({}) stays until the new one is in place: the shaders that did not change are taken from it", gib_text(bytes as f64)));
    }
    // `shader_cache_keep` / `shader_tool_memo`: this build's entries are written packed and touched when they hit, and the tool memo is on (shaderpack.rs, "the kept translation cache")
    let keeps_cache = cache_keep_effective(ctx);
    set_cache_keep(keeps_cache);
    set_tool_memo(tool_memo_wanted(ctx));
    // fast boot: the partial build keeps the cache and the split (`cache_keep_effective`), and the build that finds its partial pack completes it: every shader, fast boot off
    let wanted_fast_boot = crate::shaderpack::fast_boot_wanted(ctx);
    let keep_full_pack = !complete_partial
        && has_library_and_table(&pack, &chain)
        && partial_pack(&pack).is_none()
        && stale_air_emit(ctx, &pack).is_none()
        && stale_build_options(ctx, &pack).is_none();
    let fast_boot = if complete_partial {
        0
    } else if keep_full_pack && wanted_fast_boot != 0 {
        ctx.log(&format!(
            "stage 3 shaders: fast_boot ignored because a full current library of chain {chain} is already in place"
        ));
        0
    } else {
        wanted_fast_boot
    };
    crate::shaderpack::set_complete_partial(complete_partial);
    crate::shaderpack::set_fast_boot_mode(fast_boot);
    if fast_boot != 0 && !crate::shaderpack::cache_keep_wanted(ctx) {
        ctx.log("stage 3 shaders: fast boot builds a partial library first: the translation cache and the split are kept (as shader_cache_keep=1 does) so that the next build completes it");
    }
    crate::shaderpack::set_msl_minify(crate::shaderpack::msl_minify_wanted(ctx));
    crate::shaderpack::set_lib_dedup(crate::shaderpack::lib_dedup_wanted(ctx));
    crate::shaderpack::set_lib_pack(crate::shaderpack::lib_pack_asked(ctx) == Some(true));
    crate::shaderpack::set_single_file_cas(crate::shaderpack::single_file_cas_wanted(ctx));
    // AIR or .metal: passed to the build explicitly (`BuildRequest::air_emit`) and recorded in pack.txt from the same value, which the live translations of a play follow (`learn_shaders`)
    let air_emit = crate::shaderpack::air_emit_wanted(ctx);
    // the shaders whose converted library Metal refused in play stay text, as long as it is the same AIR compiler that would convert them
    let refused = match backend.air_compiler_fp() {
        Some(fp) if air_emit => air_refused(&ctx.docs, &tid, &fp),
        _ => Default::default(),
    };
    if !refused.is_empty() {
        ctx.log(&format!(
            "stage 3 shaders: {} shader(s) whose converted library Metal refused on this device are kept as Metal text",
            refused.len()
        ));
    }
    crate::shaderpack::set_lazy_variants(crate::shaderpack::lazy_variants_wanted(ctx));
    crate::shaderpack::set_pipelined_prep(crate::shaderpack::pipelined_prep_wanted(ctx));
    crate::shaderpack::set_fp16_fast(crate::shaderpack::fp16_fast_wanted(ctx));
    crate::shaderpack::set_fp16_relax(crate::shaderpack::fp16_relax_wanted(ctx));
    crate::shaderpack::set_struct_dedup(crate::shaderpack::struct_dedup_wanted(ctx));
    let xlate_optimized = crate::shaderpack::xlate_optimized_wanted(ctx);
    crate::sys::qos::set_xlate_optimized(xlate_optimized);
    // another game's paused build still needs its shaders in the cache (as `shader_cache_folder` says of the folder): the pack is not cut meanwhile
    crate::shaderpack::set_pack_limit(if other_paused_work_exists(&ctx.shader_packs, &tid) {
        0
    } else {
        cache_limit_bytes(ctx)
    });
    let cas = shader_cache_folder(ctx, &chain, resumed).unwrap_or_else(|| {
        // no shared cache: the build's own, kept in the work folder, which is what a resumed run restores from
        let c = work.join("cas");
        let _ = fs::create_dir_all(&c);
        c
    });
    let cache_line: Mutex<Option<(u64, u64)>> = Mutex::new(None);
    let cas_pack_entries: Mutex<Option<u64>> = Mutex::new(None);
    // what the build really makes: the split counts every copy of a shader in the game's files (Pokopia: 131,505 for 27,046)
    let built_total: Mutex<Option<u64>> = Mutex::new(None);
    // the process's peak covers its whole life (the rewrite before this stage): the stage's own is that peak when it grew here, else the most a sample saw
    let peak_before = ctx.mem.mem().peak;
    let peak_seen = AtomicU64::new(ctx.mem.mem().footprint);
    let air_emit_summary: Mutex<Option<(u64, u64, Option<String>)>> = Mutex::new(None);
    let cpu0 = cpu_seconds();
    let t_wall = Instant::now();
    let img = {
        let last_mem: Mutex<Option<Instant>> = Mutex::new(None);
        let docs = ctx.docs.clone();
        let (log, mem) = (ctx.log.clone(), ctx.mem.clone());
        // the shader count in gameapp.stage: at most once a second (the app reads it once a second), the last count always (review r4 §6.3)
        let mut stage = crate::stage::StageThrottle::new(std::time::Duration::from_secs(1));
        let mut progress = |line: &str| {
            log.line(line);
            if let Some(c) = parse_cache_line(line) {
                *cache_line.lock().unwrap() = Some(c);
            }
            if let Some(n) = parse_single_file_cas_line(line) {
                *cas_pack_entries.lock().unwrap() = Some(n);
            }
            if let Some(a) = parse_air_emit_line(line) {
                *air_emit_summary.lock().unwrap() = Some(a);
            }
            if let Some((done, total)) = parse_progress(line) {
                // the main translation's count: a later pass counts its own libraries (« compiling RT library: 0/12 shaders »)
                let mut built = built_total.lock().unwrap();
                *built = Some(built.unwrap_or(0).max(total));
                stage.offer(
                    &docs,
                    3,
                    5,
                    format!("shaders: translating for this iPhone ({done}/{total} shaders)"),
                    done >= total,
                    Instant::now(),
                );
                let mut lm = last_mem.lock().unwrap();
                if lm.is_none_or(|t| t.elapsed().as_secs() >= 15) {
                    // the memory as the translation goes: what a killed run leaves to read
                    *lm = Some(Instant::now());
                    peak_seen.fetch_max(mem.mem().footprint, Ordering::Relaxed);
                    mem_line(&format!("shaders {done}/{total}"), &*log, &*mem);
                }
            }
        };
        let req = BuildRequest {
            pkg_dir: &work.join("pkg"),
            profile_dir: &work.join("profile"),
            game_id: &tid,
            out_dir: &out,
            chain: &chain,
            jobs: build_jobs,
            tables: ctx.cfg.get_or("shader_tables", "1") != "0",
            pulling,
            cas: &cas,
            tools: &gated,
            air_emit,
            air_refused: &refused,
        };
        // the build checks the free space itself, once it knows what it has to translate (`shader_free_gib=0`: no check)
        crate::shaderpack::set_space_gate(need > 0);
        let built = backend.build(&req, &mut progress);
        crate::shaderpack::set_space_gate(false);
        stage.flush(&docs); // a count held back by the throttle: the last one lands, whatever the build's end
        built
    };
    // B2: where the build's time went, on the phone (the build's own report stays in the backend: the adapter hands back the image only)
    let wall = t_wall.elapsed().as_secs_f64();
    let ns = |a: &std::sync::atomic::AtomicU64| a.load(Ordering::Relaxed) as f64 / 1e9;
    let n_of = |a: &std::sync::atomic::AtomicU64| a.load(Ordering::Relaxed);
    let cache_text = match *cache_line.lock().unwrap() {
        Some((h, r)) => format!("; shader cache hit {h}, rebuilt {r}"),
        None => String::new(),
    };
    ctx.log(&format!(
        "stage 3 shaders: build {wall:.0} s: translator {:.0} s in {} calls, SPIRV-Cross {:.0} s in {} calls (summed over threads){cache_text}",
        ns(&clock.xlate_ns),
        n_of(&clock.xlate_calls),
        ns(&clock.cross_ns),
        n_of(&clock.cross_calls)
    ));
    let air_summary = air_emit_summary.lock().unwrap().clone();
    if let Some((emitted, fallback, top)) = &air_summary {
        let top_s = top
            .as_deref()
            .map(|t| format!("; top fallbacks: {t}"))
            .unwrap_or_default();
        ctx.log(&format!(
            "stage 3 shaders: air emit: {emitted} .metallib, {fallback} .metal fallback{top_s}"
        ));
    }
    if let (Some((u0, s0)), Some((u1, s1))) = (cpu0, cpu_seconds()) {
        let (u, s) = (u1 - u0, s1 - s0);
        ctx.log(&format!(
            "stage 3 shaders: CPU {u:.0} s user + {s:.0} s system in {wall:.0} s: {:.1} cores busy on average ({build_jobs} build threads)",
            if wall > 0.0 { (u + s) / wall } else { 0.0 }
        ));
    }
    if prev_src.is_some()
        && let Some(l) = previous_library_line(&out)
    {
        ctx.log(&l);
    }
    // this chain's cache folder inside the cache, and its size: measured once with the whole cache's for the line below, and said again when it is removed after the build (nothing
    // writes into the cache in between: it walked the 22,000-43,000 files twice; review r4 §6.3)
    let chain_cache = cas.join(crate::shaderpack::shader_cache_name(&chain));
    let keep_cache = cache_keep_effective(ctx);
    let chain_cache_bytes: u64;
    let img = match img {
        Ok(i) => {
            if keep_cache {
                let (total, in_chain) = cache_sizes(&cas, &chain_cache);
                chain_cache_bytes = in_chain;
                ctx.log(&format!(
                    "shader cache: {}, {} after this build",
                    cas.display(),
                    gib_text(total as f64)
                ));
            } else {
                chain_cache_bytes = 0;
            }
            i
        }
        Err(e) => {
            if ctx.cancelled() || is_cancelled_err(&e) {
                // the finished shaders are whole in the cache (each is renamed into place when it is done): the next build restores them
                keep_work_for_stop(
                    ctx,
                    &work,
                    &format!(
                        "during the translation ({e}); what finished is in the shader cache {}",
                        cas.display()
                    ),
                );
                return Err(PipelineError::Cancelled);
            }
            let why = e.to_string();
            if let Some(at) = why.find(NO_SPACE) {
                // nothing was translated and nothing is broken: the split stays, as the earlier run left it (a paused build is still one), and so does the library in place
                rmtree(&out);
                let marker = if resumed && !kept_split {
                    STOPPED_BY_USER
                } else {
                    KEPT_SPLIT
                };
                let _ = write_atomic(&work.join(marker), utc_now_iso().as_bytes());
                let why = &why[at..];
                let kept = if room == Room::Fits {
                    ", what was there is kept"
                } else {
                    ""
                };
                let fewer = if fast_boot == 0 && !complete_partial {
                    ", or build only the shaders the game is known to use (Réglages › Build › « Essentiels »)"
                } else {
                    ""
                };
                ctx.log(&format!("stage 3 shaders: [RED] {why} -- free some space (Files app: old games, Documents/shaders/<id> of games you no longer play) and run again{fewer}: nothing was translated{kept}"));
                return Err(PipelineError::failed(why));
            }
            ctx.log(&format!(
                "stage 3 shaders: [RED] the translation failed: {e}"
            ));
            rmtree(&work);
            if is_disk_full_text(&why) && !tid.is_empty() && cas == ctx.docs.shader_cache() {
                let _ = write_atomic(&crate::shaderpack::failed_marker_path(&cas, &tid), b"");
            }
            return Err(PipelineError::failed(format!(
                "the translation failed: {e}"
            )));
        }
    };
    // a cache that is not kept is left uncut by the build (it goes below): cut then if it stays, on a return before that or for another paused build
    let mut left_cache = (!keeps_cache).then(|| LeftCache {
        backend: &*backend,
        cas: &cas,
        chain: &chain,
        removed: false,
    });
    crate::sys::mem::collect_shader_bridge_gc();
    release_memory("after-build", &*ctx.log, &*ctx.mem); // the translation's buffers go back before the pack is installed and the framework assembled
    ctx.stats
        .set_float("translate_s", t_build.elapsed().as_secs_f64());
    ctx.stats.set_float("cooldown_s", ctx.thermal.paused_s());
    let after = ctx.mem.mem();
    let peak = if after.peak > peak_before {
        after.peak
    } else {
        peak_seen.load(Ordering::Relaxed).max(after.footprint)
    };
    ctx.stats.set_int("peak_mib", (peak / MIB) as i64);
    let built_n = built_total.lock().unwrap().unwrap_or(n as u64);
    // a collection: the programs that draw through the host's GL or Vulkan layer, the launcher among them, take their libraries in the same pack
    let mut programs = crate::layers::other_programs(ctx);
    if !programs.is_empty() {
        programs.insert(
            0,
            crate::layers::Program {
                title_id: tid.clone(),
                romfs: romfs.clone(),
                main_nso: main_nso.clone(),
                dlc: dlc.clone(),
            },
        );
    }
    let layers_dir = work.join("layers");
    rmtree(&layers_dir);
    let added = match crate::layers::add_programs(
        ctx,
        &backend,
        &gated,
        &programs,
        &work.join("layer"),
        build_jobs,
        &layers_dir,
    ) {
        Ok(a) => a,
        Err(e) => {
            keep_work_for_stop(
                ctx,
                &work,
                &format!("while the GL / Vulkan libraries were made ({e})"),
            );
            return Err(PipelineError::Cancelled);
        }
    };
    // The pack folder: the library, and the tables the host reads BESIDE the shader map (c1_full and cb_extent come out of the build's own profile copy).
    let tmp = with_ext(&pack, ".part");
    rmtree(&tmp);
    let assemble = || -> std::io::Result<()> {
        fs::create_dir_all(&tmp)?;
        fs::rename(&img, tmp.join(img.file_name().unwrap_or_default()))?;
        // B6: the library's digests table goes with it (a library without one is still whole: its rebuild translates every shader)
        let table = img.with_file_name(format!(
            "{}.digests",
            img.file_name().unwrap_or_default().to_string_lossy()
        ));
        if is_file(&table) {
            let _ = fs::rename(&table, tmp.join(table.file_name().unwrap_or_default()));
        }
        for name in list_names(&prof) {
            // and the gzipped seed list (v1.5.3 ships it so for 326 of 327 games): the host reads it before pso_manifest.tsv, beside the shader map
            if name.ends_with(".tsv") || name == crate::seedlist::SEED_GZ {
                fs::copy(prof.join(&name), tmp.join(&name))?;
            }
        }
        let built = out.join("_work").join("profile").join(&tid);
        for name in ["c1_full.tsv", "cb_extent.tsv"] {
            if is_file(&built.join(name)) {
                fs::copy(built.join(name), tmp.join(name))?;
            }
        }
        // partial: what the BUILD says (its `fast_boot.tsv`, written when it kept a subset of the map), not a guess from the sizes of two maps
        let fast_boot_rows = read_text(&built.join(FAST_BOOT_MARKER))
            .ok()
            .map(|t| pack_rows(&t));
        let is_partial = fast_boot_rows.is_some();
        if is_partial && is_file(&built.join("shader_map.tsv")) {
            fs::copy(built.join("shader_map.tsv"), tmp.join("shader_map.tsv"))?;
        }
        let romfs_fp = file_fingerprint(&romfs);
        let main_fp = file_fingerprint(&main_nso);
        let mut txt = format!(
            "game\t{tid}\nchain\t{chain}\nmade\ton this device, {}\nshaders\t{built_n}\nsplit\t{split_ver}\ndlc\t{dlc_sig}\n",
            utc_now_iso()
        );
        if romfs_fp != "-" {
            txt.push_str(&format!("romfs_fp\t{romfs_fp}\n"));
        }
        let siblings_fp = siblings_fingerprint(&romfs);
        if siblings_fp != "-" {
            txt.push_str(&format!("siblings_fp\t{siblings_fp}\n"));
        }
        let captures_fp = captures_fingerprint(ctx);
        if captures_fp != "-" {
            txt.push_str(&format!("captures_fp\t{captures_fp}\n"));
        }
        if main_fp != "-" {
            txt.push_str(&format!("main_fp\t{main_fp}\n"));
        }
        if too_few {
            txt.push_str(&format!("{TOO_FEW}\t{n} {known}\n"));
        }
        if let Some(rows) = &fast_boot_rows {
            txt.push_str("partial\t1\n");
            for k in ["mode", "built", "total"] {
                if let Some(v) = rows.get(k) {
                    txt.push_str(&format!("fast_boot_{k}\t{v}\n"));
                }
            }
        }
        if added.layers {
            crate::layers::join(&layers_dir, &tmp)?;
            txt.push_str(&format!("layers\t{}\n", layer_version(ctx)));
        }
        // what else shaped the library's bytes: recorded so that the pack says how it was made
        for (row, on) in [
            ("msl_minify", crate::shaderpack::msl_minify()),
            ("lib_dedup", crate::shaderpack::lib_dedup()),
            ("lib_pack", crate::shaderpack::lib_pack()),
            ("single_file_cas", crate::shaderpack::single_file_cas()),
            ("fp16_relax", crate::shaderpack::fp16_relax()),
            ("struct_dedup", crate::shaderpack::struct_dedup()),
            ("shader_carve", shader_carve),
            ("air_emit", air_emit),
        ] {
            if on {
                txt.push_str(&format!("{row}\t1\n"));
            }
        }
        if air_emit
            && let Some(fp) = ctx
                .adapters
                .shaders
                .as_deref()
                .and_then(|s| s.air_compiler_fp())
        {
            txt.push_str(&format!("air_emit_fp\t{fp}\n"));
        }
        if let Some((emitted, fallback, top)) = &air_summary {
            txt.push_str(&format!(
                "air_emitted\t{emitted}\nair_fallback\t{fallback}\n"
            ));
            if let Some(t) = top {
                txt.push_str(&format!("air_fallback_top\t{t}\n"));
            }
        }
        for (k, v) in &record {
            txt.push_str(&format!("{k}\t{v}\n"));
        }
        if is_file(&built.join(crate::shaderpack::APPLE10_ONLY_MARKER)) {
            txt.push_str(&format!("{}\t1\n", crate::shaderpack::APPLE10_ONLY_ROW));
        }
        // speed-up B9: the translator option the library was made with, so the live translations of a play match it whatever the setting says by then (`learn_shaders`)
        txt.push_str(&format!("xlate_optimized\t{}\n", xlate_optimized as u8));
        // the size a compressed library has once plain, as it travels (`packtar`): the sync between devices compares the two by it (ShaderPackSyncLogic.swift `summary`)
        if let Some(x) = fs::File::open(tmp.join(library_file(&chain)))
            .ok()
            .and_then(|f| ibuilder_libpack::expanded(f).ok().flatten())
        {
            txt.push_str(&format!("{LIB_PLAIN_BYTES}\t{}\n", x.size()));
        }
        fs::write(tmp.join("pack.txt"), txt)?;
        if air_emit {
            // every reason a shader stayed `.metal` (the build's `air_fallback.tsv`): what the app's AIR report sends. A build that
            // translated nothing (all from the cache) counted nothing: the previous pack's file still says it
            let fresh = out.join(AIR_FALLBACK_TSV);
            let counted_nothing =
                read_text(&fresh).is_ok_and(|t| t.contains("\n# translated\t0\n"));
            let from = if counted_nothing && is_file(&pack.join(AIR_FALLBACK_TSV)) {
                pack.join(AIR_FALLBACK_TSV)
            } else {
                fresh
            };
            if is_file(&from) {
                let _ = fs::copy(&from, tmp.join(AIR_FALLBACK_TSV));
            }
            if !refused.is_empty() {
                let mine = map_keys(&tmp.join("shader_map.tsv"));
                let kept: Vec<&str> = refused
                    .iter()
                    .map(String::as_str)
                    .filter(|k| mine.contains(*k))
                    .collect();
                fs::write(tmp.join(AIR_REFUSED_KEPT), kept.join("\n") + "\n")?;
            }
        }
        if staging {
            return Ok(()); // put in place below, once the work folder and the cache have given their room back
        }
        install_pack(&tmp, &pack)
    };
    if let Err(e) = assemble() {
        keep_failed_library(&work, &tmp, &out, &chain);
        rmtree(&tmp); // the half-made pack is of no use; the old one, if any, is still in its place (install_pack)
        ctx.log(&format!(
            "stage 3 shaders: [RED] the pack could not be installed: {e}"
        ));
        return Err(PipelineError::failed(format!(
            "the pack could not be installed: {e}"
        )));
    }
    if cache_keep_effective(ctx) {
        keep_split_only(ctx, &work);
    } else {
        rmtree(&work);
    }
    let _ = fs::remove_file(crate::shaderpack::failed_marker_path(&cas, &tid));
    // The cache served this build (and would serve a resumed one). A FINISHED build has no use for it, and its tens of thousands of small files slow every walk
    // of Documents the app makes. `shader_cache_keep=1` keeps it.
    if !cache_keep_effective(ctx) {
        if other_paused_work_exists(&ctx.shader_packs, &tid) {
            ctx.log(&format!(
                "shader cache: kept for another paused build on chain {chain}"
            ));
        } else {
            // the single-file cache (`shader_single_file_cas`) is the same cache: it goes too when the cache is not kept
            for ext in ["pack", "idx", "pack.tmp"] {
                let _ = fs::remove_file(cas.join(format!("cas-{chain}.{ext}")));
            }
            if let Some(left) = &mut left_cache {
                left.removed = true;
            }
            let dir = chain_cache;
            if dir.is_dir() {
                rmtree(&dir);
                if chain_cache_bytes > 0 {
                    ctx.log(&format!("shader cache: {} removed after the build ({} freed, many small files): shader_cache_keep=1 keeps it", dir.display(), gib_text(chain_cache_bytes as f64)));
                } else {
                    ctx.log(&format!(
                        "shader cache: {} removed after the build: shader_cache_keep=1 keeps it",
                        dir.display()
                    ));
                }
            }
        }
    } else {
        // kept: packed entries, bounded by `shader_cache_gib` (4 by default for a kept cache) with the least recently used entries going first
        let st = prune_lru(&chain_cache, cache_limit_bytes(ctx));
        let pack_cas_bytes = fs::metadata(cas.join(format!("cas-{chain}.pack")))
            .map(|m| m.len())
            .unwrap_or(0);
        let kept_bytes = (st.bytes - st.removed_bytes) + pack_cas_bytes;
        let loose_files = st.files - st.removed_files;
        let count_text = if pack_cas_bytes > 0 {
            let pack_text = match *cas_pack_entries.lock().unwrap() {
                Some(n) => format!("{n} entries in single-file pack"),
                None => "single-file pack".to_string(),
            };
            if loose_files == 0 {
                pack_text
            } else {
                format!("{loose_files} files + {pack_text}")
            }
        } else {
            format!("{loose_files} files")
        };
        ctx.log(&format!(
            "shader cache: {} kept after the build ({count_text}, {} on the drive{}); shader_cache_gib bounds it",
            chain_cache.display(),
            gib_text(kept_bytes as f64),
            if st.removed_files > 0 {
                format!(", the {} least recently used entries ({}) were removed", st.removed_files, gib_text(st.removed_bytes as f64))
            } else {
                String::new()
            }
        ));
    }
    let pack = if staging {
        stage_library(ctx, &tmp, &pack, &work, &none_marker)?
    } else {
        pack
    };
    // The pack takes every .tsv of the game's derived folder; a registered game whose derived folder holds only game.tsv (after the heap check, which copies just that file) still gets the
    // small input tables the bundle carries for it
    top_up_pack(ctx, &tid, &pack);
    let kind_desc = if air_emit {
        match &air_summary {
            Some((emitted, fallback, _)) if *fallback == 0 => {
                format!("AIR .metallib ({emitted} precompiled)")
            }
            Some((emitted, fallback, _)) => {
                format!("AIR .metallib ({emitted} precompiled, {fallback} .metal fallback)")
            }
            None => "AIR .metallib".to_string(),
        }
    } else {
        "Metal source: the host compiles each library at its first use".to_string()
    };
    let count = match partial_pack(&pack) {
        Some((built, total)) => format!("{built} of {total} shaders, the next build completes it"),
        None => format!("{built_n} shaders"),
    };
    ctx.log(&format!(
        "stage 3 shaders: Documents/shaders/{tid} built on this device in {:.0} s ({count}, {kind_desc})",
        t0.elapsed().as_secs_f64()
    ));
    // a pause asked after the last shader, while the pack was put together: the build ends paused here, before its framework
    if mode == ShaderBuildMode::Build && ctx.stop_kind() == stop::PAUSE {
        mark_paused(ctx, &work);
    }
    Ok(Some(pack))
}

/// Stage an unpacked waiting pack into `<tid>.work/staged` beside `kept.split` so an older engine's library stays intact until [`commit_library`].
pub(crate) fn stage_pack_for_build(ctx: &Ctx, tid: &str, tmp: &Path) -> std::io::Result<PathBuf> {
    let work = with_ext_dir(&ctx.shader_packs, &format!("{tid}.work"));
    let staged = work.join(STAGED);
    rmtree(&staged);
    fs::create_dir_all(&work)?;
    write_atomic(&work.join(KEPT_SPLIT), utc_now_iso().as_bytes())?;
    fs::rename(tmp, &staged)?;
    Ok(staged)
}

/// Puts the finished pack `tmp` (`<id>.part`) in the place of `pack`. The old pack is moved aside (`<id>.old`) and removed only once the new one is in place: a
/// failed rename puts it back. An `<id>.old` with no `<id>` beside it is the ONLY copy of the previous library (a kill between the two renames): it is never
/// removed before the new pack is in place.
pub(crate) fn install_pack(tmp: &Path, pack: &Path) -> std::io::Result<()> {
    let old = with_ext(pack, ".old");
    if exists(pack) {
        // beside a pack in place, an `.old` is an earlier generation (an install that finished but for its last removal): the pack in place is the copy that counts
        remove_path(&old);
        fs::rename(pack, &old)?;
    }
    if let Err(e) = fs::rename(tmp, pack) {
        if exists(&old) && !exists(pack) {
            let _ = fs::rename(&old, pack);
        }
        return Err(e);
    }
    remove_path(&old);
    Ok(())
}

/// The folder that is `pack` once `recover_pack` has run (read-only): `<id>.old` when it is there and `<id>` is not, else `pack`.
fn recovered_pack(pack: &Path) -> PathBuf {
    let old = with_ext(pack, ".old");
    if exists(&old) && !exists(pack) {
        old
    } else {
        pack.to_path_buf()
    }
}

/// What an install that a kill cut short left behind. An `<id>.old` with no `<id>` is the game's only library: it is put back. One beside an `<id>` is what a
/// finished install had not removed yet: it goes. `None` when there is nothing to do; else what was done, for the log.
pub fn recover_pack(pack: &Path) -> Option<String> {
    let old = with_ext(pack, ".old");
    if !exists(&old) {
        return None;
    }
    if exists(pack) {
        remove_path(&old);
        return Some(format!(
            "{} removed: an install that finished had not removed it yet ({} is the library)",
            old.display(),
            pack.display()
        ));
    }
    Some(match fs::rename(&old, pack) {
        Ok(()) => format!(
            "{} put back as {}: an install was cut short between its two renames, and this was the game's library",
            old.display(),
            pack.display()
        ),
        Err(e) => format!(
            "{} could not be put back as {} ({e}): it is kept (an install never removes it before a new pack is in place)",
            old.display(),
            pack.display()
        ),
    })
}

/// The chain's start (before a boot reads a pack or a build decides whether one is there): `recover_pack` for every `<id>.old` of the shader packs folder, and every `<id>.part` removed
/// (the pack an install was making when the process died: never a valid one, and it holds a whole library's room; only the chain makes them, and no install runs at its start).
pub fn recover_interrupted_installs(ctx: &Ctx) {
    for name in list_names(&ctx.shader_packs) {
        if let Some(id) = name.strip_suffix(".old")
            && !id.is_empty()
            && let Some(what) = recover_pack(&ctx.shader_packs.join(id))
        {
            ctx.log(&format!("shader pack: {what}"));
        } else if name.len() > ".part".len() && name.ends_with(".part") {
            remove_path(&ctx.shader_packs.join(&name));
            ctx.log(&format!(
                "shader pack: {name} removed (an install the process died in: never a valid pack)"
            ));
        }
    }
}

fn exists(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok()
}

/// A folder with what is in it, or a file (`remove_dir_all` follows no link: a symlink is removed as a file).
fn remove_path(p: &Path) {
    match fs::symlink_metadata(p) {
        Ok(m) if m.is_dir() => rmtree(p),
        Ok(_) => {
            let _ = fs::remove_file(p);
        }
        Err(_) => {}
    }
}

/// `(folder_bytes(cas), folder_bytes(chain_dir))` in one walk, `chain_dir` being an entry of `cas` (this chain's cache folder). The chain's entry is found by
/// its NAME: whole paths miss it when the two are spelt differently (`a/../cas` against `cas`).
fn cache_sizes(cas: &Path, chain_dir: &Path) -> (u64, u64) {
    let (mut total, mut in_chain) = (0u64, 0u64);
    let Ok(rd) = fs::read_dir(cas) else {
        return (0, 0);
    };
    let chain_name = chain_dir.file_name();
    for e in rd.flatten() {
        let p = e.path();
        let n = match e.file_type() {
            Ok(t) if t.is_dir() => folder_bytes(&p),
            Ok(_) => crate::util::entry_bytes(&e),
            Err(_) => 0,
        };
        if chain_name == Some(e.file_name().as_os_str()) {
            in_chain = n;
        }
        total += n;
    }
    (total, in_chain)
}

/// Whether the split ended for a block only the game's own Oodle decoder may read: stage 3 then opens it (the split's adapter keeps the programs of a collection until it did).
pub fn is_oodle_split_err(e: &PipelineError) -> bool {
    let s = e.to_string();
    s.contains("Oodle") || s.contains("DM_OODLE_HOST") || s.contains("LZ5")
}

fn is_cancelled_err(e: &PipelineError) -> bool {
    e.to_string().trim().eq_ignore_ascii_case("cancelled")
}

/// Stage 3 ends early because a stop was asked for: what it finished stays (the work folder, the shader cache), the build's own folder goes, and the folder says a person stopped it.
fn keep_work_for_stop(ctx: &Ctx, work: &Path, what: &str) {
    rmtree(&work.join("out")); // the build's own work and image: nothing in it is kept (the next run makes them again)
    let kind = ctx.stop_kind();
    let label = if kind == stop::NONE {
        "pause"
    } else {
        stop::name(kind)
    };
    let text = format!("{label} {}\n", utc_now_iso());
    match write_atomic(&work.join(STOPPED_BY_USER), text.as_bytes()) {
        Ok(()) => ctx.log(&format!("[stop] stage 3 shaders: stopped {what}: {} is kept, a later run continues from it", work.display())),
        Err(e) => ctx.log(&format!("[stop] stage 3 shaders: stopped {what}; {} is kept but could not be marked ({e}): the next run reads and translates on one thread", work.display())),
    }
}

/// A pause that stage 3 answered with a whole library: the build is still unfinished (no framework), and the app knows a paused build by a work folder without [`KEPT_SPLIT`]
/// (`BuildSlots.pausedOwner`), so the next launch of the app must find one.
fn mark_paused(ctx: &Ctx, work: &Path) {
    let kept = is_file(&work.join(KEPT_SPLIT));
    let done = fs::create_dir_all(work).and_then(|()| {
        write_atomic(
            &work.join(PAUSED_DONE),
            if kept { b"kept\n" } else { b"\n" },
        )
    });
    if done.is_ok() {
        let _ = fs::remove_file(work.join(KEPT_SPLIT));
        keep_work_for_stop(ctx, work, "after the library");
    }
}

/// The build [`mark_paused`] left goes on and finds its library: its folder is no paused build's any more, else a framework that cannot be made would leave the game reading as
/// paused.  What the finished library kept in it stays kept.  The folder of any other paused build has no such note and is left alone.
fn end_pause_mark(ctx: &Ctx, work: &Path) {
    let Ok(note) = read_text(&work.join(PAUSED_DONE)) else {
        return;
    };
    if ctx.cancelled() {
        return;
    }
    if note.starts_with("kept") {
        let _ = write_atomic(&work.join(KEPT_SPLIT), utc_now_iso().as_bytes());
    }
    let _ = fs::remove_file(work.join(STOPPED_BY_USER));
    let _ = fs::remove_file(work.join(PAUSED_DONE));
    if list_names(work).iter().all(|n| n == KEPT_SPLIT) {
        rmtree(work);
    }
}

fn with_ext_dir(dir: &Path, name: &str) -> PathBuf {
    dir.join(name)
}

/// [`stage_shaders`] with no stage 4 after it: the library is in place when it returns.
pub fn do_shaders(ctx: &mut Ctx) -> Result<Option<PathBuf>> {
    let built = stage_shaders(ctx)?;
    commit_now(ctx, built)
}

/// Stage 3 of the chain: the game's shaders for this host (`build_shaders_on_device`), or the engine's `finish()` rewrite sequence over a captured manifest when the config names one. The
/// new library of a game that has one waits for [`commit_library`].
pub fn stage_shaders(ctx: &mut Ctx) -> Result<Option<PathBuf>> {
    let manifest = ctx.cfg.get_or("shader_manifest", "").to_string();
    if manifest.is_empty() || !is_dir(Path::new(&manifest)) {
        return build_shaders_with_mode(ctx, ShaderBuildMode::Build);
    }
    write_stage(
        &ctx.docs,
        3,
        5,
        &format!("shader post-rewrites ({manifest})"),
        Some(&*ctx.log),
    );
    let out = ctx
        .cfg
        .get("shader_out")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(ctx.cfg.get_or("extract_out", "")).join("shader_out"));
    fs::create_dir_all(&out)
        .map_err(|e| PipelineError::io(format!("create {}", out.display()), e))?;
    let backend = ctx
        .adapters
        .shaders
        .clone()
        .ok_or_else(|| PipelineError::failed("no shader backend in this build"))?;
    let rc = backend.post_rewrite(Path::new(&manifest), &out, &*ctx.log)?;
    let keys = read_text(&Path::new(&manifest).join("keys.txt"))
        .map(|t| t.split_whitespace().count())
        .unwrap_or(0);
    ctx.log(&format!("stage 3 shaders: {keys} keys -> rc={rc}"));
    Ok(Some(out))
}

// ---- live shaders (paches/0008) -------------------------------------------------------------------------------------------------------------

pub const LEARNED: &str = "learned_shaders";

/// What the live thread needs of the context, owned (the thread outlives any borrow).
#[derive(Clone)]
pub struct LiveCtx {
    pub docs: Docs,
    pub shader_packs: PathBuf,
    pub bundle: PathBuf,
    pub backend: Arc<dyn ShaderBackend>,
    pub tools: ShaderTools,
    pub log: Arc<dyn Log>,
    /// The config's `app_build`: whose translator a refusal is from (`refused_stamp`). Empty: refusals are not kept.
    pub app_build: String,
}

impl LiveCtx {
    pub fn from_ctx(ctx: &Ctx) -> Option<LiveCtx> {
        Some(LiveCtx {
            docs: ctx.docs.clone(),
            shader_packs: ctx.shader_packs.clone(),
            bundle: ctx.bundle.clone(),
            backend: ctx.adapters.shaders.clone()?,
            tools: ctx.adapters.tools.clone()?,
            log: ctx.log.clone(),
            app_build: ctx.cfg.get_or("app_build", "").to_string(),
        })
    }
}

pub fn learned_dir(docs: &Docs, tid: &str, chain: &str) -> PathBuf {
    docs.game_dir(tid).join(LEARNED).join(format!("b-{chain}"))
}

pub fn learned_raw(docs: &Docs, tid: &str) -> PathBuf {
    docs.game_dir(tid).join(LEARNED).join("raw")
}

/// `learned_keys`: `{key: stage}` of the shaders translated while this game ran, for this chain (`learned_map.tsv`).
pub fn learned_keys(docs: &Docs, tid: &str, chain: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    if let Ok(t) = read_text(&learned_dir(docs, tid, chain).join("learned_map.tsv")) {
        for line in t.lines() {
            let c: Vec<&str> = line.split('\t').collect();
            if c.len() > 3 && !line.starts_with('#') {
                out.insert(c[3].to_string(), c[2].to_string());
            }
        }
    }
    out
}

/// The file of a `learned_shaders/b-<chain>/` folder listing the shaders refused in play: `refused_stamp` on the first line, then a key a line. `relearn_shaders` does not try those
/// again before every boot; the game asking for one again does (`learn_shaders`), so a refusal that was only bad luck does not last.
const LEARNED_REFUSED: &str = "refused.tsv";

/// What the build says of a shader when the app had no translator to give it (the app's callbacks answer rc 127).
const XLATE_ABSENT: &str = "(translator rc 127:";

/// How often the live thread asks for the translator again while a game that has no room for it runs, and how long it waits before the first of them (then twice, three times that): the game
/// gives memory back between two scenes.  After the last one the shader is refused for this session, and translated before the next one starts.
const LIVE_ABSENT_TRIES: u32 = 8;
const LIVE_ABSENT_PAUSE: std::time::Duration = std::time::Duration::from_secs(5);

/// The app has a translator and could not open it just now.  An app exported without it has none ("is not registered", gameapp_shim): its missing shaders are refused at once.
fn translator_may_come(why: &str) -> bool {
    why.contains(XLATE_ABSENT) && !why.contains("is not registered")
}

/// How many shaders are translated at once beside a running game: all that wait (the build takes up to four side by side), or one while less memory is left than a build itself asks for before it
/// runs a second one. In LiveContainer a game leaves a few hundred MB, iOS ends an app that takes the rest, and four translations need several times what one needs. 0 bytes: no limit here.
fn live_width(available: u64) -> usize {
    if available > 0 && available < crate::gate::ShaderMemoryGate::LOW {
        1
    } else {
        usize::MAX
    }
}

/// What a refusal depends on beside the shader's own bytes: the app (its translator) and the library with its tables (pack.txt, rewritten by every build). None: not known.
fn refused_stamp(lc: &LiveCtx, pack: &Path) -> Option<String> {
    let m = fs::metadata(pack.join("pack.txt")).ok()?;
    let t = m
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?;
    (!lc.app_build.is_empty())
        .then(|| format!("{}\t{}\t{}", lc.app_build.trim(), m.len(), t.as_nanos()))
}

fn refused_keys(dest: &Path, stamp: &str) -> std::collections::BTreeSet<String> {
    let t = read_text(&dest.join(LEARNED_REFUSED)).unwrap_or_default();
    let mut lines = t.lines();
    if lines.next() != Some(stamp) {
        return Default::default();
    }
    lines.map(str::to_string).collect()
}

fn write_refused(dest: &Path, stamp: &str, keys: &std::collections::BTreeSet<String>) {
    let mut text = format!("{stamp}\n");
    for k in keys {
        text.push_str(k);
        text.push('\n');
    }
    let _ = crate::util::write_atomic(&dest.join(LEARNED_REFUSED), text.as_bytes());
}

/// The file of `learned_shaders/` that lists the shaders being translated: still there at the next start, the process ended under one of them. The app aborts on a panic, so a shader
/// that ends it would do so before every boot of its game, for good (C-1.6).
const TRANSLATING: &str = "translating.txt";

/// Whether the library in `pack` was built as AIR: its pack.txt says `air_emit 1` (stage 3 writes the row only when it was on). No pack.txt, no row (a pack made before
/// the row existed was `.metal`), or any other value: false.
/// The file of a `learned_shaders/b-<chain>/` folder that says in which translator mode its outputs were made (`1` AIR, `0` .metal).
pub const LEARNED_AIR_EMIT: &str = "air_emit.txt";

/// Beside it, for AIR outputs: the AIR compiler that made them (`ShaderBackend::air_compiler_fp`).
pub const LEARNED_AIR_FP: &str = "air_emit_fp.txt";

/// The translator mode the learned outputs of this folder were made in; None for a folder made before the mode was recorded (kept as it is: its
/// mode is then taken to be the pack's, and recorded by the next `learn_shaders`).
pub fn learned_air_emit(dir: &Path) -> Option<bool> {
    read_text(&dir.join(LEARNED_AIR_EMIT))
        .ok()
        .and_then(|t| crate::shaderpack::parse_air_emit(&t))
}

/// The learned outputs of `b-<chain>/` were made in one translator mode (AIR or .metal, `learned_air_emit`): once the pack is rebuilt in the other
/// (`stale_air_emit`), or by another AIR compiler, they must go, as nothing in the pack shadows them. The folder goes; its `raw/` bytes stay and
/// `relearn_shaders` translates them again. Returns whether it went.
pub fn drop_learned_of_other_mode(lc: &LiveCtx, tid: &str, chain: &str, want: bool) -> bool {
    let dest = learned_dir(&lc.docs, tid, chain);
    if list_names(&dest).is_empty() {
        return false; // nothing was learned there (versions before 2026-12-22 made the folder at every start, with no record of its mode)
    }
    match learned_air_emit(&dest) {
        Some(made) if made != want => {
            rmtree(&dest);
            lc.log.line(&format!(
                "learned shaders: b-{chain} removed (made as {}, the library is now {}): translated again from what the game used",
                if made { "AIR" } else { ".metal" },
                if want { "AIR" } else { ".metal" }
            ));
            true
        }
        _ if want
            && is_dir(&dest)
            && lc.backend.air_compiler_fp().is_some_and(|fp| {
                read_text(&dest.join(LEARNED_AIR_FP))
                    .ok()
                    .as_deref()
                    .map(str::trim)
                    != Some(fp.trim())
            }) =>
        {
            rmtree(&dest);
            lc.log.line(&format!(
                "learned shaders: b-{chain} removed (made by another AIR compiler): translated again from what the game used"
            ));
            true
        }
        _ => false,
    }
}

/// The folder of the learned outputs, with the mode they are made in: without it [`drop_learned_of_other_mode`] takes the folder of an AIR library for one of another compiler, and
/// everything in it goes (the list of the shaders not to try again too).
fn make_learned_dir(lc: &LiveCtx, dest: &Path, air_emit: bool) -> std::io::Result<()> {
    fs::create_dir_all(dest)?;
    if learned_air_emit(dest).is_none() {
        fs::write(
            dest.join(LEARNED_AIR_EMIT),
            if air_emit { "1\n" } else { "0\n" },
        )?;
    }
    if air_emit && let Some(fp) = lc.backend.air_compiler_fp() {
        fs::write(dest.join(LEARNED_AIR_FP), fp)?;
    }
    Ok(())
}

/// The list the host adds to while a game runs (`DM_NVN_AIR_REFUSED`, engine-patches-next/0996): the shaders whose converted library Metal refused on this device, a key a line, in a file of the
/// AIR compiler that made them (`air_emit_fp` in pack.txt). Another compiler's libraries are not judged by it, and its file goes at the next start ([`start_air_refused`]).
///
/// An iOS update changes nothing to it: the text goes on drawing what it drew, and a library the new system refuses is noted as on the first day.
pub fn air_refused_path(docs: &Docs, tid: &str, fp: &str) -> PathBuf {
    let fp: String = fp.chars().filter(char::is_ascii_alphanumeric).collect();
    docs.game_dir(tid)
        .join(LEARNED)
        .join(format!("{AIR_REFUSED_LIST}{fp}.txt"))
}
const AIR_REFUSED_LIST: &str = "air_refused-";

/// The keys of a list of refused shaders; a line that is not a key (cut short by a full disk) is not one
fn refused_list(path: &Path) -> std::collections::BTreeSet<String> {
    read_text(path)
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|k| k.len() == 16 && k.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(str::to_ascii_lowercase)
        .collect()
}

/// The shaders of this game whose library by the AIR compiler `fp` Metal refused on this device
pub fn air_refused(docs: &Docs, tid: &str, fp: &str) -> std::collections::BTreeSet<String> {
    refused_list(&air_refused_path(docs, tid, fp))
}

/// The keys of a shader map (its fourth column)
fn map_keys(map: &Path) -> std::collections::HashSet<String> {
    read_text(map)
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| l.split('\t').nth(3).map(str::to_string))
        .collect()
}

/// Before a boot: where the host notes what Metal refuses of this library, None when nothing in it is converted, or it does not say by which AIR compiler (the next build would not know the list for its
/// own). The lists of other AIR compilers go, and the texts made in play that the library now
/// holds itself ([`AIR_REFUSED_KEPT`]).
fn start_air_refused(docs: &Docs, tid: &str, chain: &str, pack: &Path) -> Option<PathBuf> {
    let base = docs.game_dir(tid).join(LEARNED);
    let rows = pack_rows(&read_text(&pack.join("pack.txt")).unwrap_or_default());
    let list = rows
        .get("air_emit_fp")
        .filter(|fp| pack_air_emit(pack) && fp.contains(|c: char| c.is_ascii_alphanumeric()))
        .map(|fp| air_refused_path(docs, tid, fp));
    if list.is_some() {
        let _ = fs::create_dir_all(&base); // the host makes the file, not its folder
    }
    for name in list_names(&base) {
        let path = base.join(&name);
        if name.starts_with(AIR_REFUSED_LIST) && Some(&path) != list.as_ref() {
            let _ = fs::remove_file(path);
        }
    }
    let kept = refused_list(&pack.join(AIR_REFUSED_KEPT));
    if !kept.is_empty() {
        let learned = learned_dir(docs, tid, chain);
        for name in list_names(&learned) {
            if name.ends_with(".metal") && name.get(..16).is_some_and(|k| kept.contains(k)) {
                let _ = fs::remove_file(learned.join(name));
            }
        }
    }
    list
}

/// Before a boot, whether shaders are translated in this play or not (`DM_LIVE_SHADERS=off`, an app without a translator): what is there for the host to read, and where it notes what Metal refuses.
/// `other_chain`: the library is of the game's own, older engine, which has no such list.
fn serve_learned(ctx: &Ctx, tid: &str, chain: &str, pack: &Path, other_chain: bool) {
    let dest = learned_dir(&ctx.docs, tid, chain);
    ctx.env.set("DM_MSL_LEARNED", &dest.to_string_lossy());
    let list = (!other_chain)
        .then(|| start_air_refused(&ctx.docs, tid, chain, pack))
        .flatten();
    match list {
        Some(list) => ctx.env.set("DM_NVN_AIR_REFUSED", &list.to_string_lossy()),
        None => ctx.env.remove("DM_NVN_AIR_REFUSED"),
    }
}

/// What the texts of refused shaders may take beside a library, all in all. A shader's is 70 to 100 KB at the median and 5 MB at most (Dragon's Dogma 2, Resident Evil Requiem): a few refused ones
/// are nothing, and a system that refused them all would write a second library here. Past it the next build is what gives them their text.
const TEXTS_MAX: u64 = 256 << 20;

/// The Metal text of a shader whose converted library Metal refused, asked for by the running game ([`LiveQueue::handler_text`]): laid beside the learned shaders, where the host looks for it, and
/// kept for the next starts. `.metal` files alone: the reflection the game has stays the one it uses. Nothing goes to `raw/` nor to `learned_map.tsv`: the library has this shader. `Err`: why
/// there is none; one the translator refused, or that ended the app, is not tried again by this app on this library ([`LEARNED_REFUSED`]).
pub fn learn_text(
    lc: &LiveCtx,
    entry: &LiveEntry,
    tid: &str,
    chain: &str,
    pack: &Path,
    log: &dyn Log,
) -> std::result::Result<String, String> {
    let key = &entry.key;
    let dest = learned_dir(&lc.docs, tid, chain);
    let stamp = refused_stamp(lc, pack);
    let mut refused = stamp
        .as_deref()
        .map(|s| refused_keys(&dest, s))
        .unwrap_or_default();
    if refused.contains(key) {
        return Err("its text was refused before".into());
    }
    let taken: u64 = list_names(&dest)
        .iter()
        .filter(|n| n.ends_with(".metal"))
        .filter_map(|n| fs::metadata(dest.join(n)).ok())
        .map(|m| m.len())
        .sum();
    if taken >= TEXTS_MAX {
        return Err("the texts made in play take all their room, the next build of the game's shaders gives it its text".into());
    }
    let derived = crate::tsv::game_table_dir(&lc.docs.profile_derived(), &lc.bundle, tid)
        .ok_or_else(|| format!("no profile table for {tid}"))?;
    let made = make_learned_dir(lc, &dest, pack_air_emit(pack))
        .map_err(PipelineError::from)
        .and_then(|()| {
            let one = std::slice::from_ref(entry);
            translate_live(lc, one, tid, chain, pack, &derived, Some(&dest), log)
        })
        .and_then(|r| {
            put_learned(&dest, &r.files)?;
            Ok(r)
        });
    let mut r = made.map_err(|e| format!("translation failed: {e}"))?;
    if let Some(stage) = r.ok.remove(key) {
        let bytes: usize = r.files.values().map(Vec::len).sum();
        lc.log.line(&format!(
            "live shaders: {key} ({stage}): Metal refused its converted library, its Metal text is there ({} KB)",
            bytes.div_ceil(1024)
        ));
        return Ok(stage);
    }
    let why = r.bad.remove(key).unwrap_or_else(|| "no answer".into());
    if let Some(stamp) = stamp.filter(|_| !translator_may_come(&why)) {
        refused.insert(key.clone());
        write_refused(&dest, &stamp, &refused);
    }
    Err(why)
}

pub fn pack_air_emit(pack: &Path) -> bool {
    read_text(&pack.join("pack.txt"))
        .ok()
        .map(|t| pack_rows(&t))
        .and_then(|rows| rows.get("air_emit").cloned())
        .and_then(|v| crate::shaderpack::parse_air_emit(&v))
        .unwrap_or(false)
}

/// The bytes of shaders the game asked for, in `raw/`: what `relearn_shaders` translates before a later start.
fn keep_raw(lc: &LiveCtx, tid: &str, entries: &[LiveEntry]) -> Result<()> {
    let raw = learned_raw(&lc.docs, tid);
    fs::create_dir_all(&raw)?;
    for e in entries {
        let safe_key = !e.key.is_empty()
            && e.key.len() <= 64
            && e.key.bytes().all(|b| b.is_ascii_alphanumeric());
        if safe_key {
            crate::util::write_atomic(&raw.join(format!("{}.ctl", e.key)), &e.ctl)?;
            crate::util::write_atomic(&raw.join(format!("{}.code", e.key)), &e.code)?;
        }
    }
    Ok(())
}

/// The translation of a batch beside the running game, as the library it joins was made. `derived`: the game's profile table. `refused`: the folder of the learned shaders, for the texts of refused libraries (`LiveRequest::refused`)
#[allow(clippy::too_many_arguments)]
fn translate_live(
    lc: &LiveCtx,
    entries: &[LiveEntry],
    tid: &str,
    chain: &str,
    pack: &Path,
    derived: &Path,
    refused: Option<&Path>,
    log: &dyn Log,
) -> Result<LiveResult> {
    // speed-up B9: a live translation uses the translator option of the library it joins (pack.txt `xlate_optimized`; a library made before the row existed was made with DebugMode)
    let optimized = read_text(&pack.join("pack.txt"))
        .ok()
        .map(|t| pack_rows(&t))
        .and_then(|rows| rows.get("xlate_optimized").cloned())
        .is_some_and(|v| v.trim() == "1");
    crate::sys::qos::set_xlate_optimized(optimized);
    // as the translator option: AIR or .metal as the library was built (pack.txt `air_emit`), never the settings of now nor what an earlier stage 3 of another game chose
    let air_emit = pack_air_emit(pack);
    let work = lc.docs.game_dir(tid).join(LEARNED).join("work");
    let cache = lc.docs.shader_cache();
    let cas = if is_dir(&cache) {
        Some(cache.as_path())
    } else {
        None
    };
    let translating = lc.docs.game_dir(tid).join(LEARNED).join(TRANSLATING);
    let mut keys = String::new();
    for e in entries {
        keys.push_str(&e.key);
        keys.push('\n');
    }
    let _ = crate::util::write_atomic(&translating, keys.as_bytes());
    let r = lc.backend.live_translate(
        &LiveRequest {
            entries,
            pack,
            derived,
            game_id: tid,
            work: &work,
            chain,
            tools: &lc.tools,
            cas,
            air_emit,
            refused,
        },
        log,
    );
    let _ = fs::remove_file(&translating); // the process is still here: none of them ended it
    rmtree(&work);
    r
}

/// Each file written aside and renamed, so the host never reads half of one
fn put_learned(dest: &Path, files: &BTreeMap<String, Vec<u8>>) -> std::io::Result<()> {
    for (name, data) in files {
        let tmp = dest.join(format!(".{name}.part"));
        fs::write(&tmp, data)?;
        fs::rename(&tmp, dest.join(name))?;
    }
    Ok(())
}

/// Translates shaders the game used that its library lacks and keeps them for the next starts: the host's files go to `learned_shaders/b-<chain>/` (written
/// aside and renamed), their rows to its `learned_map.tsv` (DM_NVN_SHMAP_LEARNED), their bytes to `raw/` (an app update with another chain translates them
/// again, `relearn_shaders`). Returns `(key -> stage, key -> why refused)`.
pub fn learn_shaders(
    lc: &LiveCtx,
    entries: &[LiveEntry],
    tid: &str,
    chain: &str,
    pack: &Path,
    log: &dyn Log,
) -> Result<(BTreeMap<String, String>, BTreeMap<String, String>)> {
    let derived = crate::tsv::game_table_dir(&lc.docs.profile_derived(), &lc.bundle, tid);
    let Some(derived) = derived else {
        return Ok((
            BTreeMap::new(),
            entries
                .iter()
                .map(|e| (e.key.clone(), format!("no profile table for {tid}")))
                .collect(),
        ));
    };
    // the bytes are kept before anything can fail, and those of a refused shader too: `relearn_shaders` tries it again after an app update or a new build of the library (a translator that
    // takes it then has it ready before the game asks), and they are what a refusal can be studied from (DOA: three keys refused in play, bytes in no game file)
    keep_raw(lc, tid, entries)?;
    let r = translate_live(lc, entries, tid, chain, pack, &derived, None, log)?;
    let air_emit = pack_air_emit(pack);
    let dest = learned_dir(&lc.docs, tid, chain);
    drop_learned_of_other_mode(lc, tid, chain, air_emit);
    make_learned_dir(lc, &dest, air_emit)?;
    put_learned(&dest, &r.files)?;
    let have = learned_keys(&lc.docs, tid, chain);
    let stamp = utc_now_iso();
    {
        use std::io::Write;
        let mut f = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dest.join("learned_map.tsv"))?;
        for (key, stage_name) in &r.ok {
            if !have.contains_key(key) {
                writeln!(f, "learned\t0\t{stage_name}\t{key}\tin play {stamp}")?;
            }
        }
    }
    if let Some(stamp) = refused_stamp(lc, pack) {
        let was = refused_keys(&dest, &stamp);
        let mut now = was.clone();
        now.retain(|k| !r.ok.contains_key(k));
        // a translator that was not there has refused nothing: those are translated before the next boot. An app that has none (exported without it) will have none then either
        now.extend(
            r.bad
                .iter()
                .filter(|(_, why)| !translator_may_come(why))
                .map(|(k, _)| k.clone()),
        );
        if now != was {
            // only saves time: without it they are tried again before the next boot
            write_refused(&dest, &stamp, &now);
        }
    }
    Ok((r.ok, r.bad))
}

/// `relearn_shaders`: before a boot: the shaders this game learned in play (`raw/`) that this chain has no translation of -- an app update moved the chain, or a session ended before
/// they were kept -- are translated now (a few seconds each at most), and the folders of other chains go. Returns how many were translated.
pub fn relearn_shaders(lc: &LiveCtx, tid: &str, chain: &str, pack: &Path) -> usize {
    let base = lc.docs.game_dir(tid).join(LEARNED);
    if !is_dir(&base) {
        return 0;
    }
    for name in list_names(&base) {
        if name.starts_with("b-") && name != format!("b-{chain}") {
            rmtree(&base.join(&name));
            lc.log.line(&format!(
                "learned shaders: {name} removed (another chain: this host takes b-{chain})"
            ));
        }
    }
    // outputs of the other translator mode go (`drop_learned_of_other_mode`) and are translated again below from `raw/` in the pack's mode
    drop_learned_of_other_mode(lc, tid, chain, pack_air_emit(pack));
    let raw = learned_raw(&lc.docs, tid);
    let have = learned_keys(&lc.docs, tid, chain);
    let stamp = refused_stamp(lc, pack);
    let mut refused = stamp
        .as_deref()
        .map(|s| refused_keys(&learned_dir(&lc.docs, tid, chain), s))
        .unwrap_or_default();
    // the shaders the last run was translating when the process ended (`TRANSLATING`). One alone is not tried again before a boot (the game asking for it still is); of several, each is
    // translated by itself below, so the one that ends the process again is then alone.
    let suspects: std::collections::BTreeSet<String> = read_text(&base.join(TRANSLATING))
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect();
    let _ = fs::remove_file(base.join(TRANSLATING));
    if suspects.len() == 1 {
        lc.log.line(&format!(
            "learned shaders: the app ended while it translated {}: not translated before the game starts any more (this app, this library)",
            suspects.iter().next().map(String::as_str).unwrap_or("")
        ));
        refused.extend(suspects.iter().cloned());
        let dest = learned_dir(&lc.docs, tid, chain);
        if let Some(s) = stamp.as_deref()
            && make_learned_dir(lc, &dest, pack_air_emit(pack)).is_ok()
        {
            write_refused(&dest, s, &refused);
        }
    }
    let mut keys: Vec<String> = list_names(&raw)
        .into_iter()
        .filter(|n| n.ends_with(".ctl"))
        .map(|n| n[..n.len() - 4].to_string())
        .filter(|k| !have.contains_key(k) && !refused.contains(k))
        .collect();
    keys.sort();
    keys.dedup();
    let mut entries = Vec::new();
    for k in keys {
        if let (Ok(ctl), Ok(code)) = (
            fs::read(raw.join(format!("{k}.ctl"))),
            fs::read(raw.join(format!("{k}.code"))),
        ) {
            entries.push(LiveEntry { key: k, ctl, code });
        }
    }
    if entries.is_empty() {
        return 0;
    }
    lc.log.line(&format!("learned shaders: {} learned in play have no translation of chain {chain} yet -- translating them now", entries.len()));
    let (alone, together): (Vec<_>, Vec<_>) =
        entries.into_iter().partition(|e| suspects.contains(&e.key));
    let mut done = 0;
    for batch in std::iter::once(together)
        .chain(alone.into_iter().map(|e| vec![e]))
        .filter(|b| !b.is_empty())
    {
        match learn_shaders(lc, &batch, tid, chain, pack, &*lc.log) {
            Ok((ok, bad)) => {
                let (absent, refused): (Vec<_>, Vec<_>) = bad
                    .into_iter()
                    .partition(|(_, why)| why.contains(XLATE_ABSENT));
                if let Some((_, why)) = absent.first() {
                    lc.log.line(&format!(
                        "learned shaders: {} left for the game to ask for ({why})",
                        absent.len()
                    ));
                }
                for (k, why) in refused {
                    lc.log
                        .line(&format!("learned shaders: {k} refused ({why})"));
                }
                done += ok.len();
            }
            Err(e) => {
                lc.log.line(&format!("learned shaders: [RED] could not translate them ({e}): they are translated again when the game meets them"));
            }
        }
    }
    done
}

/// The live translation thread of one boot (paches/0008): it takes the shaders the host queues (`LiveQueue::next`), translates them (`learn_shaders`) and answers (`done`).
/// `start` sets the host's switches; `stop` after the boot.
pub struct LiveShaders {
    thread: Option<std::thread::JoinHandle<()>>,
    count: Arc<[AtomicUsize; 2]>,
    queue: Arc<LiveQueue>,
    log: Arc<dyn Log>,
    env: Arc<dyn crate::env::Env>,
    /// nothing is translated, the bytes are kept (`LiveShaders::start`: the game's own, older engine)
    capture_only: bool,
}

impl LiveShaders {
    pub fn start(ctx: &Ctx) -> LiveShaders {
        let count = Arc::new([AtomicUsize::new(0), AtomicUsize::new(0)]);
        let mut me = LiveShaders {
            thread: None,
            count: count.clone(),
            queue: ctx.live.clone(),
            log: ctx.log.clone(),
            env: ctx.env.clone(),
            capture_only: false,
        };
        let log = ctx.log.clone();
        let tid = ctx.title_id();
        let chain = ctx.cfg.get_or("shader_chain", "").to_string();
        let mode = ctx
            .env
            .get("DM_LIVE_SHADERS")
            .filter(|m| !m.is_empty())
            .unwrap_or_else(|| "pause".to_string());
        let pack = tid
            .as_ref()
            .map(|t| ctx.shader_packs.join(t))
            .unwrap_or_default();
        let library = tid.filter(|_| !chain.is_empty() && is_file(&pack.join("shader_map.tsv")));
        let lc = LiveCtx::from_ctx(ctx).filter(|_| mode != "off");
        if let (Some(tid), None) = (&library, &lc) {
            let own = ctx.adapters.shaders.as_ref().and_then(|b| b.shader_chain());
            serve_learned(ctx, tid, &chain, &pack, own.is_some_and(|own| own != chain));
        }
        if mode == "off" && ctx.adapters.shaders.is_some() {
            log.line("live shaders: off (the game's settings): a shader missing from the library is drawn without");
            return me;
        }
        let Some(lc) = lc else {
            log.line("live shaders: this app has no live translation (no shader backend)");
            return me;
        };
        let Some(tid) = library else {
            log.line("live shaders: no library for this game yet (or no host chain in the config): nothing to complete");
            return me;
        };
        let dest = learned_dir(&ctx.docs, &tid, &chain);
        // « Lancer avec le moteur d'origine » (crate::previous_engine): the library is of that engine's chain, which this app's translator does not make, so
        // the folder is served as it is: cleaned as ours is (`drop_learned_of_other_mode`), its shaders would be gone for good. What the game misses now is
        // kept in `raw/`, for the day it is built for this app's engine
        let other_chain = lc.backend.shader_chain().filter(|own| *own != chain);
        let capture_only = other_chain.is_some();
        me.capture_only = capture_only;
        if capture_only {
            ctx.live
                .set_mode_override(Some(crate::live::LIVE_MODE_SKIP));
        } else {
            relearn_shaders(&lc, &tid, &chain, &pack);
            let _ = make_learned_dir(&lc, &dest, pack_air_emit(&pack)); // with its mode: without, the first shader learned took the folder for another compiler's and removed it
        }
        serve_learned(ctx, &tid, &chain, &pack, capture_only);
        ctx.env.set(
            "DM_NVN_SHMAP_LEARNED",
            &dest.join("learned_map.tsv").to_string_lossy(),
        );
        ctx.env.set("GAMEAPP_LIVE_THREAD", "1");
        let n = learned_keys(&ctx.docs, &tid, &chain).len();
        log.line(&match other_chain {
            Some(own) => format!(
                "live shaders: the game's own engine takes chain {chain}, this app translates for {own}: a shader missing from the library is drawn without and kept for a later build; {n} learned in earlier sessions"
            ),
            None => format!(
                "live shaders: {mode} -- a shader missing from the library is translated while the game runs{}; {n} learned in earlier sessions",
                if mode == "pause" { " (the game pauses a moment for it)" } else { " (drawn a moment later)" }
            ),
        });
        let queue = ctx.live.clone();
        let mem = ctx.mem.clone();
        let spawned = std::thread::Builder::new()
            .name("live-shaders".into())
            .spawn(move || {
                // shaders the app had no translator for yet (`XLATE_ABSENT`: no room for it beside the game), and those asked for since: all of them again at `next_try`
                let mut waiting: Vec<LiveEntry> = Vec::new();
                let (mut tries, mut next_try) = (0u32, Instant::now());
                let mut worked = false;
                // shaders whose Metal text is asked for: one at a time, after those the library lacks, for which the game may stand still
                let mut texts: std::collections::VecDeque<LiveEntry> = Default::default();
                loop {
                    let idle = texts.is_empty() || (tries > 0 && Instant::now() < next_try);
                    let Some(mut batch) = queue.next(if idle { 1000 } else { 0 }) else {
                        return;
                    };
                    if capture_only {
                        let entries: Vec<LiveEntry> = batch
                            .into_iter()
                            .map(|(key, ctl, code)| LiveEntry { key, ctl, code })
                            .collect();
                        if !entries.is_empty() {
                            if let Err(e) = keep_raw(&lc, &tid, &entries) {
                                lc.log.line(&format!("live shaders: [RED] {} missing shader(s) could not be kept: {e}", entries.len()));
                            }
                            for e in &entries {
                                queue.done(&e.key, None);
                            }
                            count[1].fetch_add(entries.len(), Ordering::SeqCst);
                        }
                        continue;
                    }
                    batch.retain_mut(|(name, ctl, code)| {
                        let Some(key) = crate::live::text_ask(name) else {
                            return true;
                        };
                        texts.push_back(LiveEntry {
                            key: key.to_string(),
                            ctl: std::mem::take(ctl),
                            code: std::mem::take(code),
                        });
                        false
                    });
                    let too_early = tries > 0 && Instant::now() < next_try;
                    if batch.is_empty()
                        && waiting.is_empty()
                        && !too_early
                        && let Some(t) = texts.pop_front()
                    {
                        let name = format!("{}{}", t.key, crate::live::TEXT_ASK);
                        let made = learn_text(&lc, &t, &tid, &chain, &pack, &crate::log::NullLog);
                        worked = true;
                        match made {
                            Ok(stage) => {
                                tries = 0;
                                count[0].fetch_add(1, Ordering::SeqCst);
                                queue.done(&name, Some(&stage));
                            }
                            // no room for the translator beside the game: later, as for the others
                            Err(why) if translator_may_come(&why) && tries < LIVE_ABSENT_TRIES => {
                                tries += 1;
                                next_try = Instant::now() + LIVE_ABSENT_PAUSE * tries;
                                queue.postpone(&name);
                                texts.push_front(t);
                            }
                            Err(why) => {
                                count[1].fetch_add(1, Ordering::SeqCst);
                                lc.log.line(&format!("live shaders: [RED] {}: Metal refused its converted library, and it has no Metal text: {why}", t.key));
                                queue.done(&name, None);
                            }
                        }
                        continue;
                    }
                    if batch.is_empty() && (waiting.is_empty() || too_early) {
                        if std::mem::take(&mut worked) {
                            // a second without a new shader: the translator's heap goes back to the game
                            crate::sys::mem::collect_shader_bridge_gc();
                            mem.trim();
                        }
                        continue;
                    }
                    let t0 = Instant::now();
                    let entries: Vec<LiveEntry> = batch
                        .into_iter()
                        .map(|(key, ctl, code)| LiveEntry { key, ctl, code })
                        .collect();
                    if too_early {
                        // the translator was not there a moment ago: these wait with the others, the game does not stand still for each of them
                        let _ = keep_raw(&lc, &tid, &entries);
                        for e in &entries {
                            queue.postpone(&e.key);
                        }
                        waiting.extend(entries);
                        continue;
                    }
                    let entries: Vec<LiveEntry> = std::mem::take(&mut waiting)
                        .into_iter()
                        .chain(entries)
                        .collect();
                    let (mut ok, mut bad) = (BTreeMap::new(), BTreeMap::new());
                    let mut rest = &entries[..];
                    while !rest.is_empty() {
                        let (now, later) = rest.split_at(rest.len().min(live_width(mem.available())));
                        let (o, b) = match learn_shaders(
                            &lc,
                            now,
                            &tid,
                            &chain,
                            &pack,
                            &crate::log::NullLog,
                        ) {
                            Ok(r) => r,
                            Err(e) => (
                                BTreeMap::new(),
                                now.iter()
                                    .map(|en| (en.key.clone(), format!("translation failed: {e}")))
                                    .collect(),
                            ),
                        };
                        worked = true;
                        // each as soon as it is there: the game may stand still for it
                        for (k, st) in &o {
                            queue.done(k, Some(st));
                        }
                        // the translator is not there for one: it is not for the others either
                        let absent = b.values().find(|why| translator_may_come(why)).cloned();
                        ok.extend(o);
                        bad.extend(b);
                        rest = later;
                        if queue.is_stopped() || absent.is_some() {
                            let _ = keep_raw(&lc, &tid, rest); // the game ends, or they wait: their bytes are there for the next start
                            if let Some(why) = absent {
                                bad.extend(rest.iter().map(|e| (e.key.clone(), why.clone())));
                            }
                            break;
                        }
                    }
                    let absent: BTreeMap<String, String> = bad
                        .iter()
                        .filter(|(_, why)| translator_may_come(why))
                        .map(|(k, why)| (k.clone(), why.clone()))
                        .collect();
                    if absent.is_empty() {
                        tries = 0;
                    } else if tries < LIVE_ABSENT_TRIES {
                        tries += 1;
                        let pause = LIVE_ABSENT_PAUSE * tries;
                        next_try = Instant::now() + pause;
                        lc.log.line(&format!(
                            "live shaders: {} wait for the translator, asked again in {} s ({tries} of {LIVE_ABSENT_TRIES}): {}",
                            absent.len(),
                            pause.as_secs(),
                            absent.values().next().map(String::as_str).unwrap_or("")
                        ));
                        for k in absent.keys() {
                            queue.postpone(k);
                            bad.remove(k);
                        }
                        waiting = entries
                            .into_iter()
                            .filter(|e| absent.contains_key(&e.key))
                            .collect();
                    }
                    for (k, why) in &bad {
                        queue.done(k, None);
                        lc.log
                            .line(&format!("live shaders: [RED] {k} refused: {why}"));
                    }
                    count[0].fetch_add(ok.len(), Ordering::SeqCst);
                    count[1].fetch_add(bad.len(), Ordering::SeqCst);
                    // The game needs the memory more: what the translation freed goes back
                    mem.trim();
                    if ok.is_empty() && bad.is_empty() {
                        continue;
                    }
                    lc.log.line(&format!(
                        "live shaders: {} translated in {:.1} s ({}){}",
                        ok.len(),
                        t0.elapsed().as_secs_f64(),
                        ok.iter()
                            .map(|(k, v)| format!("{k} {v}"))
                            .collect::<Vec<_>>()
                            .join(", "),
                        if bad.is_empty() {
                            String::new()
                        } else {
                            format!(", {} refused", bad.len())
                        }
                    ));
                }
            });
        match spawned {
            Ok(t) => me.thread = Some(t),
            // no thread: the host must not hand shaders to a queue nobody reads (`GAMEAPP_LIVE_THREAD` is what wires its hook); the boot goes on without (review r3 §5.8: a release build
            // aborts on a panic, so `expect` here ended the app over a missing convenience)
            Err(e) => {
                ctx.env.remove("GAMEAPP_LIVE_THREAD");
                log.line(&format!("live shaders: [RED] the live translation thread could not be started ({e}): a shader missing from the library is drawn without"));
            }
        }
        me
    }

    /// After the boot: no more live translation.
    pub fn stop(&mut self) {
        let Some(t) = self.thread.take() else { return };
        self.queue.stop();
        let t0 = Instant::now();
        while !t.is_finished() && t0.elapsed().as_secs() < 30 {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        if t.is_finished() {
            let _ = t.join();
        }
        self.env.remove("GAMEAPP_LIVE_THREAD");
        if self.capture_only {
            self.queue.set_mode_override(None);
            self.log.line(&format!(
                "live shaders: this session met {} shader(s) the library lacks: they are kept for a build for this app's engine",
                self.count[1].load(Ordering::SeqCst)
            ));
            return;
        }
        self.log.line(&format!(
            "live shaders: this session translated {} shader(s) the library lacked ({} refused); they are kept for the next starts",
            self.count[0].load(Ordering::SeqCst),
            self.count[1].load(Ordering::SeqCst)
        ));
    }
}

/// `ibuilder-nup`'s folder of the other programs' RomFS images beside a version's RomFS.img (`ibuilder_nup::extract::PROGRAMS`,
/// upstream `pack_nup.PROGRAMS`); the pipeline does not depend on `ibuilder-nup`, so the name is repeated here (a test pins both).
pub(crate) const ROMFS_PROGRAMS: &str = "romfs_programs";
/// The folder name an earlier port of this function looked in (never written by `ibuilder-nup`): still read, after `romfs_programs/`.
const LEGACY_PROGRAMS: &str = "programs";

/// Discover sibling program RomFS images or directories beside `romfs` (`ibuilder-nup`'s
/// `<extract>/romfs_programs/<idx>.img`, or multi-program `<extract>/program/<name>/{romfs,RomFS.img}`),
/// sorted deterministically for `SplitRequest::sibling_roms` (`--sibling-roms`). As upstream
/// `build_ipa_from_nsp.py` (`files_with_suffix(progs, '.img')`), an image still marked `<idx>.img.staged` is left out.
pub fn discover_sibling_roms(romfs: &Path) -> Vec<PathBuf> {
    let Some(parent) = romfs.parent() else {
        return Vec::new();
    };
    let mut out: Vec<PathBuf> = Vec::new();
    // 1. `ibuilder-nup`: `<extract>/romfs_programs/<idx>.img` (R9-H10; `programs/` read too, for a folder an earlier build left)
    for dir in [ROMFS_PROGRAMS, LEGACY_PROGRAMS] {
        let Ok(rd) = fs::read_dir(parent.join(dir)) else {
            continue;
        };
        let mut imgs: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_file() && p.extension().and_then(|e| e.to_str()) == Some("img"))
            .filter(|p| {
                let mut staged = p.as_os_str().to_owned();
                staged.push(".staged");
                !Path::new(&staged).is_file()
            })
            .collect();
        imgs.sort();
        out.extend(imgs);
        if !out.is_empty() {
            break;
        }
    }
    // 2. Multi-program extraction layout: `<extract>/program/<name>/{romfs,RomFS.img}`
    let program_dir = parent.join("program");
    if let Ok(rd) = fs::read_dir(&program_dir) {
        let mut subdirs: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        subdirs.sort();
        for sub in subdirs {
            let rf_dir = sub.join("romfs");
            let rf_img = sub.join("RomFS.img");
            if rf_dir.is_dir() {
                out.push(rf_dir);
            } else if rf_img.is_file() {
                out.push(rf_img);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::log::MemLog;
    use crate::memory::FakeMem;
    use std::time::Duration;

    #[test]
    fn a_guessed_profile_that_gained_the_key_skip_makes_the_device_library_again() {
        let t = crate::testutil::TempDir::new("key-skip");
        let d = t.path();
        let tid = "0100BBBB00000000";
        let ctx = Ctx::builder(d).build();
        let (table, pack) = (ctx.docs.derived_dir(tid), d.join("pack"));
        let head = "# Provisional game profile\ntitle_id\t0100BBBB00000000\n";
        let skip = format!("{head}shader_key_skip\t0x7d0+0x18\n");
        crate::testutil::write(table.join("game.tsv"), &skip);
        crate::testutil::write(pack.join("game.tsv"), head);
        crate::testutil::write(pack.join("pack.txt"), "made\ton this device\n");
        assert_eq!(
            stale_key_skip(&ctx, tid, &pack).as_deref(),
            Some("shader_key_skip changed (none -> 0x7d0+0x18)")
        );
        crate::testutil::write(pack.join("game.tsv"), &skip);
        assert_eq!(stale_key_skip(&ctx, tid, &pack), None);
        crate::testutil::write(pack.join("game.tsv"), head);
        crate::testutil::write(pack.join("pack.txt"), "made\ton the Mac\n");
        assert_eq!(stale_key_skip(&ctx, tid, &pack), None);
        // a registered game's table is not looked at
        crate::testutil::write(pack.join("pack.txt"), "made\ton this device\n");
        crate::testutil::write(table.join("game.tsv"), "shader_key_skip\t0x7d0+0x18\n");
        assert_eq!(stale_key_skip(&ctx, tid, &pack), None);
    }

    #[test]
    fn the_old_libraries_go_only_when_the_build_fits_thanks_to_their_room() {
        const G: u64 = 1 << 30;
        let room = |have: u64, need: u64, old: u64| room_for_build(have as i64, need, old);
        assert_eq!(room(20 * G, 8 * G, 2 * G), Room::Fits);
        assert_eq!(
            room(9 * G, 8 * G, 2 * G),
            Room::Fits,
            "it fits beside them: they are not in the free space"
        );
        assert_eq!(room(7 * G, 8 * G, 2 * G), Room::WithoutTheOld);
        assert_eq!(
            room(5 * G, 8 * G, 2 * G),
            Room::TooLittle,
            "not even without them: refused, and they stay"
        );
        assert_eq!(room(7 * G, 8 * G, 0), Room::TooLittle);
        assert_eq!(
            room_for_build(-1, 8 * G, 2 * G),
            Room::Fits,
            "free space unknown: the gate is skipped, they stay"
        );
    }

    /// The room is made with what is missed the least first, and no more of it than the build needs
    #[test]
    fn the_least_missed_libraries_make_room_first() {
        let d = crate::testutil::TempDir::new("make-room");
        let (pack, work) = (d.join("T"), d.join("T.work"));
        let files = [
            work.join("prev/b-x.img"),
            pack.join("b-old.img"),
            pack.join("b-x.img"),
            pack.join("b-x.img.digests"),
            pack.join("shader_map.tsv"),
        ];
        let left = || files.each_ref().map(|f| f.exists());
        let ctx = Ctx::builder(d.path()).build();
        for (free, own, want) in [
            (90, true, [false, true, true, true, true]),
            (80, true, [false, false, true, true, true]),
            (70, true, [false, false, false, true, true]),
            (0, true, [false, false, false, false, true]),
            // a partial library that is being completed is not of those
            (0, false, [false, false, true, true, true]),
        ] {
            for f in &files {
                crate::testutil::write(f, "0123456789");
            }
            make_room(&ctx, old_libraries(&pack, &work, "x", own), free, 100);
            assert_eq!(left(), want, "{free} {own}");
        }
    }

    #[test]
    fn the_build_summary_lines_read() {
        assert_eq!(
            parse_cache_line("shader cache: hit 12, rebuilt 300"),
            Some((12, 300))
        );
        assert_eq!(
            parse_cache_line("shader cache: /x/y, 1.0 GB after this build"),
            None
        );
        assert_eq!(parse_progress("compiling: 12/300 shaders"), Some((12, 300)));
        assert_eq!(parse_progress("  translating: 3/5 shaders"), Some((3, 5)));
        for not in [
            "cache check: 0/300 shaders",
            "cache check: 300/300 shaders",
            "compiling RT library: 1/2 shaders",
            "c1_full.tsv: not proven bounded: 12 shaders",
        ] {
            assert_eq!(parse_progress(not), None, "{not}");
        }
        let d = crate::testutil::TempDir::new("prev-line");
        let out = d.join("out");
        assert_eq!(previous_library_line(&out), None);
        crate::testutil::write(
            out.join(PREV_LIBRARY).join(PREV_REUSE),
            "state\tused\nentries\t50\nlooked\t51\nhits\t49\n",
        );
        assert_eq!(
            previous_library_line(&out).unwrap(),
            "stage 3 shaders: 49 of 51 shaders taken from the previous library (unchanged since it was built; it held 50)"
        );
        crate::testutil::write(
            out.join(PREV_LIBRARY).join(PREV_REUSE),
            "state\tnot used: no digests table\n",
        );
        assert!(
            previous_library_line(&out)
                .unwrap()
                .contains("was not used: no digests table: every shader is translated")
        );
    }

    /// B6: a library waiting in the work folder survives the folder being started again for other inputs, does not make it look like a killed run's, and goes with
    /// `drop_previous_library` (the folder too when nothing else is in it)
    #[test]
    fn a_library_waits_in_the_work_folder() {
        let d = crate::testutil::TempDir::new("prev-waits");
        let work = d.join("T.work");
        crate::testutil::write(work.join("prev/b-x.img"), "OLD");
        crate::testutil::write(work.join("prev/b-x.img.digests"), "TABLE");
        assert!(
            !work_left_behind(&work),
            "a folder with only the previous library is no killed run's"
        );
        let mut r = ShaderResume::new(&work, "sig");
        assert!(!r.open());
        assert!(
            is_file(&work.join("prev/b-x.img.digests")),
            "starting the folder again keeps the previous library"
        );
        assert!(work_left_behind(&work));
        drop_previous_library(&work);
        assert!(!work.join(PREV_LIBRARY).exists() && work.exists());
        // only the previous library in the folder: dropping it removes the folder
        let other = d.join("U.work");
        crate::testutil::write(other.join("prev/b-x.img"), "OLD");
        drop_previous_library(&other);
        assert!(!other.exists());
    }

    fn lib(pack: &std::path::Path) -> Option<String> {
        fs::read_to_string(pack.join("b-x.img")).ok()
    }

    /// The pulling decision reads the game.tsv the build copies into `work/profile/<tid>`: a profile turning pso_mtl4 on gets its Metal 4 libraries (`work/profile` itself holds no
    /// game.tsv, and reading it there always said no).
    #[test]
    fn the_pulling_decision_reads_the_profile_the_build_copies() {
        let d = crate::testutil::TempDir::new("pull-profile");
        let work = d.join("work");
        let tid = "0100DFA027504000";
        crate::testutil::write(work_profile(&work, tid).join("game.tsv"), "pso_mtl4\ton\n");
        let cfg = crate::config::Config::new();
        assert!(shader_pulling_wanted(&work_profile(&work, tid), &cfg));
        let forced = crate::env::rust_option("IBUILDER_SHADER_PULL").as_deref() == Some("1");
        assert!(
            forced || !shader_pulling_wanted(&work.join("profile"), &cfg),
            "the parent holds no game.tsv"
        );
        // Upstream retired `pso_mtl4` from `game.tsv`: omitting it must still build pulling libraries,
        // while explicit `pso_mtl4\toff` still disables them.
        crate::testutil::write(
            work_profile(&work, tid).join("game.tsv"),
            "modules\tmain sdk\n",
        );
        assert!(shader_pulling_wanted(&work_profile(&work, tid), &cfg));
        crate::testutil::write(work_profile(&work, tid).join("game.tsv"), "pso_mtl4\toff\n");
        assert!(forced || !shader_pulling_wanted(&work_profile(&work, tid), &cfg));
    }

    /// Review r3 §4.6: the old library stays until the new pack is in its place; a pack that cannot be put there leaves the old one as it was and nothing beside it.
    #[test]
    fn a_pack_that_cannot_be_put_in_place_leaves_the_old_library() {
        let d = crate::testutil::TempDir::new("install-pack");
        let pack = d.join("0100DFA027504000");
        crate::testutil::write(pack.join("b-x.img"), "OLD");
        let tmp = with_ext(&pack, ".part"); // never made: the rename fails
        assert!(install_pack(&tmp, &pack).is_err());
        assert_eq!(lib(&pack).as_deref(), Some("OLD"));
        assert_eq!(
            list_names(d.path()),
            ["0100DFA027504000"],
            "nothing left beside it"
        );
        // and a pack that is there replaces the old one, leaving nothing beside it
        crate::testutil::write(tmp.join("b-x.img"), "NEW");
        install_pack(&tmp, &pack).unwrap();
        assert_eq!(lib(&pack).as_deref(), Some("NEW"));
        assert_eq!(list_names(d.path()), ["0100DFA027504000"]);
        // a first install (no old pack)
        let pack2 = d.join("0100000000010000");
        let tmp2 = with_ext(&pack2, ".part");
        crate::testutil::write(tmp2.join("b-x.img"), "FIRST");
        install_pack(&tmp2, &pack2).unwrap();
        assert_eq!(lib(&pack2).as_deref(), Some("FIRST"));
        assert!(!tmp2.exists());
    }

    /// Review r4 §4.1: a kill between `install_pack`'s two renames leaves `<id>.old` and no `<id>`. That is the game's only library: `recover_pack` puts it back, and an install that
    /// comes first never removes it before the new pack is in place, nor when the new pack cannot be put there.
    #[test]
    fn the_only_copy_of_a_library_survives_a_kill_between_the_renames_and_a_second_failure() {
        let d = crate::testutil::TempDir::new("install-pack-old");
        let pack = d.join("0100DFA027504000");
        let old = with_ext(&pack, ".old");
        let tmp = with_ext(&pack, ".part");
        // the kill's state: the previous library aside, no pack
        crate::testutil::write(old.join("b-x.img"), "OLD");
        // a second install that fails (its pack is not there): the only copy is put back, not removed
        assert!(install_pack(&tmp, &pack).is_err());
        assert_eq!(
            lib(&pack).as_deref(),
            Some("OLD"),
            "the only copy is back in place"
        );
        assert_eq!(list_names(d.path()), ["0100DFA027504000"]);
        // the kill's state again, then an install that works: the new pack in place, the old one gone
        fs::rename(&pack, &old).unwrap();
        crate::testutil::write(tmp.join("b-x.img"), "NEW");
        install_pack(&tmp, &pack).unwrap();
        assert_eq!(lib(&pack).as_deref(), Some("NEW"));
        assert_eq!(list_names(d.path()), ["0100DFA027504000"]);
        // the next start after the kill: recover_pack puts the library back
        fs::rename(&pack, &old).unwrap();
        let what = recover_pack(&pack).expect("something to do");
        assert!(what.contains("put back"), "{what}");
        assert_eq!(lib(&pack).as_deref(), Some("NEW"));
        assert!(!old.exists());
        assert_eq!(recover_pack(&pack), None, "nothing to do the second time");
        // an `.old` beside a pack in place: an install that finished but for its last removal; the pack stays, the `.old` goes
        crate::testutil::write(old.join("b-x.img"), "OLDER");
        assert!(recover_pack(&pack).unwrap().contains("removed"));
        assert_eq!(lib(&pack).as_deref(), Some("NEW"));
        assert!(!old.exists());
        // and an install with an `.old` beside the pack: the earlier generation goes, the pack in place becomes the fallback until the new one is there
        crate::testutil::write(old.join("b-x.img"), "OLDER");
        crate::testutil::write(tmp.join("b-x.img"), "NEWER");
        install_pack(&tmp, &pack).unwrap();
        assert_eq!(lib(&pack).as_deref(), Some("NEWER"));
        assert_eq!(list_names(d.path()), ["0100DFA027504000"]);
    }

    /// G-1.6: a library the full disk kept out of its pack is where the next build looks, whichever of the two files had moved.
    #[test]
    fn a_library_that_could_not_be_installed_waits_for_the_next_build() {
        let d = crate::testutil::TempDir::new("failed-library");
        let (work, tmp) = (d.join("g.work"), d.join("g.part"));
        let out = work.join("out");
        crate::testutil::write(tmp.join("b-x.img"), "LIB");
        crate::testutil::write(out.join("b-x.img.digests"), "TABLE");
        crate::testutil::write(work.join("prev/b-x.img"), "OLDER");
        assert_eq!(digests_file("x"), "b-x.img.digests");
        keep_failed_library(&work, &tmp, &out, "x");
        let prev = work.join(PREV_LIBRARY);
        assert!(has_library_and_table(&prev, "x"));
        assert_eq!(read_text(&prev.join("b-x.img")).unwrap(), "LIB");
        assert!(!out.exists() && is_file(&work.join(KEPT_SPLIT)));
        // a library with no table: nothing can be taken from it, its room is given back
        fs::remove_dir_all(&prev).unwrap();
        crate::testutil::write(tmp.join("b-x.img"), "LIB");
        keep_failed_library(&work, &tmp, &out, "x");
        assert!(!prev.exists());
    }

    /// The cache's size and its chain folder's size in one walk are what two `folder_bytes` walks said (a link is followed for its size, never walked into).
    #[test]
    fn the_cache_sizes_of_one_walk_are_those_of_two() {
        let d = crate::testutil::TempDir::new("cache-sizes");
        let cas = d.join("shadercache");
        let chain = cas.join("cas-abc.dmsb");
        for i in 0..40 {
            crate::testutil::write(
                chain
                    .join(format!("{:02x}", i % 7))
                    .join(format!("{i:064x}")),
                vec![b'x'; i * 13],
            );
        }
        crate::testutil::write(cas.join("loose.bin"), "12345");
        crate::testutil::write(cas.join("other/deep/f"), "abc");
        #[cfg(unix)]
        std::os::unix::fs::symlink(cas.join("loose.bin"), cas.join("link")).unwrap();
        assert_eq!(
            cache_sizes(&cas, &chain),
            (folder_bytes(&cas), folder_bytes(&chain))
        );
        assert!(folder_bytes(&chain) > 0);
        assert_eq!(cache_sizes(&d.join("none"), &chain), (0, 0));
        // review r5 P17: the same folders spelt another way (`x/../shadercache`, a trailing `.`) still find the chain's entry
        std::fs::create_dir_all(d.join("x")).unwrap();
        let other = d.join("x").join("..").join("shadercache");
        assert_eq!(
            cache_sizes(&other, &chain),
            (folder_bytes(&cas), folder_bytes(&chain))
        );
        assert_eq!(
            cache_sizes(&cas, &other.join("cas-abc.dmsb")),
            (folder_bytes(&cas), folder_bytes(&chain))
        );
    }

    /// The progress line of the split is forwarded at once, and the memory line it triggers at most every 15 s; the rate limiter's lock is not held while the app's log runs
    /// (a log that comes back into the limiter would otherwise wait for itself).
    #[test]
    fn the_split_log_forwards_every_line_and_the_memory_line_every_15_seconds() {
        let log = MemLog::default();
        let mem = FakeMem::default();
        let split = SplitLog {
            inner: &log,
            mem: &mem,
            last: Mutex::new(
                Instant::now()
                    .checked_sub(Duration::from_secs(20))
                    .unwrap_or_else(Instant::now),
            ),
        };
        split.line("progress: 10/100");
        split.line("progress: 11/100");
        split.line("not a progress line");
        let lines = log.lines();
        assert_eq!(
            lines.iter().filter(|l| l.starts_with("progress:")).count(),
            2,
            "{lines:?}"
        );
        assert_eq!(
            lines
                .iter()
                .filter(|l| l.contains("[mem:reading 10/100]"))
                .count(),
            1,
            "{lines:?}"
        );
        assert!(lines.contains(&"not a progress line".to_string()));
        assert!(
            split.last.try_lock().is_ok(),
            "the limiter's lock is free after a line"
        );
    }

    /// A GL / Vulkan layer pack built on this device with AIR wanted records `air_emit` (and the compiler's fingerprint) as an NVN pack does: without the rows
    /// `stale_air_emit` said "built without AIR" and the layer library was set aside and made again at every run
    #[test]
    fn a_layer_pack_built_with_air_is_not_stale_for_air() {
        struct LayerStub;
        impl crate::adapters::ShaderBackend for LayerStub {
            fn split_version(&self) -> String {
                "1".into()
            }
            fn air_compiler_fp(&self) -> Option<String> {
                Some("fp1".into())
            }
            fn layer_version(&self) -> String {
                "lv".into()
            }
            fn build_layer(
                &self,
                req: &crate::adapters::LayerRequest<'_>,
                _: &dyn crate::log::Log,
            ) -> crate::error::Result<Option<crate::adapters::LayerResult>> {
                fs::create_dir_all(req.out_dir.join("vk/msl"))?;
                fs::write(
                    req.out_dir.join("vk/vk_shaders.tsv"),
                    "k\tcomp:1,1,1\t\tmsl/k.metal\n",
                )?;
                Ok(Some(crate::adapters::LayerResult {
                    api: "vk".into(),
                    shaders: 1,
                    lines: vec![],
                    air: usize::from(req.air),
                }))
            }
            fn split(
                &self,
                _: &crate::adapters::SplitRequest<'_>,
                _: &dyn crate::log::Log,
            ) -> crate::error::Result<crate::adapters::SplitResult> {
                unreachable!()
            }
            fn build(
                &self,
                _: &crate::adapters::BuildRequest<'_>,
                _: &mut dyn FnMut(&str),
            ) -> crate::error::Result<std::path::PathBuf> {
                unreachable!()
            }
            fn live_translate(
                &self,
                _: &crate::adapters::LiveRequest<'_>,
                _: &dyn crate::log::Log,
            ) -> crate::error::Result<crate::adapters::LiveResult> {
                unreachable!()
            }
        }
        for on in [true, false] {
            let d = crate::testutil::TempDir::new("layer-air");
            let mut ctx = Ctx::builder(d.path()).build();
            let backend: Arc<dyn crate::adapters::ShaderBackend> = Arc::new(LayerStub);
            ctx.adapters.shaders = Some(backend.clone());
            crate::testutil::write(
                ctx.docs.app_settings(),
                if on {
                    "shader_air_emit\t1\n"
                } else {
                    "shader_air_emit\t0\n"
                },
            );
            let pack = d.path().join("packs/0100000000010000");
            fs::create_dir_all(pack.parent().unwrap()).unwrap();
            // a capture a kill cut short goes before the library is built; the whole ones stay
            let caps = ctx.docs.game_dir("0100000000010000").join("vk_capture");
            crate::testutil::write(caps.join("a.spv"), "whole");
            crate::testutil::write(caps.join("b.spv.123.tmp"), "cut");
            let tools = crate::mock::mock_tools();
            let none = std::path::Path::new("/nonexistent");
            let made = crate::layers::try_layers(
                &ctx,
                &backend,
                &tools,
                "0100000000010000",
                "c",
                none,
                none,
                &[],
                "-",
                "1",
                &[],
                &d.path().join("work"),
                1,
                &pack,
                &mut false,
            )
            .unwrap();
            assert_eq!(made.as_deref(), Some(pack.as_path()));
            assert!(caps.join("a.spv").is_file() && !caps.join("b.spv.123.tmp").exists());
            assert_eq!(pack_air_emit(&pack), on);
            let txt = read_text(&pack.join("pack.txt")).unwrap();
            assert_eq!(txt.contains("air_emit_fp\tfp1\n"), on, "{txt}");
            assert!(stale_air_emit(&ctx, &pack).is_none(), "{txt}");
            assert_eq!(crate::layers::current(&pack, "lv"), Some("vk"));
        }
    }

    #[test]
    fn stale_air_emit_upgrades_on_device_packs_only() {
        struct AirStub(&'static str);
        impl crate::adapters::ShaderBackend for AirStub {
            fn split_version(&self) -> String {
                "1".into()
            }
            fn air_compiler_fp(&self) -> Option<String> {
                Some(self.0.into())
            }
            fn split(
                &self,
                _: &crate::adapters::SplitRequest<'_>,
                _: &dyn crate::log::Log,
            ) -> crate::error::Result<crate::adapters::SplitResult> {
                unreachable!()
            }
            fn build(
                &self,
                _: &crate::adapters::BuildRequest<'_>,
                _: &mut dyn FnMut(&str),
            ) -> crate::error::Result<std::path::PathBuf> {
                unreachable!()
            }
            fn live_translate(
                &self,
                _: &crate::adapters::LiveRequest<'_>,
                _: &dyn crate::log::Log,
            ) -> crate::error::Result<crate::adapters::LiveResult> {
                unreachable!()
            }
        }
        let d = crate::testutil::TempDir::new("air-stale");
        let pack = d.path().join("pack");
        fs::create_dir_all(&pack).unwrap();
        let mut ctx = Ctx::builder(d.path()).build();
        crate::testutil::write(ctx.docs.app_settings(), "shader_air_emit\t1\n");
        ctx.adapters.shaders = Some(std::sync::Arc::new(AirStub("fp_new")));

        // On-device .metal pack -> stale
        crate::testutil::write(pack.join("pack.txt"), "made\ton this device, 2026\n");
        assert!(stale_air_emit(&ctx, &pack).is_some());

        // On-device AIR pack with old fp -> stale
        crate::testutil::write(
            pack.join("pack.txt"),
            "made\ton this device, 2026\nair_emit\t1\nair_emit_fp\tfp_old\n",
        );
        assert!(stale_air_emit(&ctx, &pack).is_some());

        // On-device AIR pack with matching fp -> current
        crate::testutil::write(
            pack.join("pack.txt"),
            "made\ton this device, 2026\nair_emit\t1\nair_emit_fp\tfp_new\n",
        );
        assert!(stale_air_emit(&ctx, &pack).is_none());

        // Imported Mac pack -> never invalidated
        crate::testutil::write(pack.join("pack.txt"), "made\ton a Mac, 2026\n");
        assert!(stale_air_emit(&ctx, &pack).is_none());
        // AIR switched off: the on-device AIR pack goes back to .metal, a .metal pack and an imported one stay
        crate::testutil::write(ctx.docs.app_settings(), "shader_air_emit\t0\n");
        crate::testutil::write(
            pack.join("pack.txt"),
            "made\ton this device, 2026\nair_emit\t1\nair_emit_fp\tfp_new\n",
        );
        assert!(stale_air_emit(&ctx, &pack).is_some());
        crate::testutil::write(pack.join("pack.txt"), "made\ton this device, 2026\n");
        assert!(stale_air_emit(&ctx, &pack).is_none());
        crate::testutil::write(pack.join("pack.txt"), "made\ton a Mac, 2026\nair_emit\t1\n");
        assert!(stale_air_emit(&ctx, &pack).is_none());
    }

    #[test]
    fn play_time_glslc_captures_change_the_captures_fingerprint() {
        let d = crate::testutil::TempDir::new("glslc-cap-fp");
        let tid = "0100111100000000";
        let prof_dir = d.path().join("profiles").join(tid);
        fs::create_dir_all(&prof_dir).unwrap();
        let prof_file = prof_dir.join("game.tsv");
        crate::testutil::write(&prof_file, "title_id\t0100111100000000\n");
        let ctx = Ctx::builder(d.path())
            .config(crate::config::Config::parse(&format!(
                "profile={}\n",
                prof_file.display()
            )))
            .build();
        assert_eq!(captures_fingerprint(&ctx), "-");
        let cap = ctx.docs.game_dir(tid).join("glslc_capture");
        crate::testutil::write(cap.join("._a.glslc"), "x");
        crate::testutil::write(cap.join("notes.txt"), "x");
        assert_eq!(captures_fingerprint(&ctx), "-", "only .glslc outputs count");
        crate::testutil::write(cap.join("a.glslc"), "abcd");
        let one = captures_fingerprint(&ctx);
        assert!(one.starts_with("glslc2:1:4:"), "{one}");
        assert!(captures_stale(&ctx, Some(&"-".to_string())).is_some());
        crate::testutil::write(cap.join("b.glslc"), "ef");
        let two = captures_fingerprint(&ctx);
        assert!(two.starts_with("glslc2:2:6:"), "{two}");
        assert!(captures_stale(&ctx, Some(&one)).is_some());
        assert!(captures_stale(&ctx, Some(&two)).is_none());
        // a pack made with captures, on a device that has none of them: kept, or the shaders they gave are lost
        let elsewhere = Ctx::builder(d.path().join("other")).build();
        assert_eq!(captures_fingerprint(&elsewhere), "-");
        assert!(captures_stale(&elsewhere, Some(&two)).is_none());
        assert!(captures_stale(&elsewhere, None).is_none());
        assert!(
            captures_stale(&ctx, None).is_some(),
            "captures nobody used yet"
        );
        let vk = ctx.docs.game_dir(tid).join("vk_capture");
        crate::testutil::write(vk.join("s.SPV"), "12345678");
        let both = captures_fingerprint(&ctx);
        assert!(
            both.starts_with("vk:1:8:") && both.contains(";glslc2:2:6:"),
            "{both}"
        );
    }

    #[test]
    fn air_emit_wanted_defaults_on_and_respects_per_game_override() {
        let d = crate::testutil::TempDir::new("air-wanted-override");
        let tid = "0100111100000000";
        let prof_dir = d.path().join("profiles").join(tid);
        fs::create_dir_all(&prof_dir).unwrap();
        let prof_file = prof_dir.join("game.tsv");
        crate::testutil::write(&prof_file, "title_id\t0100111100000000\n");
        let ctx = Ctx::builder(d.path())
            .config(crate::config::Config::parse(&format!(
                "profile={}\n",
                prof_file.display()
            )))
            .build();
        assert_eq!(ctx.title_id().as_deref(), Some(tid));

        // Unset global defaults to true (AIR Auto)
        assert!(crate::shaderpack::air_emit_wanted(&ctx));

        // Per-game override forces .metal even when global is on
        let game_settings = ctx.docs.game_dir(tid).join("settings.tsv");
        crate::testutil::write(&game_settings, "air_emit\t0\n");
        assert!(!crate::shaderpack::air_emit_wanted(&ctx));

        // Global off can be overridden per-game to 1
        crate::testutil::write(ctx.docs.app_settings(), "shader_air_emit\t0\n");
        crate::testutil::write(&game_settings, "air_emit\t1\n");
        assert!(crate::shaderpack::air_emit_wanted(&ctx));
    }

    #[test]
    fn parse_air_emit_line_extracts_counts_and_top_fallbacks() {
        assert_eq!(
            parse_air_emit_line(
                "air emit: 120 .metallib (4 _bx, 1 _bf, 2 _bv), 35 .metal fallback"
            ),
            Some((120, 35, None))
        );
        assert_eq!(
            parse_air_emit_line(
                "air emit: 120 .metallib (0 _bx, 0 _bf, 0 _bv), 35 .metal fallback; top fallbacks: stage:gs=20, refl:entry_discard=15"
            ),
            Some((120, 35, Some("stage:gs=20, refl:entry_discard=15".into())))
        );
        assert_eq!(parse_air_emit_line("something else"), None);
    }

    #[test]
    fn stale_inputs_and_none_marker_detect_game_update() {
        let d = crate::testutil::TempDir::new("stale-inputs");
        let romfs = d.path().join("RomFS.img");
        let exe_dir = d.path().join("exefs");
        fs::create_dir_all(&exe_dir).unwrap();
        let main = exe_dir.join("main");
        fs::write(&romfs, b"romfs-v1").unwrap();
        fs::write(&main, b"main-v1").unwrap();

        let mut ctx = Ctx::builder(d.path()).build();
        ctx.cfg.set("romfs", romfs.to_str().unwrap());
        ctx.cfg.set("exe_dir", exe_dir.to_str().unwrap());

        let rfp1 = file_fingerprint(&romfs);
        let mfp1 = file_fingerprint(&main);

        let pack = d.path().join("pack");
        fs::create_dir_all(&pack).unwrap();
        // Pack without romfs_fp/main_fp is kept
        crate::testutil::write(pack.join("pack.txt"), "made\ton this device, 2026\n");
        assert!(stale_inputs(&ctx, &pack).is_none());

        // Pack with matching fingerprints is kept
        crate::testutil::write(
            pack.join("pack.txt"),
            format!("made\ton this device, 2026\nromfs_fp\t{rfp1}\nmain_fp\t{mfp1}\n"),
        );
        assert!(stale_inputs(&ctx, &pack).is_none());

        let marker = format!("dlc -\nsplit 1\nromfs_fp {rfp1}\nmain_fp {mfp1}\n");
        assert!(none_marker_stale_inputs(&ctx, &marker).is_none());

        // After a game update changes RomFS, both pack and .none marker are stale
        fs::write(&romfs, b"romfs-v2-updated").unwrap();
        assert!(stale_inputs(&ctx, &pack).is_some());
        assert!(none_marker_stale_inputs(&ctx, &marker).is_some());

        // Missing file is not compared (stays non-stale)
        fs::remove_file(&romfs).unwrap();
        assert!(stale_inputs(&ctx, &pack).is_none());
        assert!(none_marker_stale_inputs(&ctx, &marker).is_none());
    }

    /// R9-M1: the sibling program RomFS are inputs of the split: the work signature, `pack.txt` and a `.none` marker follow them.
    #[test]
    fn siblings_change_the_signature_and_make_packs_stale() {
        let d = crate::testutil::TempDir::new("siblings-signature");
        let romfs = d.path().join("RomFS.img");
        let main = d.path().join("main");
        fs::write(&romfs, b"romfs").unwrap();
        fs::write(&main, b"main").unwrap();
        let sig = || shader_work_signature("s", "T", "c", &[], &romfs, &main, None);
        let alone = sig();
        assert_eq!(siblings_fingerprint(&romfs), "-");
        let mut ctx = Ctx::builder(d.path()).build();
        ctx.cfg.set("romfs", romfs.to_str().unwrap());
        let rfp = file_fingerprint(&romfs);
        let pack = d.path().join("pack");
        fs::create_dir_all(&pack).unwrap();
        crate::testutil::write(pack.join("pack.txt"), format!("romfs_fp\t{rfp}\n"));
        assert!(stale_inputs(&ctx, &pack).is_none());
        let marker = format!("split 1\nromfs_fp {rfp}\n");
        assert!(none_marker_stale_inputs(&ctx, &marker).is_none());

        let progs = d.path().join(ROMFS_PROGRAMS);
        fs::create_dir_all(&progs).unwrap();
        fs::write(progs.join("0.img"), b"switch 1 data").unwrap();
        let with = sig();
        assert_ne!(
            with, alone,
            "a sibling RomFS appearing changes the signature"
        );
        // a pack made when no sibling was seen is stale now; one that records the same siblings is not
        assert!(stale_inputs(&ctx, &pack).is_some());
        assert!(none_marker_stale_inputs(&ctx, &marker).is_some());
        let sfp = siblings_fingerprint(&romfs);
        crate::testutil::write(
            pack.join("pack.txt"),
            format!("romfs_fp\t{rfp}\nsiblings_fp\t{sfp}\n"),
        );
        assert!(stale_inputs(&ctx, &pack).is_none());
        let marker = format!("split 1\nromfs_fp {rfp}\nsiblings_fp {sfp}\n");
        assert!(none_marker_stale_inputs(&ctx, &marker).is_none());
        // a record of an earlier version (absolute paths) is not stale while nothing moved
        let old = siblings_fingerprint_from(&romfs, None);
        assert_ne!(old, sfp);
        let old_marker = format!("split 1\nromfs_fp {rfp}\nsiblings_fp {old}\n");
        assert!(none_marker_stale_inputs(&ctx, &old_marker).is_none());
        // the same extraction in another container (an app update moves it) keeps its fingerprint
        let moved = d.path().join("other-container");
        fs::create_dir_all(moved.join(ROMFS_PROGRAMS)).unwrap();
        fs::copy(&romfs, moved.join("RomFS.img")).unwrap();
        fs::copy(
            progs.join("0.img"),
            moved.join(ROMFS_PROGRAMS).join("0.img"),
        )
        .unwrap();
        assert_eq!(siblings_fingerprint(&moved.join("RomFS.img")), sfp);
        // the sibling changes: signature and records follow
        fs::write(progs.join("0.img"), b"switch 1 data, updated").unwrap();
        assert_ne!(sig(), with);
        assert!(stale_inputs(&ctx, &pack).is_some());
        assert!(none_marker_stale_inputs(&ctx, &marker).is_some());
    }

    #[test]
    fn discover_sibling_roms_finds_nup_and_program_layouts() {
        let d = crate::testutil::TempDir::new("sibling-roms-discover");
        let romfs = d.path().join("RomFS.img");
        fs::write(&romfs, b"main").unwrap();
        assert!(discover_sibling_roms(&romfs).is_empty());

        // ibuilder-nup layout: romfs_programs/<idx>.img (ignores stamp files and images still staged)
        let progs = d.path().join(ROMFS_PROGRAMS);
        fs::create_dir_all(&progs).unwrap();
        fs::write(progs.join("2.img"), b"p2").unwrap();
        fs::write(progs.join("1.img"), b"p1").unwrap();
        fs::write(progs.join("1.img.stamp"), b"s").unwrap();
        fs::write(progs.join("3.img"), b"p3").unwrap();
        fs::write(progs.join("3.img.staged"), b"").unwrap();
        // a legacy programs/ folder is not read when romfs_programs/ has images
        let legacy = d.path().join("programs");
        fs::create_dir_all(&legacy).unwrap();
        fs::write(legacy.join("9.img"), b"old").unwrap();

        // multi-program layout: program/<name>/{romfs,RomFS.img}
        let p_a = d.path().join("program/0100A/romfs");
        let p_b = d.path().join("program/0100B");
        fs::create_dir_all(&p_a).unwrap();
        fs::create_dir_all(&p_b).unwrap();
        fs::write(p_b.join("RomFS.img"), b"pb").unwrap();

        let found = discover_sibling_roms(&romfs);
        assert_eq!(
            found,
            vec![
                progs.join("1.img"),
                progs.join("2.img"),
                p_a,
                p_b.join("RomFS.img"),
            ]
        );
    }

    /// R9-H10: `ibuilder-nup` writes the other programs' images into `romfs_programs/` (its `PROGRAMS`); the name here must be the same.
    #[test]
    fn sibling_roms_folder_is_the_nup_crates() {
        assert_eq!(ROMFS_PROGRAMS, "romfs_programs");
        let src = include_str!("../../ibuilder-nup/src/extract.rs");
        assert!(src.contains("pub const PROGRAMS: &str = \"romfs_programs\";"));
        // a programs/ folder alone (an earlier build) is still read
        let d = crate::testutil::TempDir::new("sibling-roms-legacy");
        let romfs = d.path().join("RomFS.img");
        fs::write(&romfs, b"main").unwrap();
        let legacy = d.path().join("programs");
        fs::create_dir_all(&legacy).unwrap();
        fs::write(legacy.join("0.img"), b"p0").unwrap();
        assert_eq!(discover_sibling_roms(&romfs), vec![legacy.join("0.img")]);
    }

    #[test]
    fn apple10_only_pack_is_stale_on_pre_apple10_even_when_imported() {
        let d = crate::testutil::TempDir::new("apple10-only-stale");
        let pack = d.path().join("pack");
        fs::create_dir_all(&pack).unwrap();
        let ctx = Ctx::builder(d.path()).build();
        crate::testutil::write(pack.join("pack.txt"), "made\ton mac\napple10_only\t1\n");
        crate::testutil::write(ctx.docs.root().join("env.txt"), "IBUILDER_PV_FALLBACK=1\n");
        assert!(stale_build_options(&ctx, &pack).is_some());
    }
}
