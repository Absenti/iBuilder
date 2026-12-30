//! « Préparer les shaders »: a built game's Metal libraries compiled BEFORE its first session, so that the system's compile cache already holds them when the host asks.
//!
//! WHY LIBRARIES, AND ONLY THEM. At play time the engine compiles each library of a source pack at its first use (`[MTLDevice newLibraryWithSource:options:]`, paches/0007 `src_compile`: 28-525 ms
//! on an A17 Pro, ~1 s on a loaded Mac) and Metal's compile cache, keyed by the source text AND the compile options, serves it in 1-4 ms the next time (same app, any process). This module
//! walks the pack's libraries in the order a player needs them and compiles each one, with the options the engine uses (engine-patches-next/0548 pins them: `dm_prep_compile`), and keeps what it
//! did in `Documents/games/<id>/prepare.tsv` so a pause, a cancel, a kill or a heat stop resumes where it was. Pipelines are not prepared here: a render pipeline is only a cache hit for a
//! descriptor built exactly as a draw builds it, which takes a game's whole engine state, and that state is made once per process and frozen by the first game that uses it (docs/SHADERS-PREPARE.md);
//! the engine's own prewarm builds them while the game runs (0412 / 0415 / 0545), and now finds every library in the cache.
//!
//! WHAT IS HERE. The pure parts (the image index, the lists, the order, the state file, the worker policy) and the runner (`Job`): worker threads at a chosen QoS taking the next library, pausing for
//! heat, memory, the user or a build, counting hits (a compile of a few ms is the cache answering; hundreds of ms is a miss). The compile itself is a [`Compiler`]: the app's callback
//! (`ibuilder_prepare_set_compiler`) on a device, the engine's own entry on the Mac proofs (`tools/prepare/`). Nothing here knows Metal.
//!
//! The state file's header names the shader chain, the optimization level and a caller's stamp (what makes the system's compile cache stale: the OS version, the engine, the compile options; NOT the
//! app build, nothing in the cache is keyed by it). Another header means the rows are not trusted. The rows hold names and digests only, never a path (a reinstall moves the app's containers). When a
//! resume finds rows, a few of them are compiled again first: if they are not hits, the cache lost them (iOS purges a Caches folder under storage pressure) and the run starts over. A resume
//! counts the rows it finds as done from the first second (the run's `done` starts where the last run stopped), so the card does not look like it restarted.

use crate::sys::qos::{WorkerClass, set_worker_class};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::Write as _;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// A compile that takes less than this is Metal's cache answering (measured: 1-4 ms; a miss is 28 ms at the very least on an A17 Pro, usually hundreds).
pub const HIT_MS: f64 = 25.0;
/// How many MiB of distinct library SOURCE one run compiles, most needed first. Metal's compile cache is a ring of about 1 GiB per app (this Mac: `libraries.data`, 1,148,092,416 bytes, a new entry
/// takes the place of the oldest; iOS kept about 5,500-5,800 of Ocarina's libraries between two sessions, DEVICE-FINDINGS, engine-patches/0415, which at ~190 KB a library is the same gigabyte), and
/// an entry is about as big as its source: compiling more than the ring holds pushes the first ones out. So the cap is in bytes of source, not in libraries: a game of 55 KB libraries (Grizzy)
/// fits all of its distinct ones, one of 166 KB libraries (Ocarina) about 4,200 at 700 MiB. 700, not 900: the game compiles libraries of its own during play (the ones no list named) and they
/// need room in the same ring, or they push out the start of the game that this run took care to put last.
pub const DEFAULT_CAP_MIB: u64 = 700;
/// A library whose source is bigger than this and that no list names (no `S` / `C` / `R` / `M` row in `pso_user.tsv` or `pso_manifest.tsv`, not in `shader_seen.tsv`, not learned from play) is left
/// out of the plan: the game never asked for it. Ocarina has three of 2-5 MB (`63c503a42355558a_b`: 5.2 MB) that one library crashes MTLCompilerService (`XPC_ERROR_CONNECTION_INTERRUPTED`) and
/// each of them takes the room of 10-30 normal libraries in the ring. One a list does name stays where it is (its size goes to the log).
pub const HUGE_LIBRARY_BYTES: u64 = 1 << 20;
/// How long (ms) the run waits after the compiler service died (an XPC connection interrupted or invalid) before it compiles the next library, so that the service can start again.
pub const SERVICE_RESTART_PAUSE_MS: u64 = 2000;
/// What the app's compile callback puts at the head of an error when the compiler SERVICE died (not the library's source being wrong): `ibuilder_prepare_set_compiler`'s callback returns code 3 and the
/// core adds this tag. The core also recognizes the XPC words themselves in any error text ([`is_service_death`]).
pub const SERVICE_DEATH_TAG: &str = "[service] ";
/// The most libraries the boot refill (`boot_head`) hands the app: the head of a list of ~600 lines names a few hundred libraries; a game whose lists are all short names them all, and this bounds a
/// pathological list.
pub const BOOT_REFILL_MAX: usize = 1500;
/// The option bit of [`Compiler::compile`]: the library is compiled for size (engine-patches/0535, `DM_MTL_OPT_SIZE`, on by default).
pub const FLAG_SIZE: u32 = 1;
/// Option bit for `Config::flags`: kept for the ABI, it changes nothing any more. The compute kernels the game USES (a `C` row of a list, or a compute shader `shader_seen.tsv` / the played list names) are
/// always the most important libraries of the plan (`plan`), so the run compiles them last (see [`start`]); the other compute shaders of the pack keep their place.
pub const FLAG_COMPUTE_FIRST: u32 = 2;
/// Option bit for `Config::flags`: the library files this run reads are read with `F_NOCACHE` (the kernel keeps none of their pages). OFF by default, as it always was: nothing measured that it
/// helps the app (a library read twice, by the compile and the next game start, now comes from the disk each time), and it was turned on for every read with no number behind it.
pub const FLAG_NOCACHE: u32 = 4;
/// Option bit for `Config::flags`: the run is made with the Mac LAN forge on. Kept for the ABI; it has NO effect on the worker count (the phone compiles every shader itself, so the thermal rule is the normal one).
pub const FLAG_REMOTE: u32 = 8;
/// Option bit for `Config::flags`: the SCOPE of the run is « Début du jeu »: only the `played` and `seen` groups are prepared (what this device played plus `shader_seen.tsv`), in the plan's order
/// (compute kernels of those groups first). Without it the run is the whole plan. A run of this scope never writes `prepare.done` (that file says « the whole pack, up to this cap »): it writes
/// `prepare.start.done` instead (see [`start_done_cap_mib`]).
pub const FLAG_SCOPE_START: u32 = 16;
/// Option bit for `Config::flags`: the « Mode doux » (`prepare_cooling`): one worker at most, at background QoS (the caller's). It says nothing about heat by itself: whether heat pauses the run is
/// `FLAG_HEAT_PAUSE`. Live with [`Job::set_cooling`].
pub const FLAG_COOLING: u32 = 32;
/// Option bit for `Config::flags`: « Pause quand l'iPhone chauffe » (`prepare_heat_pause`, OFF by default: the user's choice). Without it the run never pauses nor drops a worker for the phone's
/// thermal state, at any state: it keeps the worker count and the priority it was given (Low performance mode is another rule and still applies). With it: thermal fair runs one worker, serious or
/// worse none (with `FLAG_COOLING`: one worker at fair too, none from serious on). Live with [`Job::set_heat_pause`].
pub const FLAG_HEAT_PAUSE: u32 = 64;

/// Whether library reads advise the kernel not to cache them (`FLAG_NOCACHE` of the run that is going; the default is not to).
static NOCACHE: AtomicBool = AtomicBool::new(false);

fn advise_nocache(f: &File) {
    advise_if(
        NOCACHE.load(Ordering::Relaxed),
        f,
        crate::sys::set_file_nocache,
    );
}

/// `apply(f)` when `on`: the one decision, with the advice injected so that a test can see whether it was given
fn advise_if(on: bool, f: &File, apply: impl FnOnce(&File)) {
    if on {
        apply(f);
    }
}

/// Whether a run's `flags` ask for `F_NOCACHE` reads
fn nocache_of(flags: u32) -> bool {
    flags & FLAG_NOCACHE != 0
}
/// Memory the app keeps for itself: the workers wait below this much available (iOS only; the simulator and a Mac answer none).
pub const MEMORY_FLOOR: u64 = 600 << 20;
/// A resume compiles this many of the libraries it believes done, spread over the list, to see whether the cache still has them.
pub const PROBE: usize = 6;
/// A row whose compile took at least this long (ms) is a trustworthy witness for the resume's probe (see `run`).
pub const PROBE_COLD_MS: i64 = 100;

// ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------
// The image index (dm/tools/romfs_image.py: DMROMFS1; the host's reader is `romfs_image_open`)

/// A file of the pack's library image: its name, where its bytes start and how many; `raw`, the file's own size when they are compressed (`ibuilder_libpack`), else the same.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageFile {
    pub name: String,
    pub offset: u64,
    pub size: u64,
    pub raw: u64,
}

fn le64(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}

/// The source stored as these bytes of a library image: themselves, or what their compressed record holds (`ibuilder_libpack`). For the app, which reads the boot head's libraries itself.
pub fn plain_source(stored: Vec<u8>) -> std::io::Result<Vec<u8>> {
    ibuilder_libpack::plain(stored)
}

/// The files of a DMROMFS1 image: a 32-byte header (`DMROMFS1`, index offset, index size, entry count), 24-byte entries (a, b, name offset u32, name length u16, type u8, flags u8), the
/// names after them; entry 0 is the root, whose children are consecutive. `None` for anything this does not read (a damaged pack is the host's to complain about; the preparation has nothing
/// to do). Every number comes from the file: sums are checked in u128, nothing is sliced before it is known to fit.
pub fn read_image_index(path: &Path) -> Option<Vec<ImageFile>> {
    let f = File::open(path).ok()?;
    advise_nocache(&f);
    let len = f.metadata().ok()?.len();
    let mut head = [0u8; 32];
    f.read_exact_at(&mut head, 0).ok()?;
    if &head[..8] != b"DMROMFS1" {
        return None;
    }
    let (ioff, isz, n) = (le64(&head, 8), le64(&head, 16), le64(&head, 24));
    const MAX_IMAGE_INDEX_BYTES: u64 = 128 << 20;
    if ioff < 32
        || !(1..=4_000_000).contains(&n)
        || isz > MAX_IMAGE_INDEX_BYTES
        || ioff as u128 + isz as u128 > len as u128
        || (n as u128) * 24 > isz as u128
    {
        return None;
    }
    let mut index = vec![0u8; isz as usize];
    f.read_exact_at(&mut index, ioff).ok()?;
    let pool = n as usize * 24;
    let (first, count) = (le64(&index, 0), le64(&index, 8));
    if first as u128 + count as u128 > n as u128 {
        return None;
    }
    let mut out = Vec::with_capacity(count as usize);
    for i in first..first + count {
        let e = i as usize * 24;
        let (a, b) = (le64(&index, e), le64(&index, e + 8));
        let name_at = u32::from_le_bytes(index[e + 16..e + 20].try_into().unwrap()) as usize;
        let name_len = u16::from_le_bytes(index[e + 20..e + 22].try_into().unwrap()) as usize;
        if index[e + 22] != 1 {
            continue; // a folder
        }
        if pool + name_at + name_len > index.len() || a as u128 + b as u128 > len as u128 {
            return None;
        }
        let name =
            String::from_utf8_lossy(&index[pool + name_at..pool + name_at + name_len]).into_owned();
        let mut raw = b;
        if index[e + 23] & ibuilder_libpack::ENTRY_FLAG != 0 && name.ends_with(".metal") {
            let mut h = [0u8; ibuilder_libpack::HEAD];
            if b < h.len() as u64 || f.read_exact_at(&mut h, a).is_err() {
                return None;
            }
            raw = ibuilder_libpack::raw_size(&h, b).ok()? as u64;
        }
        out.push(ImageFile {
            name,
            offset: a,
            size: b,
            raw,
        });
    }
    Some(out)
}

// ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------
// What the game used, what its players saw first, what its seed list names

fn key_ok(k: &str) -> bool {
    !k.is_empty() && k.len() <= 24 && k.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

/// The name inside the hex of a pipeline key (`pso_skey`: 24-byte names, vertex then fragment, NUL padded), starting `byte_at` bytes in.
fn key_from_hex(hex: &str, byte_at: usize) -> Option<String> {
    let mut s = String::new();
    for i in 0..24 {
        let at = (byte_at + i) * 2;
        let b = u8::from_str_radix(hex.get(at..at + 2)?, 16).ok()?;
        if b == 0 {
            break;
        }
        s.push(b as char);
    }
    key_ok(&s).then_some(s)
}

/// The distinct library names the rows of a prewarm list name, in order of first use: `pso_user.tsv` (what this device's game asked for) and `pso_manifest.tsv` (the seed list) have the same
/// rows: `S<TAB><key>_b<TAB>stage` and `C<TAB><key>` name one; `R<TAB>hex` and `M<TAB>task<TAB>hex` the vertex and fragment names inside the pipeline key (a pipeline uses libraries no shader row
/// named when the shader came from the seed). Also counts the pipelines the list holds.
pub fn names_from_rows(text: &str) -> (Vec<String>, usize) {
    let mut names = Vec::new();
    let mut seen = HashSet::new();
    let mut pipelines = HashSet::new();
    let mut add = |k: Option<String>, names: &mut Vec<String>| {
        if let Some(k) = k.filter(|k| key_ok(k))
            && seen.insert(k.clone())
        {
            names.push(k);
        }
    };
    for raw in text.lines() {
        let c: Vec<&str> = raw.trim_end_matches('\r').split('\t').collect();
        if c.len() < 2 || c[0].len() != 1 {
            continue;
        }
        match c[0] {
            "S" => add(Some(c[1].to_string()), &mut names),
            "C" => {
                add(Some(c[1].to_string()), &mut names);
                pipelines.insert(raw.to_string());
            }
            "R" => {
                add(key_from_hex(c[1], 0), &mut names);
                add(key_from_hex(c[1], 24), &mut names);
                pipelines.insert(c[1].to_string());
            }
            "M" => {
                let hex = if c.len() > 2 { c[2] } else { c[1] };
                add(key_from_hex(hex, 0), &mut names);
                add(key_from_hex(hex, 24), &mut names);
                if c[1] != "-" {
                    add(Some(c[1].to_string()), &mut names);
                }
                pipelines.insert(hex.to_string());
            }
            _ => {}
        }
    }
    (names, pipelines.len())
}

/// `shader_seen.tsv` (the shaders the Mac playtests asked for: one 16-hex shader key per line, first column, `#` lines ignored): their libraries are `<key>_b`.
pub fn names_from_seen(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for l in text.lines() {
        let k = l.trim().split(['\t', ' ']).next().unwrap_or("");
        if k.is_empty()
            || k.starts_with('#')
            || k.len() != 16
            || !k.bytes().all(|c| c.is_ascii_hexdigit())
        {
            continue;
        }
        let n = format!("{}_b", k.to_ascii_lowercase());
        if seen.insert(n.clone()) {
            out.push(n);
        }
    }
    out
}

fn hex16(k: &str) -> bool {
    k.len() == 16 && k.bytes().all(|c| c.is_ascii_hexdigit())
}

/// The compute shaders' library base names (`<key>_b`), so the synchronous compute kernels (a movie's decoder, NDVE) can be compiled first. A shader is a compute shader when
/// * its row of `shader_facts.tsv` (`key TAB fact JSON`, `#` lines are comments) has a thread group: the split writes `{"local":[x,y,z],"shared":n}` for compute shaders and for them only
///   (the table's own header says so), so a row without a `local` array (a hand-written fact about a graphics shader, a malformed row) is not one; or
/// * `pso_user.tsv` / `pso_manifest.tsv` has a `C` row for it.
pub fn names_from_compute(facts_text: &str, pso_rows: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for raw in facts_text.lines() {
        let raw = raw.trim_end_matches('\r');
        if raw.starts_with('#') {
            continue;
        }
        let Some((k, json)) = raw.split_once('\t') else {
            continue;
        };
        let k = k.trim();
        if !hex16(k) {
            continue;
        }
        let compute = serde_json::from_str::<serde_json::Value>(json.trim())
            .ok()
            .and_then(|v| {
                v.get("local")
                    .and_then(|l| l.as_array().map(|a| !a.is_empty()))
            })
            .unwrap_or(false);
        if compute {
            let n = format!("{}_b", k.to_ascii_lowercase());
            if seen.insert(n.clone()) {
                out.push(n);
            }
        }
    }
    for raw in pso_rows.lines() {
        let mut c = raw.trim_end_matches('\r').split('\t');
        if c.next() == Some("C")
            && let Some(k) = c.next()
            && key_ok(k)
        {
            let base = if k.ends_with("_b") {
                k.to_string()
            } else {
                format!("{k}_b")
            };
            if seen.insert(base.clone()) {
                out.push(base);
            }
        }
    }
    out
}

/// The compute shaders `shader_map.tsv` lists (`package TAB index TAB stage TAB key TAB source`, stage `compute`), as library base names (`<key>_b`).
pub fn names_from_map_compute(map_text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for raw in map_text.lines() {
        let c: Vec<&str> = raw.trim_end_matches('\r').split('\t').collect();
        if c.len() >= 4 && !raw.starts_with('#') && c[2] == "compute" && hex16(c[3]) {
            let n = format!("{}_b", c[3].to_ascii_lowercase());
            if seen.insert(n.clone()) {
                out.push(n);
            }
        }
    }
    out
}

/// The compute libraries the GAME USES, as library base names (`<key>_b`): a `C` row of `pso_user.tsv` or `pso_manifest.tsv`, or a compute shader (by `shader_facts.tsv` / `shader_map.tsv`) that
/// `shader_seen.tsv` or the played list names. A compute shader known only from the facts or the map is NOT in it: nothing asks for it, so it keeps its normal place in the plan (it used to go to
/// Priority #0 with every other one: 4,125 of Ocarina's libraries, giants no list names among them, which filled the cache ring and pushed the start of the game out).
pub fn used_compute_names(
    facts_text: &str,
    map_text: &str,
    played_rows: &str,
    seed_rows: &str,
    seen_names: &[String],
) -> HashSet<String> {
    let rows = format!("{played_rows}\n{seed_rows}");
    // the `C` rows alone (an empty facts text): every kernel a list asks for
    let mut used: HashSet<String> = names_from_compute("", &rows).into_iter().collect();
    let mut all: HashSet<String> = names_from_compute(facts_text, "").into_iter().collect();
    all.extend(names_from_map_compute(map_text));
    if !all.is_empty() {
        let (played, _) = names_from_rows(played_rows);
        used.extend(
            played
                .iter()
                .chain(seen_names.iter())
                .filter(|n| all.contains(*n))
                .cloned(),
        );
    }
    used
}

/// The head of the engine's boot prewarm, as library names (`<key>_b`, or whatever a row names) in the order the host builds them, and how many lines that head is: this device's `pso_user.tsv`
/// first, then the seed (`pso_manifest.tsv`) with the tasks whose every shader `shader_seen.tsv` names first (engine-patches/0545 `DM_PSO_SEEN_FIRST`), then the seen shaders no list holds,
/// then the rest of the seed; the first `head_lines` of that order. `head_lines`: a seed of no more than [`PSO_PREPARE_HEAD_LINES`] lines is all of it (the head is everything); a longer one gives
/// [`pso_head_percent`] of the LINES of both lists, or the share an environment's `DM_PSO_PREPARE_PERCENT` says (the app's `env.txt` is in the process environment; 100 = everything).
/// The engine builds every line by default (`profile.rs`): this head is the part of them the app compiles libraries for first. A row names the libraries `names_from_rows` finds in it (`S`, `C`, `R`, `M`).
pub fn boot_head_names(
    user_rows: &str,
    seed_rows: &str,
    seen_names: &[String],
    percent_env: Option<u32>,
) -> (Vec<String>, usize) {
    fn data_rows(t: &str) -> Vec<&str> {
        t.lines()
            .map(|l| l.trim_end_matches('\r'))
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .collect()
    }
    let user = data_rows(user_rows);
    let seed = data_rows(seed_rows);
    let seen: HashSet<&str> = seen_names.iter().map(String::as_str).collect();
    let row_names = |row: &str| names_from_rows(row).0;
    let mut named: HashSet<String> = HashSet::new();
    // the names of each line, in the host's order
    let mut lines: Vec<Vec<String>> = Vec::with_capacity(user.len() + seed.len() + seen.len());
    for r in &user {
        let n = row_names(r);
        named.extend(n.iter().cloned());
        lines.push(n);
    }
    let (mut first, mut rest) = (Vec::new(), Vec::new());
    for r in &seed {
        let n = row_names(r);
        named.extend(n.iter().cloned());
        let all_seen = !n.is_empty() && n.iter().all(|k| seen.contains(k.as_str()));
        if all_seen {
            first.push(n);
        } else {
            rest.push(n);
        }
    }
    lines.extend(first);
    for k in seen_names {
        if !named.contains(k) {
            lines.push(vec![k.clone()]);
        }
    }
    lines.extend(rest);
    let share = |p: u32| (lines.len() as u64 * p as u64).div_ceil(100) as usize;
    let head = match percent_env.filter(|p| (1..=100).contains(p)) {
        Some(100) => lines.len(),
        Some(p) => share(p),
        None => match crate::profile::pso_head_percent(seed.len() as u64) {
            None => lines.len(),
            Some(p) => share(p),
        },
    }
    .min(lines.len());
    let mut out = Vec::new();
    let mut dup = HashSet::new();
    for l in &lines[..head] {
        for n in l {
            if dup.insert(n.clone()) {
                out.push(n.clone());
            }
        }
    }
    (out, head)
}

/// Whether a compile error says the compiler SERVICE died (MTLCompilerService crashed or was killed: an XPC connection interrupted or invalid), as opposed to the library's own source being wrong.
pub fn is_service_death(error: &str) -> bool {
    error.starts_with(SERVICE_DEATH_TAG)
        || error.contains("XPC_ERROR_CONNECTION_INTERRUPTED")
        || error.contains("XPC_ERROR_CONNECTION_INVALID")
}

fn base_stem(file: &str) -> &str {
    for sfx in [
        "x.metal", "f.metal", "v.metal", "p.metal", "pv.metal", "m.metal",
    ] {
        if let Some(stem) = file.strip_suffix(sfx)
            && stem.ends_with("_b")
        {
            return stem;
        }
    }
    file.strip_suffix(".metal").unwrap_or(file)
}

/// Stable-partitions `items` so the libraries named by `compute_names` (`<key>_b`; the file may be `<key>_b.metal` or one of its side libraries) move to the front (the most important). `plan`
/// uses it twice on its items, for the boot head and then for the compute kernels the game uses.
pub fn compute_first<T>(
    items: Vec<T>,
    compute_names: &HashSet<String>,
    name: impl Fn(&T) -> &str,
) -> Vec<T> {
    if compute_names.is_empty() {
        return items;
    }
    let mut front = Vec::new();
    let mut tail = Vec::with_capacity(items.len());
    for it in items {
        if compute_names.contains(base_stem(name(&it))) {
            front.push(it);
        } else {
            tail.push(it);
        }
    }
    front.extend(tail);
    front
}

/// Where a library comes from in the order, for the card's words.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Group {
    /// the game's own `pso_user.tsv`: what this device played
    Played,
    /// `shader_seen.tsv`: what the playtests met first
    Seen,
    /// `pso_manifest.tsv`: the seed list
    Seed,
    /// `learned_shaders/`: translated while the game ran
    Learned,
    /// the rest of the pack, main libraries first
    Rest,
}

impl Group {
    pub fn word(self) -> &'static str {
        match self {
            Group::Played => "played",
            Group::Seen => "seen",
            Group::Seed => "seed",
            Group::Learned => "learned",
            Group::Rest => "rest",
        }
    }
}

/// A side library of a cut unit: `<key>_bx.metal`, `<key>_bf.metal`, `<key>_bv.metal` or `<key>_bp.metal` (the main one is `<key>_b.metal`), or one of the per-vertex attributes' (`_bpv`, `_bm`).
fn is_side_library(file: &str) -> bool {
    file.ends_with("_bx.metal")
        || file.ends_with("_bf.metal")
        || file.ends_with("_bv.metal")
        || file.ends_with("_bp.metal")
        || file.ends_with("_bpv.metal")
        || file.ends_with("_bm.metal")
}

/// A side library SOURCE (`<key>_bx.metal`, `_bf`, `_bv`, `_bp`, `_bd`) of a unit whose main library the pack holds as AIR (`<key>_b.metallib`). The AIR pack's sources are only those
/// sides the AIR emitter could not make (vertex pulling `_bp`, bias-clamp depth `_bd`, per-vertex mesh `_bm`, a few `_bv` / `_bf`): ~15,000 for Super Mario Odyssey, of which a whole session compiled 8 (2026-12-20,
/// ~50 ms each, on a worker, no draw waited). A run that compiles them all costs minutes of CPU and battery for libraries the game almost never asks for, and fills Metal's compile cache ring with
/// them; the engine compiles the rare one it needs at its first use and the cache keeps it. So a plan leaves them out (except a learned one: the game did ask for it, and [`is_used_shadow_source`]).
fn is_air_side_source(file: &str, air_names: &HashSet<String>) -> bool {
    for sfx in [
        "_bx.metal",
        "_bf.metal",
        "_bv.metal",
        "_bp.metal",
        "_bd.metal",
        "_bm.metal",
    ] {
        if let Some(key) = file.strip_suffix(sfx) {
            return air_names.contains(&format!("{key}_b.metallib"));
        }
    }
    false
}

/// The integer-input side (`_bv`) of a shader the game has shown (its own list or a playtest's): the vertex layouts that need it come back with the shader (121 of Pokopia's 1,979
/// recorded pipelines), and the AIR emitter refuses some of them (`bad_shadow`), so the draw waited for its Metal compile (C-2.15). The same for its mesh form (`_bm`: only a game with
/// per-vertex attributes has any, and only for a GPU before Apple10), which is always a source.
fn is_used_shadow_source(file: &str, group: Group) -> bool {
    (file.ends_with("_bv.metal") || file.ends_with("_bm.metal"))
        && matches!(group, Group::Played | Group::Seen)
}

/// The libraries of one library name (`<key>_b` -> its file `<key>_b.metal` and its side libraries `<key>_bx.metal`, `_bf.metal`, `_bv.metal`, `_bp.metal`, `_bpv.metal`, `_bm.metal`), in the order a draw asks for them.
fn with_sides(
    base: &str,
    have: &HashSet<String>,
    out: &mut Vec<String>,
    seen: &mut HashSet<String>,
) {
    for n in [
        format!("{base}.metal"),
        format!("{base}x.metal"),
        format!("{base}f.metal"),
        format!("{base}v.metal"),
        format!("{base}p.metal"),
        format!("{base}pv.metal"),
        format!("{base}m.metal"),
    ] {
        if have.contains(&n) && seen.insert(n.clone()) {
            out.push(n);
        }
    }
}

/// The order of the libraries that exist (`packed`: the pack's `.metal` names in its own order, `learned`: the learned ones): what the player played (and its side libraries), then what the playtests
/// saw, then the seed list, then what the game learned, then the rest of the pack (every `_b` library, then the others). Nothing twice; nothing that does not exist.
pub fn order_libraries(
    packed: &[String],
    learned: &[String],
    played: &[String],
    seen: &[String],
    seed: &[String],
) -> Vec<(String, Group)> {
    let have: HashSet<String> = packed.iter().chain(learned.iter()).cloned().collect();
    let mut out: Vec<(String, Group)> = Vec::new();
    let mut done = HashSet::new();
    for (group, names) in [
        (Group::Played, played),
        (Group::Seen, seen),
        (Group::Seed, seed),
    ] {
        let mut v = Vec::new();
        for k in names {
            if k.ends_with("_b") {
                with_sides(k, &have, &mut v, &mut done);
            } else {
                let n = format!("{k}.metal");
                if have.contains(&n) && done.insert(n.clone()) {
                    v.push(n);
                }
            }
        }
        // inside a group every main library (`<key>_b.metal`) comes before the side libraries (`_bx`, `_bf`) of that group: a draw can only start with its main library, so the first ones a
        // player needs are all there before any side one is paid for. The order only; the libraries are the same (the compute kernels still go to the front afterwards, `compute_first`).
        let (mains, sides): (Vec<String>, Vec<String>) =
            v.into_iter().partition(|n| !is_side_library(n));
        out.extend(mains.into_iter().chain(sides).map(|n| (n, group)));
    }
    for n in learned {
        if done.insert(n.clone()) {
            out.push((n.clone(), Group::Learned));
        }
    }
    for pass in 0..2 {
        for n in packed {
            let main = n.ends_with("_b.metal");
            if (pass == 0) == main && done.insert(n.clone()) {
                out.push((n.clone(), Group::Rest));
            }
        }
    }
    out
}

// ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------
// The state file

/// The first line of `prepare.tsv`: the chain, the optimization level and the caller's stamp (OS and app build). Anything else in its place and the rows are not trusted.
pub fn state_header(chain: &str, size_level: bool, stamp: &str) -> String {
    format!(
        "# prepare chain {chain} opt {} stamp {}",
        if size_level { "size" } else { "default" },
        stamp.replace(['\t', '\n', '\r'], " ")
    )
}

/// The caller's stamp, in one place: what makes the rows of an earlier run stale. It names ONLY what the system's compile cache is keyed by or invalidated with: the OS version (the Metal
/// compiler and iOS's own purge on an update), the engine (`framework_id`: its compile options, paches/0007 + 0535) and `options_rev`, the revision of the app's own compile options
/// (`ShaderPrepCompile`), bumped by hand when they change. It does NOT name the app build: Metal's cache is keyed by the source text and the compile options, an IPA that changes neither keeps every
/// library, and a build number in the stamp made each reinstall start the whole preparation again for nothing. (If the options did change without a bump, the resume's probe compiles a few rows
/// with the new options, sees misses and starts over: the honest check does not need the build number either.) No path either: the app's containers move at a reinstall.
pub fn stamp(os_version: &str, framework_id: &str, options_rev: u32) -> String {
    format!("iOS {os_version} fw {framework_id} opts {options_rev}")
}

/// One row: the library's name, the digest of its text and the milliseconds the compile took (0: it shared a source already compiled, -1: it did not compile, so it is not tried again).
pub fn state_row(name: &str, digest: &str, ms: i64) -> String {
    format!("{name}\t{digest}\t{ms}\n")
}

/// The libraries done under this header (`name TAB digest` keys, with their ms), from the file's text; empty when the header is another one.
pub fn parse_state(text: &str, header: &str) -> HashMap<String, (String, i64)> {
    let mut done = HashMap::new();
    let mut lines = text.split('\n');
    if lines.next().map(|l| l.trim_end_matches('\r')) != Some(header) {
        return done;
    }
    for raw in lines {
        let c: Vec<&str> = raw.trim_end_matches('\r').split('\t').collect();
        if c.len() >= 3
            && !c[0].is_empty()
            && !c[1].is_empty()
            && let Ok(ms) = c[2].parse::<i64>()
        {
            done.insert(c[0].to_string(), (c[1].to_string(), ms));
        }
    }
    done
}

/// Sixteen hex digits of the SHA-256 of the source: what tells a rebuilt library from the one that was prepared under the same name.
pub fn digest(bytes: &[u8]) -> String {
    let d = Sha256::digest(bytes);
    d.iter().take(8).map(|b| format!("{b:02x}")).collect()
}

/// How many workers run now: `want` (the player's choice); with `heat_pause` (the player asked for it) one while the phone is warm (thermal fair) and none from serious on; one with Low performance
/// (the build's own cap is two tasks; a preparation is speculative work, so it takes less); at least one when allowed. 0 means pause. Without `heat_pause` the thermal state is not looked at.
pub fn allowed_workers(want: usize, thermal: u8, low_performance: bool, heat_pause: bool) -> usize {
    let want = want.max(1);
    let thermal = if heat_pause { thermal } else { 0 };
    match thermal {
        0 => {
            if low_performance {
                want.min(1)
            } else {
                want
            }
        }
        1 => 1,
        _ => 0,
    }
}

/// The « Mode doux » rule: one worker at most (the caller runs it at background QoS). With `heat_pause` it is kept running at thermal fair (1) and stopped from serious (2) on; without it, never
/// stopped. The system's thermal state is itself the hysteresis (it leaves serious only once the phone has cooled), so reading it as it is gives « pause at serious or worse, resume at fair or nominal ».
pub fn allowed_workers_cooling(want: usize, thermal: u8, heat_pause: bool) -> usize {
    let _ = want;
    if !heat_pause || thermal <= 1 { 1 } else { 0 }
}

/// Whether a resume's probe says the cache still holds what the rows say was compiled: the median of the probe's compile times is a hit's. `recorded` are the cold times of the rows probed.
pub fn probe_says_cached(probe_ms: &[f64], recorded_ms: &[i64]) -> bool {
    let mut p: Vec<f64> = probe_ms.iter().copied().filter(|v| v.is_finite()).collect();
    if p.is_empty() {
        return true;
    }
    p.sort_by(f64::total_cmp);
    let median = p[p.len() / 2];
    let cold: Vec<f64> = recorded_ms
        .iter()
        .filter(|m| **m > HIT_MS as i64)
        .map(|m| *m as f64)
        .collect();
    // rows that were hits themselves say nothing about the cold time: any median at a hit's speed is fine
    if median <= HIT_MS {
        return true;
    }
    // slower than a hit: still fine when it is much faster than the cold compile the row recorded (a loaded phone), a loss when it is about as slow
    match cold.is_empty() {
        true => false,
        false => {
            let mut c = cold;
            c.sort_by(f64::total_cmp);
            median < c[c.len() / 2] * 0.3
        }
    }
}

// ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------
// The plan: what a run would do, read from the folders, without compiling anything

/// A library to compile: its name, its group, where its bytes are.
#[derive(Clone, Debug)]
pub struct Item {
    pub name: String,
    pub group: Group,
    pub path: PathBuf,
    /// where the bytes start in `path` and how many; `None`: the whole file
    pub span: Option<(u64, u64)>,
    /// the size of the source in bytes
    pub size: u64,
    /// part of the start of the game: the `played` and `seen` groups, the boot head, the compute kernels the game uses. Those are the libraries the run compiles last.
    pub boot: bool,
}

/// What `plan` found: the ordered libraries and the counts the card shows.
#[derive(Clone, Debug, Default)]
pub struct Plan {
    pub title: String,
    pub chain: String,
    pub pack: PathBuf,
    pub items: Vec<Item>,
    /// libraries per group, in the order's own terms (`Group::word`)
    pub groups: Vec<(Group, usize)>,
    /// how many `.metal` sources the pack and the learned folder hold
    pub in_pack: usize,
    /// how many `.metallib` binaries the pack already holds (precompiled via AIR; skipped by Metal preparation)
    pub air_count: usize,
    /// pipelines the lists (`pso_manifest.tsv`, `pso_user.tsv`) name: built by the engine while the game runs
    pub pipelines: usize,
    /// why there is nothing to prepare, in French, when there is not
    pub nothing: Option<String>,
    /// libraries over [`HUGE_LIBRARY_BYTES`] that no list names, left out of `items`: how many and their bytes
    pub huge_skipped: usize,
    pub huge_skipped_bytes: u64,
    /// libraries over [`HUGE_LIBRARY_BYTES`] that a list names: they stay in `items`; their names and sizes, for the log
    pub huge_named: Vec<(String, u64)>,
    /// side library sources of units the pack holds as AIR, left out of `items` ([`is_air_side_source`]): compiled by the engine at their first use, if ever
    pub air_sides_skipped: usize,
}

impl Plan {
    /// Libraries a « Début du jeu » run prepares: the start set (`Item::boot`: the `played` and `seen` groups, the boot head, the compute kernels the game uses). A plan made by hand
    /// with groups and no items (a count only) counts its `played` and `seen` groups.
    pub fn start_count(&self) -> usize {
        if self.items.is_empty() {
            return self
                .groups
                .iter()
                .filter(|(g, _)| matches!(g, Group::Played | Group::Seen))
                .map(|(_, n)| *n)
                .sum();
        }
        self.items.iter().filter(|it| it.boot).count()
    }

    /// The plan of a « Début du jeu » run: only the start set (`Item::boot`), in the order it already has (idempotent). The compute kernels the game uses are in it although their group
    /// is `seed` or `rest`: keeping only `played` and `seen` left out the movie decoder a start waits for on the GPU thread. The groups are counted again from what is kept.
    pub fn restrict_to_start(&mut self) {
        self.items.retain(|it| it.boot);
        let mut counts: HashMap<Group, usize> = HashMap::new();
        for it in &self.items {
            *counts.entry(it.group).or_insert(0) += 1;
        }
        self.groups = [
            Group::Played,
            Group::Seen,
            Group::Seed,
            Group::Learned,
            Group::Rest,
        ]
        .into_iter()
        .filter_map(|g| counts.get(&g).map(|n| (g, *n)))
        .collect();
    }
}

fn read_text(p: &Path) -> String {
    fs::read(p)
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default()
}

/// What a pack and a game's folder hold, read from the disk: every library (`spans`, by file name) and the orders the lists give.
struct Loaded {
    pack: PathBuf,
    game: PathBuf,
    /// the pack's `.metal` names in its own order, and the learned ones
    packed: Vec<String>,
    learned: Vec<String>,
    air_count: usize,
    air_names: HashSet<String>,
    spans: HashMap<String, Item>,
}

/// The pack of a game (`shaders_root/<id>`, its library `b-<chain>.img` or the folder `b-<chain>/`) and the game's own folder (`docs/games/<ID>`: `pso_user.tsv`, `learned_shaders/`), or the plan
/// that says why there is nothing to prepare.
fn load(docs: &Path, shaders_root: &Path, tid: &str, chain: &str) -> Result<Loaded, Box<Plan>> {
    let tid_up = tid.to_ascii_uppercase();
    let mut p = Plan {
        title: tid_up.clone(),
        chain: chain.to_string(),
        ..Plan::default()
    };
    let pack = match fs::read_dir(shaders_root) {
        Ok(rd) => rd.flatten().map(|e| e.path()).find(|d| {
            d.file_name()
                .map(|n| n.to_string_lossy().eq_ignore_ascii_case(&tid_up))
                .unwrap_or(false)
        }),
        Err(_) => None,
    };
    let Some(pack) = pack else {
        p.nothing = Some("aucun paquet de shaders pour ce jeu : construis-le d'abord".into());
        return Err(Box::new(p));
    };
    p.pack = pack.clone();
    let game = docs.join("games").join(&tid_up);
    // A game deleted from the library (« Supprimer »: `games/<ID>` and its kept build go, its shader pack stays) is nobody's to prepare: a run would create `games/<ID>/` again
    // for its `prepare.tsv`, and the library lists that folder as a game to build, under its id (Ocarina of Time, 2026-12-07: « Prêts à construire : 0400486024DEC000 »).
    if !game.is_dir() {
        p.nothing = Some(format!(
            "ce jeu n'est plus dans la bibliothèque (pas de dossier games/{tid_up}) : rien à préparer"
        ));
        return Err(Box::new(p));
    }
    crate::shaderpack::place_downloaded_list(docs, &pack, &tid_up);
    let mut packed: Vec<String> = Vec::new();
    let mut air_names: HashSet<String> = HashSet::new();
    let mut spans: HashMap<String, Item> = HashMap::new();
    let image = pack.join(format!("b-{chain}.img"));
    let folder = pack.join(format!("b-{chain}"));
    let item = |name: &str, path: PathBuf, span: Option<(u64, u64)>, size: u64| Item {
        name: name.to_string(),
        group: Group::Rest,
        path,
        span,
        size,
        boot: false,
    };
    // The host takes each file from the folder first and from the image after it (what a partial build rebuilt goes over the image: msl_data), so the plan does the same: the image's names in
    // its own order, a loose file replacing the image's bytes of its name, a loose file of a name the image lacks coming after.
    let have_image = image.is_file();
    if have_image {
        match read_image_index(&image) {
            Some(files) => {
                for f in files {
                    if f.name.ends_with(".metallib") {
                        air_names.insert(f.name);
                    } else if f.name.ends_with(".metal") && !spans.contains_key(&f.name) {
                        spans.insert(
                            f.name.clone(),
                            item(&f.name, image.clone(), Some((f.offset, f.size)), f.raw),
                        );
                        packed.push(f.name);
                    }
                }
            }
            None => {
                p.nothing = Some(
                    "la bibliothèque de shaders de ce jeu est illisible : reconstruis-le".into(),
                );
                return Err(Box::new(p));
            }
        }
    }
    if folder.is_dir() {
        let mut names: Vec<_> = fs::read_dir(&folder)
            .map(|rd| {
                rd.flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        for n in names {
            if n.ends_with(".metallib") {
                air_names.insert(n);
            } else if n.ends_with(".metal") {
                let known = spans.contains_key(&n);
                let path = folder.join(&n);
                let size = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                spans.insert(n.clone(), item(&n, path, None, size));
                if !known {
                    packed.push(n);
                }
            }
        }
    }
    if !have_image && !folder.is_dir() {
        if let Some(api) = crate::layers::layer_of(&pack) {
            let label = if api == "vk" { "Vulkan" } else { "OpenGL" };
            p.nothing = Some(format!(
                "rien à préparer : ce jeu utilise la couche {label} ({api}), pas de bibliothèque Metal"
            ));
            return Err(Box::new(p));
        }
        p.nothing = Some(format!(
            "ce paquet n'a pas de bibliothèque pour la chaîne {chain} : reconstruis le jeu avec cette version de l'app"
        ));
        return Err(Box::new(p));
    }
    let mut learned: Vec<String> = Vec::new();
    let ldir = game.join("learned_shaders").join(format!("b-{chain}"));
    if let Ok(rd) = fs::read_dir(&ldir) {
        let mut names: Vec<String> = rd
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".metal"))
            .collect();
        names.sort();
        for n in names {
            // the pack's own copy of a name wins over the learned one (the host reads the learned folder last)
            if !spans.contains_key(&n) {
                let path = ldir.join(&n);
                let size = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                let mut it = item(&n, path, None, size);
                it.group = Group::Learned;
                spans.insert(n.clone(), it);
                learned.push(n);
            }
        }
    }
    let air_count = air_names.len();
    if packed.len() + learned.len() == 0 {
        p.in_pack = air_count;
        p.air_count = air_count;
        p.nothing = Some(if air_count > 0 {
            "rien à compiler : ce paquet est déjà en .metallib, pas de sources Metal".into()
        } else {
            "rien à compiler : pas de sources Metal".into()
        });
        return Err(Box::new(p));
    }
    Ok(Loaded {
        pack,
        game,
        packed,
        learned,
        air_count,
        air_names,
        spans,
    })
}

/// `DM_PSO_PREPARE_PERCENT` from the process environment (the app's `env.txt` is in it), when it is a whole number.
fn percent_from_environment() -> Option<u32> {
    std::env::var("DM_PSO_PREPARE_PERCENT")
        .ok()
        .and_then(|v| v.trim().parse::<u32>().ok())
}

/// The plan of a run: the libraries a run would compile, MOST IMPORTANT FIRST (the order [`start`] cuts at the cap and then compiles backwards, so that the most important end up the newest in the
/// system's compile cache, which evicts the oldest first):
///   1. the compute kernels the game uses (`used_compute_names`: a movie's decoder, NDVE: the game waits for them on the GPU thread);
///   2. the head of the engine's boot prewarm (`boot_head_names`): what the first frames ask for;
///   3. what this device played, then what the playtests saw first, the seed list, what the game learned, the rest of the pack (the main libraries first);
///
/// Inside a group the main library of a unit comes before its `_bx` / `_bf` side libraries, so that, compiled backwards, the sides come before their main one.
///
/// A library over [`HUGE_LIBRARY_BYTES`] that no list names is left out and counted (`Plan::huge_skipped`); one a list names stays (`Plan::huge_named`).
pub fn plan(docs: &Path, shaders_root: &Path, tid: &str, chain: &str) -> Plan {
    plan_with(docs, shaders_root, tid, chain, false)
}

/// [`plan`], with the very large libraries nobody asked for kept when `include_huge` (tests, and a person who wants them).
pub fn plan_with(
    docs: &Path,
    shaders_root: &Path,
    tid: &str,
    chain: &str,
    include_huge: bool,
) -> Plan {
    let mut l = match load(docs, shaders_root, tid, chain) {
        Ok(l) => l,
        Err(p) => return *p,
    };
    forget_replaced_pack(&l.game, &l.pack, chain);
    let mut p = Plan {
        title: tid.to_ascii_uppercase(),
        chain: chain.to_string(),
        pack: l.pack.clone(),
        in_pack: l.packed.len() + l.learned.len(),
        air_count: l.air_count,
        ..Plan::default()
    };
    let user_text = read_text(&l.game.join("pso_user.tsv"));
    let seed_text = crate::seedlist::read_list_text(&crate::seedlist::seed_in(&l.pack));
    let (played, pl1) = names_from_rows(&user_text);
    let (seed, pl2) = names_from_rows(&seed_text);
    let seen = names_from_seen(&read_text(&l.pack.join("shader_seen.tsv")));
    p.pipelines = pl1 + pl2;
    let ordered = order_libraries(&l.packed, &l.learned, &played, &seen, &seed);
    let learned_set: HashSet<&str> = l.learned.iter().map(String::as_str).collect();
    let mut items: Vec<Item> = Vec::with_capacity(ordered.len());
    for (n, g) in ordered {
        if !learned_set.contains(n.as_str())
            && !is_used_shadow_source(&n, g)
            && is_air_side_source(&n, &l.air_names)
        {
            p.air_sides_skipped += 1;
            continue;
        }
        if let Some(mut it) = l.spans.remove(&n) {
            it.group = g;
            items.push(it);
        }
    }
    // The compute kernels the game USES are the most important libraries there are: a movie's decoder and NDVE wait for their library on the GPU thread (Ocarina's intro froze on 500 libraries
    // compiled on the device, 2026-11-30). A compute shader nothing asks for is not one of them (`used_compute_names`): it keeps its place. Their group (what the card shows) is unchanged.
    let used = used_compute_names(
        &read_text(&l.pack.join("shader_facts.tsv")),
        &read_text(&l.pack.join("shader_map.tsv")),
        &user_text,
        &seed_text,
        &seen,
    );
    let (head, _) = boot_head_names(&user_text, &seed_text, &seen, percent_from_environment());
    let head: HashSet<String> = head.into_iter().collect();
    for it in &mut items {
        it.boot = matches!(it.group, Group::Played | Group::Seen)
            || used.contains(base_stem(&it.name))
            || head.contains(base_stem(&it.name));
    }
    items = compute_first(items, &head, |it| &it.name);
    items = compute_first(items, &used, |it| &it.name);
    // the very large libraries
    let mut kept = Vec::with_capacity(items.len());
    for it in items {
        if it.size > HUGE_LIBRARY_BYTES {
            let named = matches!(
                it.group,
                Group::Played | Group::Seen | Group::Seed | Group::Learned
            );
            if named {
                p.huge_named.push((it.name.clone(), it.size));
            } else if !include_huge {
                p.huge_skipped += 1;
                p.huge_skipped_bytes += it.size;
                continue;
            }
        }
        kept.push(it);
    }
    p.items = kept;
    if p.items.is_empty() && p.air_sides_skipped > 0 {
        p.nothing = Some(format!(
            "rien à compiler : ce paquet est déjà en .metallib (AIR) ; ses {} variantes .metal restantes sont compilées à la demande pendant le jeu",
            p.air_sides_skipped
        ));
    }
    let mut counts: HashMap<Group, usize> = HashMap::new();
    for it in &p.items {
        *counts.entry(it.group).or_insert(0) += 1;
    }
    p.groups = [
        Group::Played,
        Group::Seen,
        Group::Seed,
        Group::Learned,
        Group::Rest,
    ]
    .into_iter()
    .filter_map(|g| counts.get(&g).map(|n| (g, *n)))
    .collect();
    p
}

/// The libraries the engine's boot head needs, to compile again just before the game starts (the app's « Vérification des shaders du démarrage »): the head of the prewarm lists
/// ([`boot_head_names`]) plus the compute kernels of this device's list and of `shader_seen.tsv` (a movie's decoder), each with its side libraries, at most [`BOOT_REFILL_MAX`].
#[derive(Clone, Debug, Default)]
pub struct BootHead {
    pub items: Vec<Item>,
    /// the lines of the lists the head covers
    pub lines: usize,
    /// names the lists give that the pack does not hold
    pub missing: usize,
    /// why there is nothing to check (no pack, no list), in French
    pub nothing: Option<String>,
}

pub fn boot_head(docs: &Path, shaders_root: &Path, tid: &str, chain: &str) -> BootHead {
    let mut l = match load(docs, shaders_root, tid, chain) {
        Ok(l) => l,
        Err(p) => {
            return BootHead {
                nothing: p.nothing,
                ..BootHead::default()
            };
        }
    };
    let user_text = read_text(&l.game.join("pso_user.tsv"));
    let seed_text = crate::seedlist::read_list_text(&crate::seedlist::seed_in(&l.pack));
    let seen = names_from_seen(&read_text(&l.pack.join("shader_seen.tsv")));
    let (mut names, lines) =
        boot_head_names(&user_text, &seed_text, &seen, percent_from_environment());
    // the compute kernels this device played (`C` rows of its own list) and the ones the playtests saw
    let facts = read_text(&l.pack.join("shader_facts.tsv"));
    let map = read_text(&l.pack.join("shader_map.tsv"));
    let mut all: HashSet<String> = names_from_compute(&facts, "").into_iter().collect();
    all.extend(names_from_map_compute(&map));
    names.extend(names_from_compute("", &user_text));
    names.extend(seen.iter().filter(|n| all.contains(*n)).cloned());
    let mut wanted = order_libraries(&l.packed, &l.learned, &names, &[], &[]);
    // `order_libraries` lists the rest of the pack after the named ones: only the named ones are the head
    wanted.retain(|(_, g)| *g == Group::Played);
    let missing: HashSet<&String> = names
        .iter()
        .filter(|n| {
            !l.spans.contains_key(&format!("{n}.metal"))
                && !l.air_names.contains(&format!("{n}.metallib"))
        })
        .collect();
    let missing = missing.len();
    let mut items = Vec::new();
    // the AIR units' side sources are compiled at their first use, not before every start (`is_air_side_source`),
    // except learned ones the game actually asked for during play and the integer-input ones (`is_used_shadow_source`).
    let learned_set: HashSet<&str> = l.learned.iter().map(String::as_str).collect();
    wanted.retain(|(n, g)| {
        learned_set.contains(n.as_str())
            || is_used_shadow_source(n, *g)
            || !is_air_side_source(n, &l.air_names)
    });
    for (n, g) in wanted.into_iter().take(BOOT_REFILL_MAX) {
        if let Some(mut it) = l.spans.remove(&n) {
            it.group = g;
            it.boot = true;
            items.push(it);
        }
    }
    BootHead {
        items,
        lines,
        missing,
        nothing: None,
    }
}

// ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------
// The runner

/// Compiles one library's source for Metal's cache. `Ok(ms)`: how long the compile took (a hit is a few ms); `Err`: the reason it did not compile.
pub trait Compiler: Send + Sync {
    fn compile(&self, name: &str, text: &[u8], flags: u32) -> Result<f64, String>;
    /// Who compiles, for the log ("l'app" or "le moteur").
    fn label(&self) -> String;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunState {
    Running,
    Paused,
    Done,
    Cancelled,
    Failed,
}

impl RunState {
    pub fn word(self) -> &'static str {
        match self {
            RunState::Running => "running",
            RunState::Paused => "paused",
            RunState::Done => "done",
            RunState::Cancelled => "cancelled",
            RunState::Failed => "failed",
        }
    }
}

/// What a run needs.
#[derive(Clone)]
pub struct Config {
    pub docs: PathBuf,
    pub shaders_root: PathBuf,
    pub tid: String,
    pub chain: String,
    /// OS + app build: another stamp starts the game's rows again
    pub stamp: String,
    /// libraries at most (0: no limit): the most important ones, see [`select_under_cap`]
    pub cap: usize,
    /// MiB of source at most (0: no limit): the compile cache holds about a gigabyte. The run keeps the most important libraries that fit and compiles them from the least to the most important.
    pub cap_mib: u64,
    pub workers: usize,
    pub class: WorkerClass,
    pub flags: u32,
}

/// A moment's reading of a run, for the card.
#[derive(Clone, Debug)]
pub struct Snapshot {
    pub state: RunState,
    pub title: String,
    pub total: usize,
    pub done: usize,
    pub compiled: usize,
    pub hit: usize,
    pub skipped: usize,
    pub failed: usize,
    pub ms_sum: f64,
    pub elapsed: f64,
    pub pipelines: usize,
    pub groups: Vec<(Group, usize)>,
    /// Where the START OF THE GAME lies in the run, in `done`'s own units. The run compiles the least important libraries first and the start of the game LAST (the newest in the system's
    /// compile cache, which evicts the oldest first), so the start set is the tail of the run: `[start_begin, start_end)`, with `start_end == total` (0 for both: the plan has no start set).
    /// The game is ready for its first minutes when `done` reaches `start_end`, that is when the run is over: a pause or a cancel earlier leaves the least important libraries, by design.
    /// The start set is the `played` and `seen` groups, the boot head and the compute kernels the game uses: it is NOT `Plan::start_count`. A « Début du jeu » run has `start_begin == 0`.
    pub start_begin: usize,
    pub start_end: usize,
    /// libraries over [`HUGE_LIBRARY_BYTES`] that no list names, left out of this run
    pub huge_skipped: usize,
    /// compiler-service deaths (XPC connection interrupted or invalid) this run met
    pub service_deaths: usize,
    pub workers: usize,
    pub message: String,
    pub compiler: String,
    pub log: Vec<String>,
    pub log_seq: u64,
}

struct Shared {
    cfg: Config,
    plan: Plan,
    start_plan_count: usize,
    start_begin: usize,
    start_end: usize,
    /// what cut the selection (see [`select_under_cap`])
    cut: Cut,
    /// the run waits until this many ms after `started` (the compiler service died)
    service_pause_until_ms: AtomicU64,
    service_pause_ms: AtomicU64,
    service_deaths: AtomicUsize,
    compiler: Arc<dyn Compiler>,
    paused: AtomicBool,
    cancelled: AtomicBool,
    want_workers: AtomicUsize,
    thermal: AtomicI32,
    low_perf: AtomicBool,
    cooling: AtomicBool,
    heat_pause: AtomicBool,
    /// the leading items of the plan that an earlier run had already done: `done` starts at their number and they are not counted again when the workers walk them
    resumed: AtomicUsize,
    next: AtomicUsize,
    done: AtomicUsize,
    compiled: AtomicUsize,
    hit: AtomicUsize,
    skipped: AtomicUsize,
    failed: AtomicUsize,
    ms_sum_us: AtomicU64,
    ended: Mutex<Option<RunState>>,
    ended_cv: Condvar,
    started: Instant,
    message: Mutex<String>,
    log: Mutex<Vec<String>>,
    log_seq: AtomicU64,
    rows: Mutex<String>,
    state_path: PathBuf,
    header: String,
    done_rows: Mutex<HashMap<String, (String, i64)>>,
    digests: Mutex<HashMap<String, bool>>,
    boot_digests: Mutex<HashMap<String, bool>>,
    refresh_boot: AtomicBool,
    open_imgs: Mutex<HashMap<PathBuf, Arc<File>>>,
    retry_queue: Mutex<std::collections::VecDeque<usize>>,
    retried_xpc: Mutex<std::collections::HashSet<usize>>,
    in_flight: AtomicUsize,
    /// the texts being compiled now (boot tail or not, digest) and the plan indexes of the libraries with the same text that wait for the result (see [`Shared::claim`])
    compiling: Mutex<HashMap<(bool, String), Vec<usize>>>,
    pack_unchanged: AtomicBool,
}

/// One text being compiled. Dropping it hands the libraries that waited for it back to the workers: the result is recorded by then, so they find it and do not compile the text again.
struct Claim<'a> {
    sh: &'a Shared,
    key: (bool, String),
}
impl Drop for Claim<'_> {
    fn drop(&mut self) {
        let waiting = self.sh.compiling.lock().unwrap().remove(&self.key);
        if let Some(w) = waiting
            && !w.is_empty()
        {
            self.sh.retry_queue.lock().unwrap().extend(w);
        }
    }
}

impl Shared {
    /// Takes the text `digest` for the library `i`. None: another worker compiles the same text now; `i` is handed back to the workers when that one ends, and the caller goes on with another
    /// library. Claim before looking in `digests`: a text two workers took at the same moment was compiled twice.
    fn claim(&self, boot: bool, digest: &str, i: usize) -> Option<Claim<'_>> {
        let key = (boot, digest.to_string());
        let mut c = self.compiling.lock().unwrap();
        if let Some(waiting) = c.get_mut(&key) {
            waiting.push(i);
            return None;
        }
        c.insert(key.clone(), Vec::new());
        Some(Claim { sh: self, key })
    }
    /// Every library was taken, none is being worked on and none waits to be taken again. One lock for both questions: a library leaves the queue and becomes in flight under it, and is queued again
    /// only while the worker that held it is still in flight.
    fn drained(&self) -> bool {
        let q = self.retry_queue.lock().unwrap();
        self.in_flight.load(Ordering::Acquire) == 0 && q.is_empty()
    }
    fn say(&self, line: String) {
        let mut l = self.log.lock().unwrap();
        l.push(line);
        if l.len() > 60 {
            let drop = l.len() - 60;
            l.drain(..drop);
        }
        self.log_seq.fetch_add(1, Ordering::Relaxed);
    }
    fn set_message(&self, m: impl Into<String>) {
        *self.message.lock().unwrap() = m.into();
    }
    fn flush(&self, force: bool) {
        let text = {
            let mut r = self.rows.lock().unwrap();
            if r.is_empty() || (!force && r.len() < 4096) {
                return;
            }
            std::mem::take(&mut *r)
        };
        if let Ok(mut f) = fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(&self.state_path)
        {
            let _ = f.write_all(text.as_bytes());
        }
    }
    fn effective(&self) -> usize {
        if self.paused.load(Ordering::Relaxed) {
            return 0;
        }
        if self.cooling.load(Ordering::Relaxed) {
            return allowed_workers_cooling(
                self.want_workers.load(Ordering::Relaxed),
                self.thermal.load(Ordering::Relaxed).clamp(0, 3) as u8,
                self.heat_pause.load(Ordering::Relaxed),
            );
        }
        // FLAG_REMOTE has no say here: the phone compiles every shader itself (an AIR from the Mac cannot warm the source-keyed Metal cache the game reads), so the thermal rule is the same either way
        allowed_workers(
            self.want_workers.load(Ordering::Relaxed),
            self.thermal.load(Ordering::Relaxed).clamp(0, 3) as u8,
            self.low_perf.load(Ordering::Relaxed),
            self.heat_pause.load(Ordering::Relaxed),
        )
    }
    /// One more library is done: counted unless the plan's index `i` is one of the leading ones a resume counted from the start.
    fn count_done(&self, i: usize) -> usize {
        if i < self.resumed.load(Ordering::Relaxed) {
            self.done.load(Ordering::Relaxed)
        } else {
            self.done.fetch_add(1, Ordering::Relaxed) + 1
        }
    }
    fn finish(&self, st: RunState) {
        self.flush(true);
        let mut e = self.ended.lock().unwrap();
        if e.is_none() {
            *e = Some(st);
        }
        self.ended_cv.notify_all();
    }
    fn read_bytes(&self, it: &Item) -> std::io::Result<Vec<u8>> {
        match it.span {
            Some((off, size)) => {
                let f = {
                    let mut imgs = self.open_imgs.lock().unwrap();
                    if let Some(existing) = imgs.get(&it.path) {
                        Arc::clone(existing)
                    } else {
                        let opened = File::open(&it.path)?;
                        advise_nocache(&opened);
                        let arc = Arc::new(opened);
                        imgs.insert(it.path.clone(), Arc::clone(&arc));
                        arc
                    }
                };
                let mut b = vec![0u8; size as usize];
                f.read_exact_at(&mut b, off)?;
                ibuilder_libpack::plain(b)
            }
            None => fs::read(&it.path),
        }
    }
}

/// A run: threads working through a plan. Dropping it does not stop it; `cancel` does.
pub struct Job {
    sh: Arc<Shared>,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

/// What cut the list a run takes from the plan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cut {
    /// nothing: the whole plan fits
    None,
    /// the library count (`Config::cap`)
    Count,
    /// the bytes of source (`Config::cap_mib`)
    Bytes,
}

/// The head of `items` (the plan's order, most important first) that fits `cap` libraries and `cap_mib` MiB of source (0: no limit): the libraries are added one by one and the first that would
/// go over a limit ends the list, so what is kept is always a prefix of the importance order, never a smaller library picked from further down. At least one library is kept. Sizes are summed as
/// they are, without looking for two names that share one source (rare, a `_bx` that repeats its `_b`), so a run may keep a few libraries less than the ring holds, never more.
pub fn select_under_cap(items: Vec<Item>, cap: usize, cap_mib: u64) -> (Vec<Item>, Cut) {
    let limit_bytes = cap_mib.saturating_mul(1 << 20);
    let mut bytes = 0u64;
    let mut keep = items.len();
    let mut cut = Cut::None;
    for (i, it) in items.iter().enumerate() {
        let over_count = cap > 0 && i >= cap;
        let over_bytes = cap_mib > 0 && i > 0 && bytes.saturating_add(it.size) > limit_bytes;
        if over_count || over_bytes {
            keep = i;
            cut = if over_count { Cut::Count } else { Cut::Bytes };
            break;
        }
        bytes = bytes.saturating_add(it.size);
    }
    let mut items = items;
    items.truncate(keep);
    (items, cut)
}

/// `(start_begin, start_end)` of a run's items in COMPILE order (least important first): the start set (`Item::boot`) is the tail. `(0, 0)` when no item is part of it; `start_begin` is 0 when all are.
fn start_span(items: &[Item]) -> (usize, usize) {
    if !items.iter().any(|it| it.boot) {
        return (0, 0);
    }
    let begin = items.iter().rposition(|it| !it.boot).map_or(0, |i| i + 1);
    (begin, items.len())
}

/// Starts a run of `plan` for `cfg` with `compiler`. The plan's items are the order; the state file is read here (what an earlier run did, and whether the cache still has it) and the workers start.
pub fn start(cfg: Config, mut plan: Plan, compiler: Arc<dyn Compiler>) -> Arc<Job> {
    let header = state_header(&cfg.chain, cfg.flags & FLAG_SIZE != 0, &cfg.stamp);
    NOCACHE.store(nocache_of(cfg.flags), Ordering::Relaxed);
    let game = cfg.docs.join("games").join(cfg.tid.to_ascii_uppercase());
    if cfg.flags & FLAG_SCOPE_START != 0 {
        plan.restrict_to_start();
    }
    let start_plan_count = plan.items.len();
    // The plan's order is the importance (most important first). What the cap lets in is the head of that list; it is compiled BACKWARDS, so that the most important libraries are the newest in
    // the system's compile cache (a ring that evicts the oldest first) and the ones a long run may push out are the ones nobody needed first.
    let (selected, cut) = select_under_cap(std::mem::take(&mut plan.items), cfg.cap, cfg.cap_mib);
    plan.items = selected;
    plan.items.reverse();
    let (start_begin, start_end) = start_span(&plan.items);
    let cooling = cfg.flags & FLAG_COOLING != 0;
    let state_path = game.join("prepare.tsv");
    let workers = cfg.workers.clamp(1, 8);
    let sh = Arc::new(Shared {
        plan,
        start_plan_count,
        start_begin,
        start_end,
        cut,
        service_pause_until_ms: AtomicU64::new(0),
        service_pause_ms: AtomicU64::new(SERVICE_RESTART_PAUSE_MS),
        service_deaths: AtomicUsize::new(0),
        compiler,
        paused: AtomicBool::new(false),
        cancelled: AtomicBool::new(false),
        want_workers: AtomicUsize::new(workers),
        thermal: AtomicI32::new(0),
        low_perf: AtomicBool::new(false),
        cooling: AtomicBool::new(cooling),
        heat_pause: AtomicBool::new(cfg.flags & FLAG_HEAT_PAUSE != 0),
        resumed: AtomicUsize::new(0),
        next: AtomicUsize::new(0),
        done: AtomicUsize::new(0),
        compiled: AtomicUsize::new(0),
        hit: AtomicUsize::new(0),
        skipped: AtomicUsize::new(0),
        failed: AtomicUsize::new(0),
        ms_sum_us: AtomicU64::new(0),
        ended: Mutex::new(None),
        ended_cv: Condvar::new(),
        started: Instant::now(),
        message: Mutex::new(String::new()),
        log: Mutex::new(Vec::new()),
        log_seq: AtomicU64::new(0),
        rows: Mutex::new(String::new()),
        state_path,
        header,
        done_rows: Mutex::new(HashMap::new()),
        digests: Mutex::new(HashMap::new()),
        boot_digests: Mutex::new(HashMap::new()),
        refresh_boot: AtomicBool::new(false),
        open_imgs: Mutex::new(HashMap::new()),
        retry_queue: Mutex::new(std::collections::VecDeque::new()),
        retried_xpc: Mutex::new(std::collections::HashSet::new()),
        in_flight: AtomicUsize::new(0),
        compiling: Mutex::new(HashMap::new()),
        pack_unchanged: AtomicBool::new(false),
        cfg,
    });
    let job = Arc::new(Job {
        sh: sh.clone(),
        threads: Mutex::new(Vec::new()),
    });
    let t = std::thread::Builder::new()
        .name("shader-prepare".into())
        .spawn({
            let job = job.clone();
            move || run(job, workers)
        });
    match t {
        Ok(h) => job.threads.lock().unwrap().push(h),
        Err(e) => {
            sh.set_message(format!("le fil de la préparation n'a pas démarré : {e}"));
            sh.finish(RunState::Failed);
        }
    }
    job
}

impl Job {
    pub fn snapshot(&self) -> Snapshot {
        let sh = &self.sh;
        let state = match *sh.ended.lock().unwrap() {
            Some(s) => s,
            None if sh.paused.load(Ordering::Relaxed) => RunState::Paused,
            None => RunState::Running,
        };
        Snapshot {
            state,
            title: sh.plan.title.clone(),
            total: sh.plan.items.len(),
            done: sh.done.load(Ordering::Relaxed),
            compiled: sh.compiled.load(Ordering::Relaxed),
            hit: sh.hit.load(Ordering::Relaxed),
            skipped: sh.skipped.load(Ordering::Relaxed),
            failed: sh.failed.load(Ordering::Relaxed),
            ms_sum: sh.ms_sum_us.load(Ordering::Relaxed) as f64 / 1000.0,
            elapsed: sh.started.elapsed().as_secs_f64(),
            pipelines: sh.plan.pipelines,
            groups: sh.plan.groups.clone(),
            start_begin: sh.start_begin,
            start_end: sh.start_end,
            huge_skipped: sh.plan.huge_skipped,
            service_deaths: sh.service_deaths.load(Ordering::Relaxed),
            workers: if state == RunState::Running {
                sh.effective()
            } else {
                0
            },
            message: sh.message.lock().unwrap().clone(),
            compiler: sh.compiler.label(),
            log: sh.log.lock().unwrap().clone(),
            log_seq: sh.log_seq.load(Ordering::Relaxed),
        }
    }
    pub fn pause(&self, on: bool) {
        self.sh.paused.store(on, Ordering::Relaxed);
        if on {
            self.sh.flush(true);
        }
    }
    pub fn cancel(&self) {
        self.sh.cancelled.store(true, Ordering::Relaxed);
    }
    /// The player's number of workers, live.
    pub fn set_workers(&self, n: usize) {
        self.sh.want_workers.store(n.clamp(1, 8), Ordering::Relaxed);
    }
    /// The phone's thermal state (0 nominal .. 3 critical) and the user's Low performance mode, as the app reads them every few seconds.
    pub fn set_heat(&self, state: i32, low_performance: bool) {
        self.sh.thermal.store(state.clamp(0, 3), Ordering::Relaxed);
        self.sh.low_perf.store(low_performance, Ordering::Relaxed);
    }
    /// The « Mode doux » on or off, live (the QoS and the worker count the run started with are the caller's: see `FLAG_COOLING`).
    pub fn set_cooling(&self, on: bool) {
        self.sh.cooling.store(on, Ordering::Relaxed);
    }
    /// « Pause quand l'iPhone chauffe » on or off, live (see `FLAG_HEAT_PAUSE`). Off: the thermal state given to `set_heat` changes nothing.
    pub fn set_heat_pause(&self, on: bool) {
        self.sh.heat_pause.store(on, Ordering::Relaxed);
    }
    /// Tests: how long (ms) the run waits after the compiler service died.
    pub fn set_service_pause_ms(&self, ms: u64) {
        self.sh.service_pause_ms.store(ms, Ordering::Relaxed);
    }
    /// Blocks until the run ends (or `timeout` passes); the final state.
    pub fn wait(&self, timeout: Duration) -> Option<RunState> {
        let mut e = self.sh.ended.lock().unwrap();
        let end = Instant::now() + timeout;
        while e.is_none() {
            let now = Instant::now();
            if now >= end {
                return None;
            }
            e = self.sh.ended_cv.wait_timeout(e, end - now).unwrap().0;
        }
        *e
    }
    pub fn finished(&self) -> bool {
        self.sh.ended.lock().unwrap().is_some()
    }
    /// Joins the worker threads of a run that ended.
    pub fn join(&self) {
        let hs: Vec<_> = self.threads.lock().unwrap().drain(..).collect();
        for h in hs {
            let _ = h.join();
        }
    }
}

fn nap(sh: &Shared, ms: u64) {
    // a pause or a cancel is looked at every 100 ms at most
    let mut left = ms;
    while left > 0 && !sh.cancelled.load(Ordering::Relaxed) {
        let step = left.min(100);
        std::thread::sleep(Duration::from_millis(step));
        left -= step;
    }
}

fn run(job: Arc<Job>, workers: usize) {
    let sh = job.sh.clone();
    let total = sh.plan.items.len();
    let who = sh.compiler.label();
    sh.say(format!("préparation des shaders de {} : {} bibliothèque(s) à voir (compilées par {who}, au plus {} de sources, {workers} tâche(s) au plus)", sh.plan.title, total, if sh.cfg.cap_mib > 0 { format!("{} Mio", sh.cfg.cap_mib) } else { "tout".to_string() }));
    sh.say(match sh.cut {
        Cut::None => "ordre : les moins utiles d'abord, le début du jeu en dernier (les plus récentes du cache de Metal sont celles qui y restent)".to_string(),
        Cut::Count => format!("ordre : les moins utiles d'abord, le début du jeu en dernier ; la liste est coupée à {} bibliothèques (les plus utiles sont gardées)", sh.cfg.cap),
        Cut::Bytes => format!("ordre : les moins utiles d'abord, le début du jeu en dernier ; la liste est coupée à {} Mio de sources (les plus utiles sont gardées)", sh.cfg.cap_mib),
    });
    if sh.start_end > 0 {
        sh.say(format!(
            "début du jeu : {} bibliothèque(s) en fin de liste, à partir de la {}e",
            sh.start_end - sh.start_begin,
            sh.start_begin + 1
        ));
    }
    if sh.plan.huge_skipped > 0 {
        sh.say(format!("{} très gros shaders jamais demandés par le jeu laissés de côté ({} Mio, plus de {} Mio chacun)", sh.plan.huge_skipped, sh.plan.huge_skipped_bytes >> 20, HUGE_LIBRARY_BYTES >> 20));
    }
    for (name, size) in &sh.plan.huge_named {
        sh.say(format!(
            "très grosse bibliothèque nommée par le jeu, gardée : {name} ({:.1} Mio)",
            *size as f64 / (1 << 20) as f64
        ));
    }
    // what an earlier run did
    let mut rows = HashMap::new();
    if let Ok(text) = fs::read_to_string(&sh.state_path) {
        rows = parse_state(&text, &sh.header);
        if rows.is_empty() && !text.is_empty() {
            sh.say("l'état d'une préparation précédente est d'une autre version de l'app, du système ou du moteur : on repart de zéro".into());
        }
    }
    let _ = fs::create_dir_all(sh.state_path.parent().unwrap_or(Path::new(".")));
    let pack_img = sh.plan.pack.join(format!("b-{}.img", sh.plan.chain));
    let current_pack = pack_identity(&pack_img);
    let pack_sidecar = sh.state_path.with_file_name("prepare.pack");
    let saved_pack = read_pack_identity(&pack_sidecar);
    let pack_unchanged = current_pack.is_some() && current_pack == saved_pack;
    sh.pack_unchanged.store(pack_unchanged, Ordering::Release);
    // does the cache still have it? compile a few of the libraries believed done and look at the time
    if !rows.is_empty() {
        let by_name: HashMap<&str, &Item> =
            sh.plan.items.iter().map(|i| (i.name.as_str(), i)).collect();
        let mut cand: Vec<(&str, i64)> = rows
            .iter()
            .filter(|(_, (_, ms))| *ms > HIT_MS as i64)
            .map(|(n, (_, ms))| (n.as_str(), *ms))
            .filter(|(n, _)| by_name.contains_key(n))
            .collect();
        // a probe is only as good as the cold time it is compared with: a library that took 30 ms to compile says little (a hit on a loaded phone can take as long), so the rows that were
        // clearly cold (`PROBE_COLD_MS` or more) are the ones probed when there are any
        if cand.iter().any(|(_, ms)| *ms >= PROBE_COLD_MS) {
            cand.retain(|(_, ms)| *ms >= PROBE_COLD_MS);
        }
        cand.sort();
        let n = cand.len().min(PROBE);
        let mut probe = Vec::new();
        let mut rec = Vec::new();
        for k in 0..n {
            let (name, ms) = cand[k * cand.len() / n];
            if let Ok(bytes) = sh.read_bytes(by_name[name])
                && let Ok(t) = sh.compiler.compile(name, &bytes, sh.cfg.flags)
            {
                probe.push(t);
                rec.push(ms);
            }
        }
        if probe_says_cached(&probe, &rec) {
            if n > 0 {
                sh.say(format!("{} bibliothèque(s) déjà préparées : le cache de Metal les a encore ({} contrôlées)", rows.len(), probe.len()));
            }
        } else {
            sh.say("le cache de Metal ne contient plus ce qui avait été préparé (le système l'a vidé ?) : on recommence".into());
            rows.clear();
        }
    }
    // the rows found count as done from the start: the leading items of the plan that have a row (the order is the same as the run that wrote them, a pause or a game launch only cut it
    // short), so the card goes on from where the last run stopped instead of counting from 0 again while the workers walk them (each is read and its digest checked, not compiled)
    let resumed = sh
        .plan
        .items
        .iter()
        .take_while(|it| rows.contains_key(&it.name))
        .count();
    if resumed > 0 {
        sh.resumed.store(resumed, Ordering::Relaxed);
        sh.done.store(resumed, Ordering::Relaxed);
        sh.say(format!(
            "reprise : {resumed} bibliothèque(s) déjà préparées sur {total}"
        ));
    }
    if rows.is_empty() {
        let _ = fs::write(&sh.state_path, format!("{}\n", sh.header));
        let _ = fs::remove_file(sh.state_path.with_file_name("prepare.done"));
        let _ = fs::remove_file(sh.state_path.with_file_name(START_DONE_FILE));
        let _ = fs::remove_file(&pack_sidecar);
        if let Some(id) = current_pack {
            write_pack_identity(&pack_sidecar, id);
        }
    }
    let has_unprepared_non_boot = sh.plan.items[..sh.start_begin]
        .iter()
        .any(|it| !rows.contains_key(&it.name));
    sh.refresh_boot
        .store(has_unprepared_non_boot, Ordering::Release);
    *sh.done_rows.lock().unwrap() = rows;
    sh.set_message(if resumed > 0 {
        format!("reprise : {resumed} sur {total} déjà préparées")
    } else {
        format!("{total} bibliothèque(s)")
    });
    let mut hs = Vec::new();
    for id in 0..workers.max(1) {
        let sh2 = sh.clone();
        let b = std::thread::Builder::new()
            .name(format!("shader-prepare-{id}"))
            .spawn(move || worker(sh2, id));
        match b {
            Ok(h) => hs.push(h),
            Err(e) => sh.say(format!("un fil de la préparation n'a pas démarré : {e}")),
        }
    }
    for h in hs {
        let _ = h.join();
    }
    sh.flush(true);
    let st = if sh.cancelled.load(Ordering::Relaxed) {
        RunState::Cancelled
    } else if sh.done.load(Ordering::Relaxed) < total {
        RunState::Failed
    } else {
        RunState::Done
    };
    if st == RunState::Done {
        if saved_pack.is_some() && !pack_unchanged {
            // the markers of an earlier run are the library's it prepared, not this one's: without this, naming the new library below made them say it too
            let _ = fs::remove_file(sh.state_path.with_file_name("prepare.done"));
            let _ = fs::remove_file(sh.state_path.with_file_name(START_DONE_FILE));
        }
        if let Some(id) = current_pack {
            write_pack_identity(&pack_sidecar, id);
        }
        let cap_marker = match sh.cut {
            Cut::None => Some(0u64),
            Cut::Bytes => Some(sh.cfg.cap_mib),
            Cut::Count => None,
        };
        if sh.cfg.flags & FLAG_SCOPE_START != 0 {
            // « Début du jeu »: never the whole-pack marker. Its own file says which cap it finished under and how many libraries it covered.
            if let Some(m) = cap_marker {
                let _ = fs::write(
                    sh.state_path.with_file_name(START_DONE_FILE),
                    format!("{}\n{m}\n{}\n", sh.header, sh.start_plan_count),
                );
            }
        } else if let Some(m) = cap_marker {
            let done_path = sh.state_path.with_file_name("prepare.done");
            let prev = done_cap_mib(
                &sh.cfg.docs,
                &sh.cfg.tid,
                &sh.cfg.chain,
                sh.cfg.flags & FLAG_SIZE != 0,
                &sh.cfg.stamp,
            );
            let next = match (prev, m) {
                (Some(0), _) | (_, 0) => 0,
                (Some(p), n) => p.max(n),
                (None, n) => n,
            };
            let _ = fs::write(&done_path, format!("{}\n{next}\n", sh.header));
        }
    }
    let (c, h, s, f) = (
        sh.compiled.load(Ordering::Relaxed),
        sh.hit.load(Ordering::Relaxed),
        sh.skipped.load(Ordering::Relaxed),
        sh.failed.load(Ordering::Relaxed),
    );
    let msg = match st {
        RunState::Done => format!(
            "terminé : {c} compilée(s), {h} déjà dans le cache, {s} déjà préparée(s) ou de source partagée, {f} sans compilation en {:.0} s",
            sh.started.elapsed().as_secs_f64()
        ),
        RunState::Cancelled => format!(
            "annulé après {} bibliothèque(s) (ce qui est fait est gardé : la prochaine préparation continue)",
            sh.done.load(Ordering::Relaxed)
        ),
        _ => "arrêté : un fil de la préparation n'a pas pu continuer".into(),
    };
    sh.say(format!("préparation de {} : {msg}", sh.plan.title));
    sh.set_message(msg);
    sh.finish(st);
}

fn memory_low() -> bool {
    let left = crate::sys::mem::available_bytes();
    left > 0 && left < MEMORY_FLOOR
}

fn worker(sh: Arc<Shared>, id: usize) {
    let mut class = sh.cfg.class;
    set_worker_class(class);
    let total = sh.plan.items.len();
    loop {
        if sh.cancelled.load(Ordering::Relaxed) {
            return;
        }
        // « Refroidissement » works at background QoS whatever the run was started with, and the mode may be switched while the run goes on
        let want_class = if sh.cooling.load(Ordering::Relaxed) {
            WorkerClass::Background
        } else {
            sh.cfg.class
        };
        if want_class != class {
            class = want_class;
            set_worker_class(class);
        }
        // Nothing left to take: every worker leaves, whatever the pause or the heat say and whether it is idle or not. A worker kept idle by the heat (`id >= allowed`) used to wait for a list the
        // others had already finished, and the run never ended; a pause after the last library was taken held the run the same way. (The cap is not looked at here: `start` cut the list to it.)
        if sh.next.load(Ordering::Acquire) >= total {
            if sh.drained() {
                return;
            }
            if sh.retry_queue.lock().unwrap().is_empty() {
                nap(&sh, 20);
                continue;
            }
        }
        // the compiler service died a moment ago: every worker waits for it to start again
        let now_ms = sh.started.elapsed().as_millis() as u64;
        let until = sh.service_pause_until_ms.load(Ordering::Relaxed);
        if now_ms < until {
            sh.set_message("le compilateur de Metal a été relancé : courte pause");
            nap(&sh, (until - now_ms).min(300));
            continue;
        }
        // pause (the user, a build), heat (fair: one worker; serious: none) and memory
        let allowed = sh.effective();
        if allowed == 0 || id >= allowed || memory_low() {
            if allowed == 0 {
                sh.flush(true);
                let t = sh.thermal.load(Ordering::Relaxed);
                sh.set_message(if sh.paused.load(Ordering::Relaxed) {
                    "en pause".to_string()
                } else if sh.heat_pause.load(Ordering::Relaxed)
                    && sh.cooling.load(Ordering::Relaxed)
                    && t >= 2
                {
                    "en pause : le téléphone est chaud, la préparation reprend quand il est revenu à tiède ou à froid"
                        .to_string()
                } else if sh.heat_pause.load(Ordering::Relaxed) && t >= 2 {
                    "en pause : le téléphone est chaud".to_string()
                } else {
                    "en attente".to_string()
                });
            } else if id >= allowed {
                let why = if sh.cooling.load(Ordering::Relaxed) {
                    "le mode doux est actif"
                } else if sh.heat_pause.load(Ordering::Relaxed)
                    && sh.thermal.load(Ordering::Relaxed) >= 1
                {
                    "le téléphone est tiède"
                } else {
                    "la basse performance est active"
                };
                sh.set_message(if allowed == 1 {
                    format!("une seule tâche : {why}")
                } else {
                    format!("{allowed} tâches : {why}")
                });
            } else {
                sh.set_message("en attente : la mémoire est basse");
            }
            nap(&sh, 300);
            continue;
        }
        // (the cap, Metal's cache keeps about this much, is checked at the top of the loop: the rest of the list is not compiled)
        let retry_idx = {
            let mut q = sh.retry_queue.lock().unwrap();
            if let Some(idx) = q.pop_front() {
                sh.in_flight.fetch_add(1, Ordering::AcqRel);
                Some(idx)
            } else {
                None
            }
        };
        let i = if let Some(idx) = retry_idx {
            idx
        } else {
            sh.in_flight.fetch_add(1, Ordering::AcqRel);
            let idx = sh.next.fetch_add(1, Ordering::AcqRel);
            if idx >= total {
                sh.in_flight.fetch_sub(1, Ordering::AcqRel);
                // the top of the loop decides whether the run is over or another library may still come back
                continue;
            }
            idx
        };
        struct InFlightGuard<'a>(&'a Shared);
        impl Drop for InFlightGuard<'_> {
            fn drop(&mut self) {
                self.0.in_flight.fetch_sub(1, Ordering::AcqRel);
            }
        }
        let _in_flight_guard = InFlightGuard(&sh);
        let it = &sh.plan.items[i];
        let prior = sh.done_rows.lock().unwrap().get(&it.name).cloned();
        let must_refresh_boot = it.boot && sh.refresh_boot.load(Ordering::Acquire);
        // only a library inside b-<chain>.img: a loose .metal (an override, a learned shader) is not covered by the pack's identity and is read and hashed below
        if sh.pack_unchanged.load(Ordering::Acquire)
            && it.span.is_some()
            && let Some((d, ms)) = &prior
            && (*ms < 0 || !must_refresh_boot)
        {
            // done before: header and pack identity matched, so skip reading & hashing the .img span
            record_prior_digest(&sh, it.boot, d.clone(), *ms);
            sh.skipped.fetch_add(1, Ordering::Relaxed);
            sh.count_done(i);
            continue;
        }
        let bytes = match sh.read_bytes(it) {
            Ok(b) => b,
            Err(_) => {
                sh.failed.fetch_add(1, Ordering::Relaxed);
                sh.count_done(i);
                continue;
            }
        };
        let dg = digest(&bytes);
        if let Some((d, ms)) = &prior
            && *d == dg
            && (*ms < 0 || !must_refresh_boot)
        {
            record_prior_digest(&sh, it.boot, dg, *ms);
            sh.skipped.fetch_add(1, Ordering::Relaxed);
            sh.count_done(i);
            continue;
        }
        // held until this library is done; dropped before `_in_flight_guard`, so the libraries it hands back are queued while this worker still counts as in flight
        let Some(_claim) = sh.claim(it.boot, &dg, i) else {
            continue;
        };
        let prior_ok = prior.as_ref().is_some_and(|(d, ms)| *d == dg && *ms >= 0);
        let prev_ok = {
            let map = if it.boot {
                &sh.boot_digests
            } else {
                &sh.digests
            };
            map.lock().unwrap().get(&dg).copied()
        };
        if let Some(ok) = prev_ok
            && (ok || !prior_ok)
        {
            // the same text compiled under another name (a cut unit's _b / _bx / _bf share one library in the host);
            // boot-tail items only deduplicate against other boot-tail items so earlier evicted compiles never suppress them
            sh.skipped.fetch_add(1, Ordering::Relaxed);
            sh.rows
                .lock()
                .unwrap()
                .push_str(&state_row(&it.name, &dg, if ok { 0 } else { -1 }));
            sh.count_done(i);
            continue;
        }
        if !it.boot {
            sh.refresh_boot.store(true, Ordering::Release);
        }
        match sh.compiler.compile(&it.name, &bytes, sh.cfg.flags) {
            Ok(ms) => {
                let map = if it.boot {
                    &sh.boot_digests
                } else {
                    &sh.digests
                };
                map.lock().unwrap().insert(dg.clone(), true);
                sh.compiled.fetch_add(1, Ordering::Relaxed);
                if ms <= HIT_MS {
                    sh.hit.fetch_add(1, Ordering::Relaxed);
                }
                sh.ms_sum_us
                    .fetch_add((ms * 1000.0) as u64, Ordering::Relaxed);
                sh.rows
                    .lock()
                    .unwrap()
                    .push_str(&state_row(&it.name, &dg, ms.round() as i64));
            }
            Err(e) => {
                if is_service_death(&e) {
                    // MTLCompilerService died (this library's source or a sibling's killed it): give it time to start again and retry once
                    let n = sh.service_deaths.fetch_add(1, Ordering::Relaxed) + 1;
                    let wait = sh.service_pause_ms.load(Ordering::Relaxed);
                    sh.service_pause_until_ms.fetch_max(
                        sh.started.elapsed().as_millis() as u64 + wait,
                        Ordering::Relaxed,
                    );
                    if sh.effective() > 1 && sh.retried_xpc.lock().unwrap().insert(i) {
                        sh.retry_queue.lock().unwrap().push_back(i);
                        sh.say(format!(
                            "le compilateur de Metal a été relancé sur {} ({} Kio) : nouvelle tentative après {} ms (mort n° {n})",
                            it.name,
                            bytes.len() >> 10,
                            wait
                        ));
                        continue;
                    }
                    sh.say(format!(
                        "le compilateur de Metal est mort sur {} ({} Kio) : cette bibliothèque est marquée sans compilation, pause de {} ms (mort n° {n})",
                        it.name,
                        bytes.len() >> 10,
                        wait
                    ));
                }
                let map = if it.boot {
                    &sh.boot_digests
                } else {
                    &sh.digests
                };
                map.lock().unwrap().entry(dg.clone()).or_insert(false);
                // Marked failed for this stamp (a `-1` row: a resume does not try it again) and the run goes on to the next library.
                if sh.failed.fetch_add(1, Ordering::Relaxed) < 3 {
                    sh.say(format!("{} n'a pas compilé : {e}", it.name));
                }
                sh.rows
                    .lock()
                    .unwrap()
                    .push_str(&state_row(&it.name, &dg, -1));
            }
        }
        sh.flush(false);
        let d = sh.count_done(i);
        if d.is_multiple_of(25) || d == total {
            sh.set_message(format!("{d} sur {total}"));
        }
    }
}

/// Forgets what a game's preparation did (the rows; the Metal cache itself is the system's).
pub fn reset(docs: &Path, tid: &str) -> bool {
    let dir = docs.join("games").join(tid.to_ascii_uppercase());
    let _ = fs::remove_file(dir.join("prepare.done"));
    let _ = fs::remove_file(dir.join(START_DONE_FILE));
    let _ = fs::remove_file(dir.join("prepare.pack"));
    fs::remove_file(dir.join("prepare.tsv")).is_ok()
}

fn record_prior_digest(sh: &Shared, boot: bool, dg: String, ms: i64) {
    let map = if boot { &sh.boot_digests } else { &sh.digests };
    map.lock()
        .unwrap()
        .entry(dg)
        .and_modify(|ok| *ok |= ms >= 0)
        .or_insert(ms >= 0);
}

fn pack_identity(path: &Path) -> Option<(u64, u64, u32)> {
    let meta = fs::metadata(path).ok()?;
    let len = meta.len();
    let mtime = meta.modified().ok()?;
    let dur = mtime.duration_since(std::time::UNIX_EPOCH).ok()?;
    Some((len, dur.as_secs(), dur.subsec_nanos()))
}

fn read_pack_identity(path: &Path) -> Option<(u64, u64, u32)> {
    let text = fs::read_to_string(path).ok()?;
    let mut parts = text.split_whitespace();
    let len = parts.next()?.parse().ok()?;
    let secs = parts.next()?.parse().ok()?;
    let nanos = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((len, secs, nanos))
}

/// The library of `pack` is another file than the one the last preparation went through (`prepare.pack`): its done markers go. After a rebuild with new shaders the card said
/// « Préparé » and refused a new preparation (C-5.6). [`plan_with`] calls it: it is what the card asks first, and it knows the pack in use (`Documents/shaders/<cache profile>/<id>`).
/// Nothing when either file cannot be read (a GL / Vulkan pack has no image).
fn forget_replaced_pack(game: &Path, pack: &Path, chain: &str) {
    let saved = read_pack_identity(&game.join("prepare.pack"));
    let now = pack_identity(&pack.join(format!("b-{chain}.img")));
    if let (Some(was), Some(now)) = (saved, now)
        && was != now
    {
        let _ = fs::remove_file(game.join("prepare.done"));
        let _ = fs::remove_file(game.join(START_DONE_FILE));
    }
}

fn write_pack_identity(path: &Path, id: (u64, u64, u32)) {
    let _ = fs::write(path, format!("{}\t{}\t{}\n", id.0, id.1, id.2));
}

/// Like [`prepared_count_in`], but returns `0` when `prepare.pack` records a different `b-<chain>.img` identity than `pack` currently holds (without removing `prepare.tsv`, so a resumed run can still skip unchanged libraries by content hash).
#[allow(clippy::too_many_arguments)]
pub fn prepared_count_for_pack(
    docs: &Path,
    pack: &Path,
    tid: &str,
    chain: &str,
    size_level: bool,
    stamp: &str,
    items: &[Item],
) -> usize {
    let game = docs.join("games").join(tid.to_ascii_uppercase());
    let saved = read_pack_identity(&game.join("prepare.pack"));
    let now = pack_identity(&pack.join(format!("b-{chain}.img")));
    if let (Some(was), Some(now)) = (saved, now)
        && was != now
    {
        return 0;
    }
    prepared_count_in(docs, tid, chain, size_level, stamp, items)
}

/// How many of the libraries of `items` (a plan's) a past run prepared, from the state file: a pack that is partly `.metallib` (the AIR compiler, or a rebuild) keeps the state rows of sources it no longer has,
/// which must not count as prepared.
pub fn prepared_count_in(
    docs: &Path,
    tid: &str,
    chain: &str,
    size_level: bool,
    stamp: &str,
    items: &[Item],
) -> usize {
    let p = docs
        .join("games")
        .join(tid.to_ascii_uppercase())
        .join("prepare.tsv");
    let state = parse_state(&read_text(&p), &state_header(chain, size_level, stamp));
    items
        .iter()
        .filter(|it| state.get(&it.name).is_some_and(|(_, ms)| *ms >= 0))
        .count()
}

/// The marker of a finished « Début du jeu » run (`FLAG_SCOPE_START`): header, the cap in MiB it finished under (0: none was hit), the number of libraries it covered.
pub const START_DONE_FILE: &str = "prepare.start.done";

/// Whether a « Début du jeu » run finished under this `stamp`: `Some((cap_mib, libraries))` (`cap_mib` 0: no cap hit), `None` when it never did, was cancelled, or the rows are another build's.
/// It says nothing about the whole pack: that is `done_cap_mib`.
pub fn start_done_cap_mib(
    docs: &Path,
    tid: &str,
    chain: &str,
    size_level: bool,
    stamp: &str,
) -> Option<(u64, usize)> {
    let p = docs
        .join("games")
        .join(tid.to_ascii_uppercase())
        .join(START_DONE_FILE);
    let text = read_text(&p);
    let header = state_header(chain, size_level, stamp);
    let mut lines = text.split('\n').map(|l| l.trim_end_matches('\r').trim());
    if lines.next() != Some(header.as_str()) {
        return None;
    }
    let cap = lines.next()?.parse::<u64>().ok()?;
    let n = lines.next()?.parse::<usize>().ok()?;
    Some((cap, n))
}

/// Whether a finished run completed under this `stamp` and up to which `cap_mib` (`Some(0)`: the whole pack, no cap hit; `Some(n)`: finished up to the `n` MiB cap; `None`: never finished or stale).
pub fn done_cap_mib(
    docs: &Path,
    tid: &str,
    chain: &str,
    size_level: bool,
    stamp: &str,
) -> Option<u64> {
    let p = docs
        .join("games")
        .join(tid.to_ascii_uppercase())
        .join("prepare.done");
    let text = read_text(&p);
    let header = state_header(chain, size_level, stamp);
    let mut lines = text.split('\n');
    if lines.next().map(|l| l.trim_end_matches('\r')) != Some(header.as_str()) {
        return None;
    }
    lines
        .next()
        .map(|l| l.trim_end_matches('\r').trim())
        .and_then(|s| s.parse::<u64>().ok())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    /// The rows of the state file a run prepared, whatever the plan holds now.
    fn prepared_count(docs: &Path, tid: &str, chain: &str, size_level: bool, stamp: &str) -> usize {
        let text = read_text(&docs.join("games").join(tid).join("prepare.tsv"));
        parse_state(&text, &state_header(chain, size_level, stamp))
            .values()
            .filter(|(_, ms)| *ms >= 0)
            .count()
    }

    /// A DMROMFS1 image of (name, bytes) files, laid out as dm/tools/romfs_image.py does: data first, then the index (root, entries, names).
    pub(crate) fn make_image(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut data = vec![0u8; 32];
        let mut ents = Vec::new();
        let mut pool = Vec::new();
        for (n, b) in files {
            let off = data.len() as u64;
            data.extend_from_slice(b);
            while !data.len().is_multiple_of(16) {
                data.push(0);
            }
            let flags = ibuilder_libpack::entry_flags(b);
            ents.push((
                off,
                b.len() as u64,
                pool.len() as u32,
                n.len() as u16,
                flags,
            ));
            pool.extend_from_slice(n.as_bytes());
        }
        let count = files.len() as u64 + 1;
        let mut index = Vec::new();
        index.extend_from_slice(&1u64.to_le_bytes());
        index.extend_from_slice(&(count - 1).to_le_bytes());
        index.extend_from_slice(&[0u8; 8]);
        for (a, b, no, nl, flags) in &ents {
            index.extend_from_slice(&a.to_le_bytes());
            index.extend_from_slice(&b.to_le_bytes());
            index.extend_from_slice(&no.to_le_bytes());
            index.extend_from_slice(&nl.to_le_bytes());
            index.extend_from_slice(&[1u8, *flags]);
        }
        index.extend_from_slice(&pool);
        let mut out = data;
        let ioff = out.len() as u64;
        out[..8].copy_from_slice(b"DMROMFS1");
        out[8..16].copy_from_slice(&ioff.to_le_bytes());
        out[16..24].copy_from_slice(&(index.len() as u64).to_le_bytes());
        out[24..32].copy_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&index);
        out
    }

    /// Waits for `cond`, up to a deadline far above any normal run (a loaded machine is slow, not wrong): the heat and pause
    /// tests used to sleep a fixed time and then expect a state, which failed at random when the test binary ran beside a build.
    fn until(what: &str, mut cond: impl FnMut() -> bool) {
        let end = std::time::Instant::now() + Duration::from_secs(20);
        while !cond() {
            assert!(
                std::time::Instant::now() < end,
                "still not true after 20 s: {what}"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Waits until the run is stopped (no compile in flight, `done` unchanged over 150 ms) and returns its `done`; then the caller
    /// checks it stays there. A run that is not really stopped makes this time out instead of passing by luck.
    fn settled(j: &Job, fake: &Fake, what: &str) -> usize {
        let mut last = usize::MAX;
        let mut since = std::time::Instant::now();
        let mut out = 0;
        until(what, || {
            let d = j.snapshot().done;
            if d != last || fake.active.load(Ordering::SeqCst) != 0 {
                last = d;
                since = std::time::Instant::now();
                return false;
            }
            out = d;
            since.elapsed() >= Duration::from_millis(150)
        });
        out
    }

    fn tmp(name: &str) -> PathBuf {
        let d = ibuilder_testkit::temp_dir().join(format!(
            "ibuilder-prep-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn hex_key(vs: &str, fs_: &str) -> String {
        let mut b = [0u8; 48];
        b[..vs.len()].copy_from_slice(vs.as_bytes());
        b[24..24 + fs_.len()].copy_from_slice(fs_.as_bytes());
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    /// A library whose sources are compressed is prepared as the plain one: the plan counts the sources' own sizes, the compiler gets the sources
    #[test]
    fn the_index_of_a_compressed_library_gives_the_sources_own_sizes() {
        let d = tmp("img-lz4");
        let src = "fragment float4 main0() { return 1.0; }\n".repeat(50);
        let rec = ibuilder_libpack::stored("a_b.metal", src.as_bytes(), true).unwrap();
        assert!(ibuilder_libpack::is_record(&rec));
        let img = make_image(&[("a_b.metal", &rec), ("c_b.metal", b"cc")]);
        fs::write(d.join("x.img"), &img).unwrap();
        let f = read_image_index(&d.join("x.img")).unwrap();
        assert_eq!((f[0].size, f[0].raw), (rec.len() as u64, src.len() as u64));
        assert_eq!((f[1].size, f[1].raw), (2, 2));
        // a compressed .json entry is never read for `raw`: even a corrupt compressed header on .json is skipped, while .metal still gives its uncompressed size
        let mut bad_json = rec.to_vec();
        bad_json[11] = 0xff;
        let with_json = make_image(&[
            ("a_b.metal", &rec),
            ("a_b.json", &bad_json),
            ("c_b.metal", b"cc"),
        ]);
        fs::write(d.join("with_json.img"), &with_json).unwrap();
        let fj = read_image_index(&d.join("with_json.img")).unwrap();
        assert_eq!(
            (fj[0].size, fj[0].raw),
            (rec.len() as u64, src.len() as u64)
        );
        assert_eq!(
            (fj[1].size, fj[1].raw),
            (bad_json.len() as u64, bad_json.len() as u64)
        );
        assert_eq!((fj[2].size, fj[2].raw), (2, 2));
        // a record that lies about its size on .metal: the library is unreadable, as with a damaged index
        let mut bad = rec.to_vec();
        bad[11] = 0xff;
        fs::write(d.join("bad.img"), make_image(&[("a_b.metal", &bad)])).unwrap();
        assert!(read_image_index(&d.join("bad.img")).is_none());
    }

    #[test]
    fn the_image_index_is_read_and_a_bad_one_is_refused() {
        let d = tmp("img");
        let img = make_image(&[
            ("a_b.metal", b"aaa"),
            ("a_b.json", b"{}"),
            ("c_b.metal", b"cc"),
        ]);
        fs::write(d.join("x.img"), &img).unwrap();
        let f = read_image_index(&d.join("x.img")).unwrap();
        assert_eq!(
            f.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(),
            ["a_b.metal", "a_b.json", "c_b.metal"]
        );
        assert_eq!(
            &img[f[0].offset as usize..(f[0].offset + f[0].size) as usize],
            b"aaa"
        );
        // not an image, a cut one, a count that does not fit
        fs::write(d.join("no.img"), b"hello").unwrap();
        assert!(read_image_index(&d.join("no.img")).is_none());
        fs::write(d.join("cut.img"), &img[..img.len() - 20]).unwrap();
        assert!(read_image_index(&d.join("cut.img")).is_none());
        let mut huge = img.clone();
        huge[24..32].copy_from_slice(&u64::MAX.to_le_bytes());
        fs::write(d.join("huge.img"), &huge).unwrap();
        assert!(read_image_index(&d.join("huge.img")).is_none());
        assert!(read_image_index(&d.join("missing.img")).is_none());
    }

    #[test]
    fn the_rows_name_their_libraries_once_each_in_order() {
        let r1 = hex_key("v1_b", "f1_b");
        let r2 = hex_key("v1_b", "f2_b");
        let text = format!(
            "# c\nS\ts1_b\t0\nS\ts1_b\t0\nC\tc1_b\nR\t{r1}\nR\t{r2}\nM\tt1_b\t{}\nX\tzz\n\nS\tbad key\t1\n",
            hex_key("m1_b", "")
        );
        let (names, pipes) = names_from_rows(&text);
        assert_eq!(
            names,
            ["s1_b", "c1_b", "v1_b", "f1_b", "f2_b", "m1_b", "t1_b"]
        );
        assert_eq!(pipes, 4, "c1, two render pairs, one mesh");
        assert_eq!(
            names_from_seen("# seen\n0123456789ABCDEF\ttext\nnot a key\n0123456789abcdef\n"),
            ["0123456789abcdef_b"]
        );
    }

    #[test]
    fn the_order_is_played_then_seen_then_seed_then_learned_then_the_rest() {
        let packed: Vec<String> = [
            "a_b.metal",
            "a_bx.metal",
            "b_b.metal",
            "b_bf.metal",
            "c_b.metal",
            "d_b.metal",
            "d_bx.metal",
            "e_bv.metal",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let learned = vec!["z_b.metal".to_string()];
        let o = order_libraries(
            &packed,
            &learned,
            &["c_b".into(), "nothere_b".into()],
            &["b_b".into(), "c_b".into()],
            &["d_b".into()],
        );
        let names: Vec<(&str, &str)> = o.iter().map(|(n, g)| (n.as_str(), g.word())).collect();
        assert_eq!(
            names,
            [
                ("c_b.metal", "played"),
                ("b_b.metal", "seen"),
                ("b_bf.metal", "seen"),
                ("d_b.metal", "seed"),
                ("d_bx.metal", "seed"),
                ("z_b.metal", "learned"),
                ("a_b.metal", "rest"),
                ("a_bx.metal", "rest"),
                ("e_bv.metal", "rest")
            ]
        );
        assert_eq!(o.len(), 9, "every library once: {names:?}");
    }

    #[test]
    fn the_state_file_is_trusted_only_under_its_own_header() {
        let h = state_header("ce42", true, "ios 26.1 build 7");
        let text = format!(
            "{h}\n{}{}{}garbage\nx\ty\n",
            state_row("a_b.metal", "d1", 300),
            state_row("b_b.metal", "d2", 0),
            state_row("c_b.metal", "d3", -1)
        );
        let rows = parse_state(&text, &h);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows["a_b.metal"], ("d1".to_string(), 300));
        assert!(
            parse_state(&text, &state_header("ce42", false, "ios 26.1 build 7")).is_empty(),
            "another optimization level"
        );
        assert!(
            parse_state(&text, &state_header("ce42", true, "ios 26.2 build 7")).is_empty(),
            "another OS"
        );
        assert!(
            parse_state(&text, &state_header("other", true, "ios 26.1 build 7")).is_empty(),
            "another chain"
        );
        assert_eq!(digest(b"abc").len(), 16);
        assert_ne!(digest(b"abc"), digest(b"abd"));
    }

    #[test]
    fn heat_and_low_performance_decide_how_many_workers_run() {
        // « Pause quand l'iPhone chauffe » ON: today's rule
        assert_eq!(allowed_workers(3, 0, false, true), 3);
        assert_eq!(allowed_workers(3, 0, true, true), 1);
        assert_eq!(allowed_workers(3, 1, false, true), 1, "warm: one");
        assert_eq!(allowed_workers(3, 2, false, true), 0, "serious: none");
        assert_eq!(allowed_workers(3, 3, true, true), 0);
        assert_eq!(allowed_workers(0, 0, false, true), 1);
        assert_eq!(allowed_workers(8, 0, false, true), 8);
        assert_eq!(allowed_workers(8, 0, true, true), 1);
        assert_eq!(allowed_workers(8, 1, false, true), 1);
        assert_eq!(allowed_workers(8, 2, false, true), 0);
        assert_eq!(allowed_workers(8, 3, true, true), 0);
    }

    #[test]
    fn without_the_heat_setting_no_thermal_state_pauses_or_reduces_the_run() {
        for t in 0..=3u8 {
            assert_eq!(allowed_workers(3, t, false, false), 3, "thermal {t}");
            assert_eq!(allowed_workers(8, t, false, false), 8, "thermal {t}");
            assert_eq!(allowed_workers(0, t, false, false), 1, "thermal {t}");
            // Low performance mode is its own rule and stays
            assert_eq!(
                allowed_workers(3, t, true, false),
                1,
                "thermal {t}, low performance"
            );
            // « Mode doux »: one worker, never none
            assert_eq!(
                allowed_workers_cooling(4, t, false),
                1,
                "cooling, thermal {t}"
            );
        }
    }

    #[test]
    fn a_probe_that_is_not_a_hit_means_the_cache_lost_the_rows() {
        assert!(
            probe_says_cached(&[2.0, 3.0, 1.0], &[300, 400, 250]),
            "hits"
        );
        assert!(
            !probe_says_cached(&[310.0, 280.0, 300.0], &[300, 400, 250]),
            "as slow as cold: lost"
        );
        assert!(
            probe_says_cached(&[60.0, 70.0, 65.0], &[400, 500, 450]),
            "a loaded phone: much faster than cold"
        );
        assert!(probe_says_cached(&[], &[]), "nothing to probe");
        assert!(
            !probe_says_cached(&[200.0], &[]),
            "slow, and no cold time to compare with"
        );
    }

    /// A compiler that sleeps `ms` for a source that says so (`// ms=NN`), fails for one that says `// bad`, and knows which texts it has seen (the second time is a hit).
    pub(crate) struct Fake {
        pub seen: Mutex<HashSet<String>>,
        pub calls: AtomicUsize,
        pub order: Mutex<Vec<String>>,
        pub cold_ms: u64,
        /// compiles running right now: a paused run is one where this stays 0 and `done` stops moving
        pub active: AtomicUsize,
    }
    impl Fake {
        pub fn new(cold_ms: u64) -> Arc<Fake> {
            Arc::new(Fake {
                seen: Mutex::new(HashSet::new()),
                calls: AtomicUsize::new(0),
                order: Mutex::new(Vec::new()),
                cold_ms,
                active: AtomicUsize::new(0),
            })
        }
    }
    impl Compiler for Fake {
        fn compile(&self, name: &str, text: &[u8], _flags: u32) -> Result<f64, String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.order.lock().unwrap().push(name.to_string());
            let s = String::from_utf8_lossy(text).into_owned();
            if s.contains("// bad") {
                return Err("erreur de test".into());
            }
            let hit = !self.seen.lock().unwrap().insert(s);
            let ms = if hit { 1 } else { self.cold_ms };
            self.active.fetch_add(1, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(ms));
            self.active.fetch_sub(1, Ordering::SeqCst);
            Ok(ms as f64)
        }
        fn label(&self) -> String {
            "le test".into()
        }
    }

    fn game(d: &Path, libs: &[(&str, String)], extra: &[(&str, &str)]) -> (PathBuf, PathBuf) {
        let docs = d.to_path_buf();
        let shaders = docs.join("shaders");
        let pack = shaders.join("0100AAAA00000000");
        fs::create_dir_all(&pack).unwrap();
        // a built game has its folder (the build's name.txt / source.txt): only a deleted one has not
        fs::create_dir_all(docs.join("games/0100AAAA00000000")).unwrap();
        let files: Vec<(&str, &[u8])> = libs.iter().map(|(n, t)| (*n, t.as_bytes())).collect();
        fs::write(pack.join("b-cc.img"), make_image(&files)).unwrap();
        for (n, t) in extra {
            fs::write(pack.join(n), t).unwrap();
        }
        (docs, shaders)
    }

    fn cfg(docs: &Path, shaders: &Path, workers: usize, cap: usize) -> Config {
        Config {
            docs: docs.to_path_buf(),
            shaders_root: shaders.to_path_buf(),
            tid: "0100AAAA00000000".into(),
            chain: "cc".into(),
            stamp: "test".into(),
            cap,
            cap_mib: 0,
            workers,
            class: WorkerClass::Default,
            flags: FLAG_SIZE,
        }
    }

    fn libs(n: usize) -> Vec<(String, String)> {
        (0..n)
            .map(|i| (format!("{i:04}_b.metal"), format!("// ms=5\nkernel {i}")))
            .collect()
    }

    /// Ocarina of Time, 2026-12-07: the game was deleted from the library (`games/<ID>` and its slot gone, its shader pack kept) while its preparation waited in the queue. The run
    /// created `games/<ID>/` again for its `prepare.tsv`, and the library showed that folder under « Prêts à construire », named by its id. A game with no folder has nothing to prepare,
    /// and asking does not create the folder.
    #[test]
    fn a_game_deleted_from_the_library_is_not_prepared_and_its_folder_is_not_made_again() {
        let d = tmp("deleted");
        let (docs, shaders) = game(&d, &[("0001_b.metal", "// ms=5\nkernel 1".into())], &[]);
        let folder = docs.join("games/0100AAAA00000000");
        assert!(
            plan(&docs, &shaders, "0100AAAA00000000", "cc")
                .nothing
                .is_none()
        );
        fs::remove_dir_all(&folder).unwrap();
        let p = plan(&docs, &shaders, "0100aaaa00000000", "cc");
        let why = p.nothing.as_deref().unwrap_or_default();
        assert!(
            why.contains("plus dans la bibliothèque") && why.contains("games/0100AAAA00000000"),
            "{why}"
        );
        assert!(p.items.is_empty());
        assert!(
            !folder.exists(),
            "planning a deleted game must not create games/<ID>/"
        );
    }

    #[test]
    fn a_plan_orders_the_pack_by_what_was_played_then_seen_then_seed() {
        let d = tmp("plan");
        let l = libs(6);
        let l2: Vec<(&str, String)> = l.iter().map(|(n, t)| (n.as_str(), t.clone())).collect();
        let (docs, shaders) = game(
            &d,
            &l2,
            &[
                ("shader_seen.tsv", "# seen\n0003\n"),
                ("pso_manifest.tsv", "S\t0004_b\t0\n"),
            ],
        );
        fs::create_dir_all(docs.join("games/0100AAAA00000000")).unwrap();
        fs::write(
            docs.join("games/0100AAAA00000000/pso_user.tsv"),
            "S\t0005_b\t0\n",
        )
        .unwrap();
        let p = plan(&docs, &shaders, "0100aaaa00000000", "cc");
        assert!(p.nothing.is_none());
        let names: Vec<&str> = p.items.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(
            &names[..2],
            ["0005_b.metal", "0004_b.metal"],
            "played, then seed (a seen key must be 16 hex: this one is not)"
        );
        assert_eq!(p.in_pack, 6);
        assert_eq!(p.items.len(), 6);
        assert_eq!(p.groups[0], (Group::Played, 1));
        // no pack, no library for the chain, no sources
        assert!(
            plan(&docs, &shaders, "0100BBBB00000000", "cc")
                .nothing
                .is_some()
        );
        assert!(
            plan(&docs, &shaders, "0100AAAA00000000", "zz")
                .nothing
                .unwrap()
                .contains("zz")
        );
    }

    #[test]
    fn a_run_compiles_each_distinct_source_once_and_a_second_run_does_nothing_new() {
        let d = tmp("run");
        let mut l = libs(20);
        l[7].1 = l[3].1.clone(); // the same text under another name
        l[11].1 = "// ms=5\n// bad\n".into();
        let l2: Vec<(&str, String)> = l.iter().map(|(n, t)| (n.as_str(), t.clone())).collect();
        let (docs, shaders) = game(&d, &l2, &[]);
        let fake = Fake::new(40);
        let job = start(
            cfg(&docs, &shaders, 3, 1000),
            plan(&docs, &shaders, "0100AAAA00000000", "cc"),
            fake.clone(),
        );
        assert_eq!(job.wait(Duration::from_secs(30)), Some(RunState::Done));
        job.join();
        let s = job.snapshot();
        assert_eq!((s.total, s.done), (20, 20));
        assert_eq!(
            s.compiled, 18,
            "20 sources: one repeated, one that does not compile"
        );
        assert_eq!((s.skipped, s.failed), (1, 1));
        assert_eq!(s.hit, 0, "every compile was cold");
        assert!(s.message.contains("terminé"), "{}", s.message);
        // the state file: header, a row per library
        let text = fs::read_to_string(docs.join("games/0100AAAA00000000/prepare.tsv")).unwrap();
        assert!(text.starts_with("# prepare chain cc opt size stamp test\n"));
        assert_eq!(text.lines().count(), 21);
        assert!(
            text.lines()
                .any(|l| l.starts_with("0011_b.metal\t") && l.ends_with("\t-1"))
        );
        assert_eq!(
            prepared_count(&docs, "0100AAAA00000000", "cc", true, "test"),
            19
        );
        // a second run: the probe finds the cache (the fake answers 1 ms the second time), nothing is compiled again
        let calls = fake.calls.load(Ordering::SeqCst);
        let job2 = start(
            cfg(&docs, &shaders, 2, 1000),
            plan(&docs, &shaders, "0100AAAA00000000", "cc"),
            fake.clone(),
        );
        assert_eq!(job2.wait(Duration::from_secs(30)), Some(RunState::Done));
        let s2 = job2.snapshot();
        assert_eq!(s2.compiled, 0);
        assert_eq!(
            fake.calls.load(Ordering::SeqCst) - calls,
            PROBE.min(18),
            "only the probe compiled"
        );
        assert!(
            s2.log.iter().any(|l| l.contains("déjà préparées")),
            "{:?}",
            s2.log
        );
    }

    /// The twins (same text, three names) are last in the plan, which is compiled backwards, so two workers take them at the same moment. The first compile of the shared text ends only when every other text was compiled: the
    /// worker that met the twin must have gone on with the others instead of compiling the text again or waiting for it.
    #[test]
    fn the_same_text_met_by_two_workers_at_once_is_compiled_once() {
        struct Twins {
            others: usize,
            shared_calls: AtomicUsize,
            other_calls: AtomicUsize,
            held: AtomicBool,
            bad: bool,
        }
        impl Compiler for Twins {
            fn compile(&self, _name: &str, text: &[u8], _flags: u32) -> Result<f64, String> {
                if text != b"twin" {
                    self.other_calls.fetch_add(1, Ordering::SeqCst);
                    return Ok(40.0);
                }
                self.shared_calls.fetch_add(1, Ordering::SeqCst);
                let t = Instant::now();
                while self.other_calls.load(Ordering::SeqCst) < self.others {
                    if t.elapsed() > Duration::from_secs(20) {
                        self.held.store(true, Ordering::SeqCst);
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
                if self.bad {
                    return Err("erreur de test".into());
                }
                Ok(40.0)
            }
            fn label(&self) -> String {
                "le test".into()
            }
        }
        for bad in [false, true] {
            let d = tmp(if bad { "twins-bad" } else { "twins" });
            let mut l = libs(8);
            for twin in &mut l[5..] {
                twin.1 = "twin".into();
            }
            let l2: Vec<(&str, String)> = l.iter().map(|(n, t)| (n.as_str(), t.clone())).collect();
            let (docs, shaders) = game(&d, &l2, &[]);
            let c = Arc::new(Twins {
                others: 5,
                shared_calls: AtomicUsize::new(0),
                other_calls: AtomicUsize::new(0),
                held: AtomicBool::new(false),
                bad,
            });
            let job = start(
                cfg(&docs, &shaders, 3, 1000),
                plan(&docs, &shaders, "0100AAAA00000000", "cc"),
                c.clone(),
            );
            assert_eq!(job.wait(Duration::from_secs(60)), Some(RunState::Done));
            job.join();
            let s = job.snapshot();
            assert_eq!(c.shared_calls.load(Ordering::SeqCst), 1, "bad {bad}");
            assert!(
                !c.held.load(Ordering::SeqCst),
                "a worker waited for the twin instead of going on"
            );
            assert_eq!((s.total, s.done), (8, 8));
            let want = if bad { (5, 2, 1) } else { (6, 2, 0) };
            assert_eq!((s.compiled, s.skipped, s.failed), want, "bad {bad}");
            // one row each, with the result of the one compile
            let text = fs::read_to_string(docs.join("games/0100AAAA00000000/prepare.tsv")).unwrap();
            assert_eq!(text.lines().count(), 9, "{text}");
            assert_eq!(
                text.lines().filter(|l| l.ends_with("\t-1")).count(),
                if bad { 3 } else { 0 }
            );
        }
    }

    #[test]
    fn a_resume_after_the_cache_was_lost_starts_over_and_another_stamp_too() {
        let d = tmp("lost");
        let l = libs(12);
        let l2: Vec<(&str, String)> = l.iter().map(|(n, t)| (n.as_str(), t.clone())).collect();
        let (docs, shaders) = game(&d, &l2, &[]);
        let j = start(
            cfg(&docs, &shaders, 2, 1000),
            plan(&docs, &shaders, "0100AAAA00000000", "cc"),
            Fake::new(60),
        );
        assert_eq!(j.wait(Duration::from_secs(30)), Some(RunState::Done));
        // a NEW compiler has no cache: the probe is as slow as cold
        let fresh = Fake::new(60);
        let j2 = start(
            cfg(&docs, &shaders, 2, 1000),
            plan(&docs, &shaders, "0100AAAA00000000", "cc"),
            fresh.clone(),
        );
        assert_eq!(j2.wait(Duration::from_secs(30)), Some(RunState::Done));
        assert!(
            j2.snapshot()
                .log
                .iter()
                .any(|l| l.contains("ne contient plus")),
            "{:?}",
            j2.snapshot().log
        );
        assert_eq!(j2.snapshot().compiled, 12, "all compiled again");
        // another stamp (an OS update): the rows are not trusted
        let mut c = cfg(&docs, &shaders, 2, 1000);
        c.stamp = "ios 27".into();
        let j3 = start(c, plan(&docs, &shaders, "0100AAAA00000000", "cc"), fresh);
        assert_eq!(j3.wait(Duration::from_secs(30)), Some(RunState::Done));
        assert!(
            j3.snapshot()
                .log
                .iter()
                .any(|l| l.contains("d'une autre version")),
            "{:?}",
            j3.snapshot().log
        );
    }

    /// A compiler for the resume tests: a source says its cold time (`// ms=NN`), a text already seen answers in `hit_ms`.
    struct Timed {
        seen: Mutex<HashSet<String>>,
        calls: AtomicUsize,
        hit_ms: u64,
    }
    impl Timed {
        fn new(hit_ms: u64) -> Arc<Timed> {
            Arc::new(Timed {
                seen: Mutex::new(HashSet::new()),
                calls: AtomicUsize::new(0),
                hit_ms,
            })
        }
    }
    impl Compiler for Timed {
        fn compile(&self, _name: &str, text: &[u8], _flags: u32) -> Result<f64, String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let s = String::from_utf8_lossy(text).into_owned();
            let cold: u64 = s
                .lines()
                .next()
                .and_then(|l| l.strip_prefix("// ms="))
                .and_then(|n| n.trim().parse().ok())
                .unwrap_or(5);
            let ms = if self.seen.lock().unwrap().insert(s) {
                cold
            } else {
                self.hit_ms
            };
            std::thread::sleep(Duration::from_millis(ms));
            Ok(ms as f64)
        }
        fn label(&self) -> String {
            "le test".into()
        }
    }

    #[test]
    fn the_stamp_names_the_os_the_engine_and_the_options_but_not_the_app_build_nor_a_path() {
        let a = stamp("26.1", "fw1", 1);
        assert_eq!(a, "iOS 26.1 fw fw1 opts 1");
        // the build of the app is not an input: two IPAs of the same OS, engine and options share rows
        assert_eq!(a, stamp("26.1", "fw1", 1));
        // what does invalidate: the OS, the engine, the options
        assert_ne!(a, stamp("26.2", "fw1", 1));
        assert_ne!(a, stamp("26.1", "fw2", 1));
        assert_ne!(a, stamp("26.1", "fw1", 2));
        assert!(!a.contains('/'), "no path in a stamp");
    }

    #[test]
    fn a_preparation_resumes_after_the_app_container_moved_without_compiling_again() {
        // An IPA install gives Documents a new UUID path: the rows hold names and digests, never a path, and the plan is read again from the new root.
        let from = tmp("container-a");
        // cold times above a hit's, so the resume has rows to probe
        let l: Vec<(String, String)> = (0..30)
            .map(|i| (format!("{i:04}_b.metal"), format!("// ms=40\nkernel {i}")))
            .collect();
        let l2: Vec<(&str, String)> = l.iter().map(|(n, t)| (n.as_str(), t.clone())).collect();
        let (docs, shaders) = game(&from, &l2, &[]);
        let t = Timed::new(1);
        let mut c = cfg(&docs, &shaders, 2, 1000);
        c.stamp = stamp("26.1", "fw", 1);
        let j = start(
            c,
            plan(&docs, &shaders, "0100AAAA00000000", "cc"),
            t.clone(),
        );
        assert_eq!(j.wait(Duration::from_secs(30)), Some(RunState::Done));
        j.join();
        assert_eq!(j.snapshot().compiled, 30);
        let rows = fs::read_to_string(docs.join("games/0100AAAA00000000/prepare.tsv")).unwrap();
        assert!(
            !rows.contains(from.to_str().unwrap()),
            "no absolute path in the state file"
        );
        // the container moves
        let to = tmp("container-b");
        fs::remove_dir_all(&to).unwrap();
        fs::rename(&from, &to).unwrap();
        let (docs2, shaders2) = (to.clone(), to.join("shaders"));
        let before = t.calls.load(Ordering::SeqCst);
        let mut c2 = cfg(&docs2, &shaders2, 2, 1000);
        c2.stamp = stamp("26.1", "fw", 1);
        assert_eq!(
            prepared_count(&docs2, "0100AAAA00000000", "cc", true, &c2.stamp),
            30,
            "the shelf still says prepared"
        );
        let j2 = start(
            c2,
            plan(&docs2, &shaders2, "0100AAAA00000000", "cc"),
            t.clone(),
        );
        assert_eq!(j2.wait(Duration::from_secs(30)), Some(RunState::Done));
        let s2 = j2.snapshot();
        assert_eq!(s2.compiled, 0, "{:?}", s2.log);
        assert_eq!(s2.skipped, 30);
        assert_eq!(
            t.calls.load(Ordering::SeqCst) - before,
            PROBE,
            "only the probe compiled"
        );
    }

    #[test]
    fn a_new_app_build_with_the_same_os_engine_and_options_continues_instead_of_restarting() {
        let d = tmp("newbuild");
        let l = libs(30);
        let l2: Vec<(&str, String)> = l.iter().map(|(n, t)| (n.as_str(), t.clone())).collect();
        let (docs, shaders) = game(&d, &l2, &[]);
        let t = Timed::new(1);
        // the caller's stamp is made by `stamp`, which has no build in it: build 41 and build 42 call it with the same arguments
        let mk = |os: &str| {
            let mut c = cfg(&docs, &shaders, 2, 1000);
            c.stamp = stamp(os, "fw", 1);
            c
        };
        let j = start(
            mk("26.1"),
            plan(&docs, &shaders, "0100AAAA00000000", "cc"),
            t.clone(),
        );
        assert_eq!(j.wait(Duration::from_secs(30)), Some(RunState::Done));
        j.join();
        assert_eq!(j.snapshot().compiled, 30);
        // the "new build": same arguments, so the same header
        let j2 = start(
            mk("26.1"),
            plan(&docs, &shaders, "0100AAAA00000000", "cc"),
            t.clone(),
        );
        assert_eq!(j2.wait(Duration::from_secs(30)), Some(RunState::Done));
        let s2 = j2.snapshot();
        assert!(
            !s2.log.iter().any(|l| l.contains("on repart de zéro")),
            "{:?}",
            s2.log
        );
        assert_eq!(
            (s2.compiled, s2.skipped),
            (0, 30),
            "continued, nothing redone"
        );
        // a different OS version is a restart, on the other hand
        let j3 = start(
            mk("26.2"),
            plan(&docs, &shaders, "0100AAAA00000000", "cc"),
            t,
        );
        assert_eq!(j3.wait(Duration::from_secs(30)), Some(RunState::Done));
        assert!(
            j3.snapshot()
                .log
                .iter()
                .any(|l| l.contains("d'une autre version")),
            "{:?}",
            j3.snapshot().log
        );
    }

    #[test]
    fn a_resume_counts_what_is_done_from_the_first_second() {
        let d = tmp("resumed-done");
        let l = libs(40);
        let l2: Vec<(&str, String)> = l.iter().map(|(n, t)| (n.as_str(), t.clone())).collect();
        let (docs, shaders) = game(&d, &l2, &[]);
        let t = Timed::new(1);
        let j = start(
            cfg(&docs, &shaders, 1, 1000),
            plan(&docs, &shaders, "0100AAAA00000000", "cc"),
            t.clone(),
        );
        std::thread::sleep(Duration::from_millis(150));
        j.cancel();
        assert_eq!(j.wait(Duration::from_secs(10)), Some(RunState::Cancelled));
        j.join();
        let rows = parse_state(
            &fs::read_to_string(docs.join("games/0100AAAA00000000/prepare.tsv")).unwrap(),
            &state_header("cc", true, "test"),
        )
        .len();
        assert!(rows > 0 && rows < 40, "{rows}");
        let j2 = start(
            cfg(&docs, &shaders, 1, 1000),
            plan(&docs, &shaders, "0100AAAA00000000", "cc"),
            t.clone(),
        );
        j2.pause(true);
        // the first reading of the card after the resume line already shows the rows, not 0
        let t0 = Instant::now();
        while !j2.snapshot().log.iter().any(|l| l.contains("reprise :")) {
            assert!(
                t0.elapsed() < Duration::from_secs(10),
                "{:?}",
                j2.snapshot().log
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        let s = j2.snapshot();
        assert!(s.done >= rows, "{} done, {rows} rows", s.done);
        j2.pause(false);
        assert_eq!(j2.wait(Duration::from_secs(30)), Some(RunState::Done));
        let s = j2.snapshot();
        assert_eq!(s.done, 40, "never counted twice");
        assert_eq!(s.total, 40);
    }

    #[test]
    fn a_loaded_phone_answering_a_small_hit_slowly_does_not_restart_the_preparation() {
        // ten libraries that cost 30 ms cold (a hit on a busy phone costs as much) and two that cost 150: the probe looks at the clearly cold ones
        let d = tmp("loaded");
        let mut l: Vec<(String, String)> = (0..10)
            .map(|i| (format!("{i:04}_b.metal"), format!("// ms=30\nkernel {i}")))
            .collect();
        l.push(("0010_b.metal".into(), "// ms=150\nkernel big a".into()));
        l.push(("0011_b.metal".into(), "// ms=150\nkernel big b".into()));
        let l2: Vec<(&str, String)> = l.iter().map(|(n, t)| (n.as_str(), t.clone())).collect();
        let (docs, shaders) = game(&d, &l2, &[]);
        let t = Timed::new(30);
        let j = start(
            cfg(&docs, &shaders, 2, 1000),
            plan(&docs, &shaders, "0100AAAA00000000", "cc"),
            t.clone(),
        );
        assert_eq!(j.wait(Duration::from_secs(30)), Some(RunState::Done));
        j.join();
        let j2 = start(
            cfg(&docs, &shaders, 2, 1000),
            plan(&docs, &shaders, "0100AAAA00000000", "cc"),
            t,
        );
        assert_eq!(j2.wait(Duration::from_secs(30)), Some(RunState::Done));
        let s = j2.snapshot();
        assert_eq!(s.compiled, 0, "{:?}", s.log);
        assert!(!s.log.iter().any(|l| l.contains("ne contient plus")));
    }

    #[test]
    fn a_hot_phone_does_not_pause_the_run_unless_the_player_asked_for_it() {
        let d = tmp("hot-off");
        let l = libs(150);
        let l2: Vec<(&str, String)> = l.iter().map(|(n, t)| (n.as_str(), t.clone())).collect();
        let (docs, shaders) = game(&d, &l2, &[]);
        // setting OFF (the default): three workers at critical heat, never paused, never fewer
        let fake = Fake::new(30);
        let j = start(
            cfg(&docs, &shaders, 3, 1000),
            plan(&docs, &shaders, "0100AAAA00000000", "cc"),
            fake.clone(),
        );
        j.set_heat(3, false);
        until("critical: still the player's three workers", || {
            j.snapshot().workers == 3
        });
        let a = j.snapshot();
        until("critical: it goes on", || j.snapshot().done > a.done);
        assert_eq!(j.snapshot().workers, 3, "critical: never fewer");
        assert!(!j.snapshot().message.contains("chaud"));
        // switched on live: serious pauses it
        j.set_heat_pause(true);
        let b = settled(&j, &fake, "heat pause on: the run stops");
        std::thread::sleep(Duration::from_millis(400));
        assert_eq!(j.snapshot().done, b, "heat pause on: paused");
        // and off again: it goes on
        j.set_heat_pause(false);
        until("heat pause off: it goes on", || j.snapshot().done > b);
        assert_eq!(j.wait(Duration::from_secs(30)), Some(RunState::Done));
        j.join();
        // « Mode doux » without the heat setting: one worker, and never paused at critical
        let d = tmp("hot-off-cooling");
        let (docs, shaders) = game(&d, &l2, &[]);
        let mut c = cfg(&docs, &shaders, 3, 1000);
        c.flags |= FLAG_COOLING;
        let j = start(
            c,
            plan(&docs, &shaders, "0100AAAA00000000", "cc"),
            Fake::new(15),
        );
        j.set_heat(3, false);
        until("gentle mode: one worker", || j.snapshot().workers == 1);
        let a = j.snapshot();
        until("gentle mode at critical: not paused", || {
            j.snapshot().done > a.done
        });
        assert_eq!(j.snapshot().workers, 1, "gentle mode: one worker");
        assert_eq!(j.wait(Duration::from_secs(60)), Some(RunState::Done));
        j.join();
    }

    #[test]
    fn the_cap_stops_the_run_after_that_many_distinct_libraries_and_the_order_is_respected() {
        let d = tmp("cap");
        let l = libs(30);
        let l2: Vec<(&str, String)> = l.iter().map(|(n, t)| (n.as_str(), t.clone())).collect();
        let (docs, shaders) = game(
            &d,
            &l2,
            &[(
                "pso_manifest.tsv",
                "S\t0020_b\t0\nS\t0021_b\t0\nS\t0022_b\t0\n",
            )],
        );
        let fake = Fake::new(2);
        let j = start(
            cfg(&docs, &shaders, 1, 5),
            plan(&docs, &shaders, "0100AAAA00000000", "cc"),
            fake.clone(),
        );
        assert_eq!(j.wait(Duration::from_secs(30)), Some(RunState::Done));
        let s = j.snapshot();
        assert_eq!(s.compiled, 5);
        assert_eq!(
            (s.done, s.total),
            (5, 5),
            "the run is the 5 most important libraries, and it is complete"
        );
        // the 5 kept are the seed list (3) then the first two of the rest, compiled BACKWARDS: the seed list, the most important, is compiled last
        assert_eq!(
            *fake.order.lock().unwrap(),
            [
                "0001_b.metal",
                "0000_b.metal",
                "0022_b.metal",
                "0021_b.metal",
                "0020_b.metal"
            ]
        );
    }

    #[test]
    fn the_byte_cap_counts_distinct_source_and_stops_there() {
        let d = tmp("bytecap");
        // 40 libraries of ~64 KiB each, a cap of 1 MiB: sixteen compiled, the rest counted done
        let l: Vec<(String, String)> = (0..40)
            .map(|i| {
                (
                    format!("{i:04}_b.metal"),
                    format!("// ms=1\n{i}{}", "x".repeat(64 * 1024)),
                )
            })
            .collect();
        let l2: Vec<(&str, String)> = l.iter().map(|(n, t)| (n.as_str(), t.clone())).collect();
        let (docs, shaders) = game(&d, &l2, &[]);
        let mut c = cfg(&docs, &shaders, 1, 0);
        c.cap_mib = 1;
        let j = start(
            c,
            plan(&docs, &shaders, "0100AAAA00000000", "cc"),
            Fake::new(1),
        );
        assert_eq!(j.wait(Duration::from_secs(30)), Some(RunState::Done));
        let s = j.snapshot();
        assert_eq!(
            s.compiled, 15,
            "the 16th library would take the total over 1 MiB (16 x 64 KiB and their first lines): the list ends before it"
        );
        assert_eq!((s.done, s.total), (15, 15));
    }

    #[test]
    fn pause_resumes_where_it_was_and_cancel_keeps_what_is_done() {
        let d = tmp("pause");
        let l = libs(40);
        let l2: Vec<(&str, String)> = l.iter().map(|(n, t)| (n.as_str(), t.clone())).collect();
        let (docs, shaders) = game(&d, &l2, &[]);
        let fake = Fake::new(20);
        let j = start(
            cfg(&docs, &shaders, 1, 1000),
            plan(&docs, &shaders, "0100AAAA00000000", "cc"),
            fake.clone(),
        );
        until("some libraries are done before the pause", || {
            j.snapshot().done > 0
        });
        j.pause(true);
        until("paused", || j.snapshot().state == RunState::Paused);
        let before = settled(&j, &fake, "paused: the run stops");
        std::thread::sleep(Duration::from_millis(400));
        assert_eq!(j.snapshot().done, before, "nothing moves while paused");
        assert!(before > 0 && before < 40, "{before}");
        j.pause(false);
        until("resumed", || j.snapshot().done > before);
        j.cancel();
        assert_eq!(j.wait(Duration::from_secs(10)), Some(RunState::Cancelled));
        let done = j.snapshot().done;
        assert!(done < 40);
        // the next run goes on: the rows of the first are trusted (the probe finds the cache: the same fake)
        let j2 = start(
            cfg(&docs, &shaders, 2, 1000),
            plan(&docs, &shaders, "0100AAAA00000000", "cc"),
            fake.clone(),
        );
        assert_eq!(j2.wait(Duration::from_secs(30)), Some(RunState::Done));
        assert!(
            j2.snapshot().skipped >= done.saturating_sub(1),
            "{} skipped, {done} done before",
            j2.snapshot().skipped
        );
        assert_eq!(
            j2.snapshot().compiled + j2.snapshot().skipped + j2.snapshot().failed,
            40
        );
    }

    #[test]
    fn serious_heat_pauses_and_fair_heat_runs_one_worker() {
        let d = tmp("heat");
        let l = libs(60);
        let l2: Vec<(&str, String)> = l.iter().map(|(n, t)| (n.as_str(), t.clone())).collect();
        let (docs, shaders) = game(&d, &l2, &[]);
        let fake = Fake::new(15);
        let mut c = cfg(&docs, &shaders, 3, 1000);
        c.flags |= FLAG_HEAT_PAUSE;
        let j = start(
            c,
            plan(&docs, &shaders, "0100AAAA00000000", "cc"),
            fake.clone(),
        );
        j.set_heat(2, false);
        let a = settled(&j, &fake, "serious: the run stops");
        std::thread::sleep(Duration::from_millis(400));
        assert_eq!(j.snapshot().done, a, "serious: no worker takes a library");
        assert!(
            j.snapshot().message.contains("chaud"),
            "{}",
            j.snapshot().message
        );
        j.set_heat(1, false);
        until("fair: one worker goes on", || j.snapshot().done > a);
        assert_eq!(j.snapshot().workers, 1);
        j.set_heat(0, false);
        assert_eq!(j.wait(Duration::from_secs(30)), Some(RunState::Done));
    }

    #[test]
    fn a_loose_file_goes_over_the_image_as_the_host_reads_them() {
        let d = tmp("loose");
        let l = [
            ("a_b.metal", "// ms=1\nimage A".to_string()),
            ("b_b.metal", "// ms=1\nimage B".to_string()),
        ];
        let (docs, shaders) = game(&d, &l, &[]);
        let folder = docs.join("shaders/0100AAAA00000000/b-cc");
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("b_b.metal"), "// ms=1\nloose B").unwrap();
        fs::write(folder.join("c_b.metal"), "// ms=1\nloose C only").unwrap();
        let p = plan(&docs, &shaders, "0100AAAA00000000", "cc");
        let names: Vec<&str> = p.items.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(
            names,
            ["a_b.metal", "b_b.metal", "c_b.metal"],
            "the image's order, then a loose file the image lacks"
        );
        let read = |n: &str| {
            fs::read_to_string(&p.items.iter().find(|i| i.name == n).unwrap().path)
                .map(|_| ())
                .is_ok()
        };
        assert!(
            p.items[0].span.is_some() && p.items[1].span.is_none() && p.items[2].span.is_none(),
            "a loose file replaces the image's bytes"
        );
        assert!(read("b_b.metal"));
        let j = start(cfg(&docs, &shaders, 2, 100), p, Fake::new(1));
        assert_eq!(j.wait(Duration::from_secs(10)), Some(RunState::Done));
        assert_eq!(j.snapshot().compiled, 3);
    }

    #[test]
    fn a_pack_made_of_a_folder_and_the_learned_shaders_are_read_too() {
        let d = tmp("folder");
        let docs = d.clone();
        let pack = docs.join("shaders/0100AAAA00000000/b-cc");
        fs::create_dir_all(&pack).unwrap();
        fs::write(pack.join("a_b.metal"), "// ms=1\nA").unwrap();
        fs::write(pack.join("a_b.json"), "{}").unwrap();
        let learned = docs.join("games/0100AAAA00000000/learned_shaders/b-cc");
        fs::create_dir_all(&learned).unwrap();
        fs::write(learned.join("l_b.metal"), "// ms=1\nL").unwrap();
        fs::write(learned.join("a_b.metal"), "pack's wins").unwrap();
        let p = plan(&docs, &docs.join("shaders"), "0100AAAA00000000", "cc");
        let names: Vec<(&str, &str)> = p
            .items
            .iter()
            .map(|i| (i.name.as_str(), i.group.word()))
            .collect();
        assert_eq!(names, [("l_b.metal", "learned"), ("a_b.metal", "rest")]);
        let j = start(cfg(&docs, &docs.join("shaders"), 2, 100), p, Fake::new(1));
        assert_eq!(j.wait(Duration::from_secs(10)), Some(RunState::Done));
        assert_eq!(j.snapshot().compiled, 2);
        assert!(reset(&docs, "0100AAAA00000000"));
        assert!(!reset(&docs, "0100AAAA00000000"));
    }

    #[test]
    fn compute_first_moves_compute_libraries_to_front() {
        let compute: HashSet<String> = names_from_compute(
            "00000000000000aa\t{\"local\":[8,8,1],\"shared\":0}\n",
            "C\t00000000000000bb\n",
        )
        .into_iter()
        .collect();
        let order: Vec<(String, Group)> = vec![
            ("0000000000000011_b.metal".into(), Group::Seen),
            ("00000000000000aa_b.metal".into(), Group::Rest),
            ("00000000000000bb_bx.metal".into(), Group::Seed),
            ("0000000000000022_b.metal".into(), Group::Rest),
        ];
        let out = compute_first(order, &compute, |e| &e.0);
        assert_eq!(out[0].0, "00000000000000aa_b.metal");
        assert_eq!(out[1].0, "00000000000000bb_bx.metal");
        assert_eq!(out[2].0, "0000000000000011_b.metal");
        assert_eq!(out[3].0, "0000000000000022_b.metal");
    }

    #[test]
    fn side_libraries_bv_and_bp_are_ordered_symmetrically() {
        let packed: Vec<String> = vec![
            "0000000000000011_b.metal".into(),
            "0000000000000011_bv.metal".into(),
            "0000000000000011_bp.metal".into(),
            "0000000000000022_b.metal".into(),
            "0000000000000022_bx.metal".into(),
            "0000000000000022_bf.metal".into(),
        ];
        let played: Vec<String> = vec!["0000000000000011_b".into(), "0000000000000022_b".into()];
        let ordered = order_libraries(&packed, &[], &played, &[], &[]);
        assert_eq!(
            ordered,
            vec![
                ("0000000000000011_b.metal".into(), Group::Played),
                ("0000000000000022_b.metal".into(), Group::Played),
                ("0000000000000011_bv.metal".into(), Group::Played),
                ("0000000000000011_bp.metal".into(), Group::Played),
                ("0000000000000022_bx.metal".into(), Group::Played),
                ("0000000000000022_bf.metal".into(), Group::Played),
            ]
        );
        let set: HashSet<String> = ["0000000000000011_b".into()].into_iter().collect();
        let front = compute_first(ordered, &set, |(n, _)| n.as_str());
        assert_eq!(
            front
                .iter()
                .take(3)
                .map(|(n, _)| n.as_str())
                .collect::<Vec<_>>(),
            vec![
                "0000000000000011_b.metal",
                "0000000000000011_bv.metal",
                "0000000000000011_bp.metal",
            ]
        );
    }

    /// `shader_facts.tsv` has one row per shader that has a fact: a thread group for a compute shader, anything else a hand-written fact gives for a graphics shader. Only the first are compute.
    #[test]
    fn only_real_compute_shaders_are_taken_from_the_facts_and_the_map() {
        let facts = "# Answer table: key <TAB> fact JSON\n\
            00000000000000a1\t{\"local\":[8,8,1],\"shared\":0}\n\
            00000000000000a2\t{\"shared\":16,\"local\":[64,1,1]}\r\n\
            00000000000000b1\t{\"flat_input\":[3]}\n\
            00000000000000b2\t{\"local\":[]}\n\
            00000000000000b3\tnot json\n\
            00000000000000b4\n\
            xyz\t{\"local\":[1,1,1]}\n";
        assert_eq!(
            names_from_compute(facts, "S\t00000000000000c1_b\t0\nC\t00000000000000c2\nC\n"),
            [
                "00000000000000a1_b",
                "00000000000000a2_b",
                "00000000000000c2_b"
            ]
        );
        let map = "# kind: evidence\npackage\tindex\tstage\tdm_ctl_sha16\tsource\n\
            main\t0\tvertex\t00000000000000d1\tx\n\
            main\t1\tcompute\t00000000000000D2\tx\n\
            main\t2\tcompute\t00000000000000d2\tx\n\
            main\t3\tpixel\t00000000000000d3\tx\n";
        assert_eq!(names_from_map_compute(map), ["00000000000000d2_b"]);
    }

    /// A compute kernel the game USES (a `C` row of a list, a compute shader the seen list names) is the most important library of the plan; one only the facts or the map know keeps its place.
    #[test]
    fn only_the_compute_kernels_the_game_uses_lead_the_plan_and_a_capped_run_keeps_them() {
        let d = tmp("plan-compute");
        let names = [
            "0000000000000001",
            "0000000000000002",
            "0000000000000003",
            "00000000000000c1", // compute, facts only: nobody asks for it
            "00000000000000c2", // compute, a `C` row of the seed
            "00000000000000c3", // compute, named by the seen list
            "0000000000000004",
        ];
        let l: Vec<(String, String)> = names
            .iter()
            .map(|n| (format!("{n}_b.metal"), format!("// ms=1\nkernel {n}")))
            .collect();
        let l2: Vec<(&str, String)> = l.iter().map(|(n, t)| (n.as_str(), t.clone())).collect();
        let (docs, shaders) = game(
            &d,
            &l2,
            &[
                (
                    "shader_facts.tsv",
                    "# facts\n00000000000000c1\t{\"local\":[16,16,1],\"shared\":0}\n00000000000000c3\t{\"local\":[8,8,1],\"shared\":0}\n",
                ),
                (
                    "pso_manifest.tsv",
                    "S\t0000000000000003_b\t0\nC\t00000000000000c2_b\n",
                ),
                ("shader_seen.tsv", "00000000000000c3\n"),
            ],
        );
        let p = plan(&docs, &shaders, "0100AAAA00000000", "cc");
        let order: Vec<&str> = p.items.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(
            &order[..2],
            ["00000000000000c3_b.metal", "00000000000000c2_b.metal"],
            "the used kernels lead: {order:?}"
        );
        assert_eq!(p.items.len(), 7);
        let c1 = order
            .iter()
            .position(|n| *n == "00000000000000c1_b.metal")
            .unwrap();
        assert!(
            c1 >= 3,
            "the facts-only kernel keeps its place in the rest: {order:?}"
        );
        assert_eq!(
            p.groups,
            vec![(Group::Seen, 1), (Group::Seed, 2), (Group::Rest, 4)]
        );
        // a run cut after two libraries keeps the two kernels, and compiles them last
        let fake = Fake::new(1);
        let c = cfg(&docs, &shaders, 1, 2);
        let j = start(c, p, fake.clone());
        assert_eq!(j.wait(Duration::from_secs(30)), Some(RunState::Done));
        assert_eq!(
            *fake.order.lock().unwrap(),
            ["00000000000000c2_b.metal", "00000000000000c3_b.metal"]
        );
    }

    #[test]
    fn library_reads_are_not_nocache_unless_the_run_asks_for_it() {
        // the previous default: no F_NOCACHE advice; `FLAG_NOCACHE` is the opt-in, and no other flag turns it on
        assert!(!nocache_of(FLAG_SIZE | FLAG_COMPUTE_FIRST));
        assert!(!nocache_of(0));
        assert!(nocache_of(FLAG_SIZE | FLAG_NOCACHE));
        let f = File::open(std::env::current_exe().unwrap()).unwrap();
        let mut asked = 0;
        advise_if(false, &f, |_| asked += 1);
        assert_eq!(asked, 0, "not given by default");
        advise_if(true, &f, |_| asked += 1);
        assert_eq!(asked, 1);
    }

    #[test]
    fn done_cap_mib_records_full_and_mib_capped_runs_and_ignores_cancelled_or_stale() {
        let d = tmp("done-cap-mib");
        let big = "x".repeat(600 << 10);
        let (docs, shaders) = game(
            &d,
            &[
                ("0000000000000001_b.metal", big.clone()),
                ("0000000000000002_b.metal", format!("{big}//2")),
                ("0000000000000003_b.metal", format!("{big}//3")),
            ],
            &[],
        );
        let p = plan(&docs, &shaders, "0100AAAA00000000", "cc");

        // Run capped at 1 MiB (one 600 KiB library fits, a second would not)
        let mut c = cfg(&docs, &shaders, 1, 0);
        c.cap_mib = 1;
        let j = start(c.clone(), p.clone(), Fake::new(1));
        assert_eq!(j.wait(Duration::from_secs(30)), Some(RunState::Done));
        assert_eq!(
            done_cap_mib(&docs, "0100AAAA00000000", "cc", true, &c.stamp),
            Some(1)
        );
        assert_eq!(
            prepared_count(&docs, "0100AAAA00000000", "cc", true, &c.stamp),
            1
        );
        // Stale stamp -> None
        assert_eq!(
            done_cap_mib(&docs, "0100AAAA00000000", "cc", true, "other-stamp"),
            None
        );

        // Full uncapped run -> Some(0)
        reset(&docs, "0100AAAA00000000");
        c.cap_mib = 100;
        let j = start(c.clone(), p.clone(), Fake::new(1));
        assert_eq!(j.wait(Duration::from_secs(30)), Some(RunState::Done));
        assert_eq!(
            done_cap_mib(&docs, "0100AAAA00000000", "cc", true, &c.stamp),
            Some(0)
        );

        // Cancelled run -> None
        reset(&docs, "0100AAAA00000000");
        let j = start(c.clone(), p, Fake::new(200));
        std::thread::sleep(Duration::from_millis(20));
        j.cancel();
        assert_eq!(j.wait(Duration::from_secs(30)), Some(RunState::Cancelled));
        assert_eq!(
            done_cap_mib(&docs, "0100AAAA00000000", "cc", true, &c.stamp),
            None
        );
    }

    /// A pack of 8 libraries: 0005 played, 0001 and 0002 seen (a seen key is 16 hex), the rest unlisted.
    fn start_scope_game(d: &Path) -> (PathBuf, PathBuf) {
        let names: Vec<String> = (1..=8).map(|i| format!("{i:016x}")).collect();
        let l: Vec<(String, String)> = names
            .iter()
            .map(|n| (format!("{n}_b.metal"), format!("// ms=1\nkernel {n}")))
            .collect();
        let l2: Vec<(&str, String)> = l.iter().map(|(n, t)| (n.as_str(), t.clone())).collect();
        let seen = format!("# seen\n{}\n{}\n", names[0], names[1]);
        let (docs, shaders) = game(d, &l2, &[("shader_seen.tsv", seen.as_str())]);
        fs::create_dir_all(docs.join("games/0100AAAA00000000")).unwrap();
        fs::write(
            docs.join("games/0100AAAA00000000/pso_user.tsv"),
            format!("S\t{}_b\t0\n", names[4]),
        )
        .unwrap();
        (docs, shaders)
    }

    #[test]
    fn a_start_scope_run_prepares_only_played_and_seen_and_is_not_a_full_preparation() {
        let d = tmp("scope-start");
        let (docs, shaders) = start_scope_game(&d);
        let p = plan(&docs, &shaders, "0100AAAA00000000", "cc");
        assert_eq!(p.items.len(), 8);
        assert_eq!(p.start_count(), 3, "{:?}", p.groups);
        let mut c = cfg(&docs, &shaders, 1, 0);
        c.flags |= FLAG_SCOPE_START;
        let fake = Fake::new(1);
        let j = start(c.clone(), p.clone(), fake.clone());
        assert_eq!(j.wait(Duration::from_secs(30)), Some(RunState::Done));
        let s = j.snapshot();
        assert_eq!((s.total, s.done), (3, 3));
        assert_eq!(
            fake.calls.load(Ordering::SeqCst),
            3,
            "only the start's libraries"
        );
        assert_eq!(
            fake.order.lock().unwrap()[2],
            format!("{:016x}_b.metal", 5),
            "the played one is the most important: it is compiled last"
        );
        // recorded as its own scope, never as the whole pack
        assert_eq!(
            done_cap_mib(&docs, "0100AAAA00000000", "cc", true, &c.stamp),
            None
        );
        assert_eq!(
            start_done_cap_mib(&docs, "0100AAAA00000000", "cc", true, &c.stamp),
            Some((0, 3))
        );
        assert_eq!(
            start_done_cap_mib(&docs, "0100AAAA00000000", "cc", true, "other"),
            None
        );
        assert_eq!(
            prepared_count(&docs, "0100AAAA00000000", "cc", true, &c.stamp),
            3
        );
        // a full run then goes on from there (3 skipped) and writes the whole-pack marker
        let j2 = start(cfg(&docs, &shaders, 2, 0), p, Fake::new(1));
        assert_eq!(j2.wait(Duration::from_secs(30)), Some(RunState::Done));
        assert_eq!(j2.snapshot().total, 8);
        assert_eq!(
            done_cap_mib(&docs, "0100AAAA00000000", "cc", true, &c.stamp),
            Some(0)
        );
        // « Refaire » forgets both markers
        reset(&docs, "0100AAAA00000000");
        assert_eq!(
            start_done_cap_mib(&docs, "0100AAAA00000000", "cc", true, &c.stamp),
            None
        );
    }

    #[test]
    fn a_cancelled_start_scope_run_leaves_no_marker() {
        let d = tmp("scope-start-cancel");
        let (docs, shaders) = start_scope_game(&d);
        let p = plan(&docs, &shaders, "0100AAAA00000000", "cc");
        let mut c = cfg(&docs, &shaders, 1, 0);
        c.flags |= FLAG_SCOPE_START;
        let j = start(c.clone(), p, Fake::new(100));
        std::thread::sleep(Duration::from_millis(30));
        j.cancel();
        assert_eq!(j.wait(Duration::from_secs(30)), Some(RunState::Cancelled));
        assert_eq!(
            start_done_cap_mib(&docs, "0100AAAA00000000", "cc", true, &c.stamp),
            None
        );
    }

    #[test]
    fn cooling_with_the_heat_setting_runs_one_worker_goes_on_at_fair_stops_from_serious_and_resumes_at_fair()
     {
        assert_eq!(allowed_workers_cooling(4, 0, true), 1);
        assert_eq!(allowed_workers_cooling(4, 1, true), 1, "fair: it goes on");
        assert_eq!(allowed_workers_cooling(4, 2, true), 0);
        assert_eq!(allowed_workers_cooling(4, 3, true), 0);
        // without the mode, fair still runs one worker
        assert_eq!(allowed_workers(4, 1, false, true), 1);
        let d = tmp("cooling");
        let l = libs(60);
        let l2: Vec<(&str, String)> = l.iter().map(|(n, t)| (n.as_str(), t.clone())).collect();
        let (docs, shaders) = game(&d, &l2, &[]);
        let mut c = cfg(&docs, &shaders, 3, 1000);
        c.flags |= FLAG_COOLING | FLAG_HEAT_PAUSE;
        let fake = Fake::new(15);
        let j = start(
            c,
            plan(&docs, &shaders, "0100AAAA00000000", "cc"),
            fake.clone(),
        );
        j.set_heat(1, false);
        until("fair: one worker runs", || j.snapshot().workers == 1);
        j.set_heat(2, false);
        let a = settled(&j, &fake, "serious: the cooling run stops");
        std::thread::sleep(Duration::from_millis(400));
        assert_eq!(j.snapshot().done, a, "serious: the cooling run is stopped");
        assert!(
            j.snapshot().message.contains("chaud"),
            "{}",
            j.snapshot().message
        );
        j.set_heat(1, false);
        until("back to fair: it goes on", || j.snapshot().done > a);
        let b = j.snapshot().done;
        assert_eq!(j.snapshot().workers, 1, "one worker whatever was asked");
        j.set_heat(0, false);
        until("nominal: it goes on", || j.snapshot().done > b);
        j.set_cooling(false);
        j.set_heat(1, false);
        let c0 = j.snapshot().done;
        until("cooling off: fair runs one worker as before", || {
            j.snapshot().done > c0
        });
        j.set_heat(0, false);
        assert_eq!(j.wait(Duration::from_secs(30)), Some(RunState::Done));
    }

    #[test]
    fn an_idle_worker_does_not_outlive_a_run_that_stopped_at_the_cap() {
        // 2 workers, fair heat (one allowed): worker 1 is idle while worker 0 compiles up to the cap and leaves. Worker 1 must leave too.
        let d = tmp("idle-cap");
        let l = libs(30);
        let l2: Vec<(&str, String)> = l.iter().map(|(n, t)| (n.as_str(), t.clone())).collect();
        let (docs, shaders) = game(&d, &l2, &[]);
        let j = start(
            cfg(&docs, &shaders, 2, 3),
            plan(&docs, &shaders, "0100AAAA00000000", "cc"),
            Fake::new(5),
        );
        j.set_heat(1, false);
        assert_eq!(j.wait(Duration::from_secs(20)), Some(RunState::Done));
        let s = j.snapshot();
        assert_eq!((s.compiled, s.done), (3, s.total));
        j.join();
        // same under the cooling mode
        let d = tmp("idle-cap-cooling");
        let (docs, shaders) = game(&d, &l2, &[]);
        let mut c = cfg(&docs, &shaders, 2, 3);
        c.flags |= FLAG_COOLING | FLAG_HEAT_PAUSE;
        let j = start(
            c,
            plan(&docs, &shaders, "0100AAAA00000000", "cc"),
            Fake::new(5),
        );
        j.set_heat(1, false);
        assert_eq!(j.wait(Duration::from_secs(20)), Some(RunState::Done));
        j.join();
    }

    #[test]
    fn an_idle_worker_leaves_a_list_whose_last_library_was_taken_even_when_paused_or_hot() {
        // 1 library, 2 workers, cold compile of 1.5 s. Both wait paused; one is let go, takes it, and the pause comes back while it compiles: the other worker has nothing to take and must
        // not hold the run.
        let d = tmp("idle-last");
        let l = libs(1);
        let l2: Vec<(&str, String)> = l.iter().map(|(n, t)| (n.as_str(), t.clone())).collect();
        let (docs, shaders) = game(&d, &l2, &[]);
        let mut c = cfg(&docs, &shaders, 2, 0);
        c.flags |= FLAG_HEAT_PAUSE;
        let j = start(
            c.clone(),
            plan(&docs, &shaders, "0100AAAA00000000", "cc"),
            Fake::new(1500),
        );
        j.pause(true);
        std::thread::sleep(Duration::from_millis(400));
        j.pause(false);
        std::thread::sleep(Duration::from_millis(450));
        j.set_heat(2, false);
        assert_eq!(j.wait(Duration::from_secs(20)), Some(RunState::Done));
        assert_eq!(
            done_cap_mib(&docs, "0100AAAA00000000", "cc", true, &c.stamp),
            Some(0),
            "the whole list was done: its marker is written"
        );
        j.join();
    }

    #[test]
    fn inside_a_group_the_main_libraries_come_before_the_side_ones_and_compute_stays_first() {
        let packed: Vec<String> = ["a_b", "a_bx", "a_bf", "b_b", "b_bx", "c_b", "c_bf"]
            .iter()
            .map(|n| format!("{n}.metal"))
            .collect();
        let played = vec!["a_b".to_string(), "b_b".to_string()];
        let seen = vec!["c_b".to_string()];
        let o = order_libraries(&packed, &[], &played, &seen, &[]);
        let names: Vec<&str> = o.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(
            names[..7],
            [
                "a_b.metal",
                "b_b.metal",
                "a_bx.metal",
                "a_bf.metal",
                "b_bx.metal",
                "c_b.metal",
                "c_bf.metal"
            ],
            "played: mains then sides; seen after the whole played group"
        );
        assert_eq!(o.len(), 7, "the same libraries, nothing added or dropped");
        // a compute kernel still goes to the front, with its sides, before everyone else
        let set: HashSet<String> = ["b_b".to_string()].into_iter().collect();
        let o = compute_first(o, &set, |(n, _)| n.as_str());
        let names: Vec<&str> = o.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names[..3], ["b_b.metal", "b_bx.metal", "a_b.metal"]);
    }

    #[test]
    fn the_start_of_the_game_is_the_tail_of_the_run_and_a_start_run_is_all_of_it() {
        let d = tmp("threshold");
        let (docs, shaders) = start_scope_game(&d);
        let p = plan(&docs, &shaders, "0100AAAA00000000", "cc");
        // the 3 start libraries (one played, two seen) are compiled last: 5 before them, 3 after
        let fake = Fake::new(1);
        let j = start(cfg(&docs, &shaders, 1, 0), p.clone(), fake.clone());
        let s = j.snapshot();
        assert_eq!((s.start_begin, s.start_end, s.total), (5, 8, 8));
        assert_eq!(j.wait(Duration::from_secs(30)), Some(RunState::Done));
        j.join();
        let order = fake.order.lock().unwrap().clone();
        assert_eq!(
            order[5..],
            [
                format!("{:016x}_b.metal", 2),
                format!("{:016x}_b.metal", 1),
                format!("{:016x}_b.metal", 5)
            ],
            "the seen ones, then the played one: the start of the game is the newest"
        );
        // a compute kernel the game uses (a `C` row of the seed) is part of the start set whatever its group
        let k = format!("{:016x}", 8);
        fs::write(
            shaders.join("0100AAAA00000000/pso_manifest.tsv"),
            format!("C\t{k}_b\n"),
        )
        .unwrap();
        let p2 = plan(&docs, &shaders, "0100AAAA00000000", "cc");
        let j = start(cfg(&docs, &shaders, 1, 0), p2, Fake::new(1));
        assert_eq!(j.snapshot().start_begin, 4);
        assert_eq!(j.wait(Duration::from_secs(30)), Some(RunState::Done));
        j.join();
        // the « Début du jeu » run: the whole bar is the start
        let mut c = cfg(&docs, &shaders, 1, 0);
        c.flags |= FLAG_SCOPE_START;
        let j = start(c, p, Fake::new(1));
        let s = j.snapshot();
        assert_eq!((s.start_begin, s.start_end), (0, s.total));
        assert_eq!(j.wait(Duration::from_secs(30)), Some(RunState::Done));
        j.join();
    }

    // ---- the compute libraries the game uses, the huge libraries, the order, the service dying, the boot head ----

    fn sized(name: &str, size: u64) -> Item {
        Item {
            name: name.to_string(),
            group: Group::Rest,
            path: PathBuf::new(),
            span: None,
            size,
            boot: false,
        }
    }

    #[test]
    fn the_cap_keeps_a_prefix_of_the_importance_order_and_at_least_one_library() {
        let mib = 1u64 << 20;
        let items = || {
            vec![
                sized("a", 400 << 10),
                sized("b", 400 << 10),
                sized("c", 400 << 10),
                sized("d", 10),
            ]
        };
        let (kept, cut) = select_under_cap(items(), 0, 1);
        assert_eq!(
            kept.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(),
            ["a", "b"],
            "the third would go over 1 MiB, and the small fourth is not taken from further down"
        );
        assert_eq!(cut, Cut::Bytes);
        let (kept, cut) = select_under_cap(items(), 3, 0);
        assert_eq!((kept.len(), cut), (3, Cut::Count));
        let (kept, cut) = select_under_cap(items(), 0, 0);
        assert_eq!((kept.len(), cut), (4, Cut::None));
        let (kept, cut) = select_under_cap(items(), 0, 100);
        assert_eq!((kept.len(), cut), (4, Cut::None));
        let (kept, _) = select_under_cap(vec![sized("big", 5 * mib), sized("x", 1)], 0, 1);
        assert_eq!(
            kept.len(),
            1,
            "a first library bigger than the cap is still kept"
        );
        assert!(select_under_cap(Vec::new(), 0, 1).0.is_empty());
    }

    #[test]
    fn a_compiler_error_that_says_the_service_died_is_told_from_a_bad_source() {
        assert!(is_service_death(
            "Compiler encountered XPC_ERROR_CONNECTION_INTERRUPTED"
        ));
        assert!(is_service_death("XPC_ERROR_CONNECTION_INVALID"));
        assert!(is_service_death(&format!("{SERVICE_DEATH_TAG}whatever")));
        assert!(!is_service_death(
            "program_source:3:1: error: use of undeclared identifier 'x'"
        ));
        assert!(!is_service_death(""));
    }

    /// 1.5 MiB libraries: one nobody names (left out, counted, said in the log), one the seed list names (kept, its size in the log), one small.
    #[test]
    fn a_huge_library_no_list_names_is_left_out_and_one_a_list_names_stays() {
        let d = tmp("huge");
        let big = |tag: &str| {
            format!(
                "// ms=1\n// {tag}\n{}",
                "x".repeat(HUGE_LIBRARY_BYTES as usize + (512 << 10))
            )
        };
        let libs: Vec<(&str, String)> = vec![
            ("0000000000000001_b.metal", big("unnamed")),
            ("0000000000000002_b.metal", big("named")),
            ("0000000000000003_b.metal", "// ms=1\nkernel 3".to_string()),
        ];
        let (docs, shaders) = game(
            &d,
            &libs,
            &[("pso_manifest.tsv", "S\t0000000000000002_b\t0\n")],
        );
        let p = plan(&docs, &shaders, "0100AAAA00000000", "cc");
        let names: Vec<&str> = p.items.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(
            names,
            ["0000000000000002_b.metal", "0000000000000003_b.metal"]
        );
        assert_eq!((p.huge_skipped, p.in_pack), (1, 3));
        assert!(p.huge_skipped_bytes > HUGE_LIBRARY_BYTES);
        assert_eq!(p.huge_named.len(), 1);
        assert_eq!(p.huge_named[0].0, "0000000000000002_b.metal");
        // asked for explicitly, the library nobody names stays in
        let all = plan_with(&docs, &shaders, "0100AAAA00000000", "cc", true);
        assert_eq!((all.items.len(), all.huge_skipped), (3, 0));
        // the run says both
        let fake = Fake::new(1);
        let j = start(cfg(&docs, &shaders, 1, 0), p, fake.clone());
        assert_eq!(j.wait(Duration::from_secs(30)), Some(RunState::Done));
        let log = j.snapshot().log.join("\n");
        assert!(
            log.contains("1 très gros shaders jamais demandés par le jeu laissés de côté"),
            "{log}"
        );
        assert!(
            log.contains("nommée par le jeu, gardée : 0000000000000002_b.metal (1.5 Mio)"),
            "{log}"
        );
        assert!(
            !fake
                .order
                .lock()
                .unwrap()
                .iter()
                .any(|n| n == "0000000000000001_b.metal"),
            "never compiled"
        );
    }

    /// Everything the plan ranks, compiled backwards: the compute kernel the game uses is the newest, then the played library, the seen, the seed, the rest; the side libraries of a unit come before
    /// its main one.
    #[test]
    fn the_most_important_libraries_are_compiled_last_and_a_unit_s_variants_before_its_main_library()
     {
        let d = tmp("importance");
        let k = "00000000000000c1";
        let seen_key = "0000000000000051";
        let names = [
            format!("{k}_b"),
            "pl_b".into(),
            "pl_bx".into(),
            "pl_bf".into(),
            format!("{seen_key}_b"),
            "seed_b".into(),
            "rest_b".into(),
        ];
        let libs: Vec<(String, String)> = names
            .iter()
            .map(|n| (format!("{n}.metal"), format!("// ms=1\nkernel {n}")))
            .collect();
        let l2: Vec<(&str, String)> = libs.iter().map(|(n, t)| (n.as_str(), t.clone())).collect();
        let (docs, shaders) = game(
            &d,
            &l2,
            &[
                ("pso_manifest.tsv", &format!("S\tseed_b\t0\nC\t{k}_b\n")),
                ("shader_seen.tsv", &format!("{seen_key}\n")),
            ],
        );
        fs::create_dir_all(docs.join("games/0100AAAA00000000")).unwrap();
        fs::write(
            docs.join("games/0100AAAA00000000/pso_user.tsv"),
            "S\tpl_b\t0\n",
        )
        .unwrap();
        let p = plan(&docs, &shaders, "0100AAAA00000000", "cc");
        let fake = Fake::new(1);
        let j = start(cfg(&docs, &shaders, 1, 0), p, fake.clone());
        assert_eq!(j.wait(Duration::from_secs(30)), Some(RunState::Done));
        assert_eq!(
            *fake.order.lock().unwrap(),
            [
                "rest_b.metal".to_string(),
                "seed_b.metal".into(),
                format!("{seen_key}_b.metal"),
                "pl_bf.metal".into(),
                "pl_bx.metal".into(),
                "pl_b.metal".into(),
                format!("{k}_b.metal"),
            ],
            "rest, seed, seen, then the played group (its side libraries before its main one), the kernel last"
        );
    }

    /// Rows are keyed by name and digest, not by rank: a second run with a larger cap (other positions, other order) compiles only what the first did not.
    #[test]
    fn a_resume_does_not_care_where_a_library_stood_in_the_earlier_order() {
        let d = tmp("rank");
        let l = libs(6);
        let l2: Vec<(&str, String)> = l.iter().map(|(n, t)| (n.as_str(), t.clone())).collect();
        let (docs, shaders) = game(&d, &l2, &[]);
        let fake = Fake::new(40);
        let j = start(
            cfg(&docs, &shaders, 1, 3),
            plan(&docs, &shaders, "0100AAAA00000000", "cc"),
            fake.clone(),
        );
        assert_eq!(j.wait(Duration::from_secs(30)), Some(RunState::Done));
        assert_eq!(j.snapshot().compiled, 3);
        let before = fake.order.lock().unwrap().clone();
        assert_eq!(before, ["0002_b.metal", "0001_b.metal", "0000_b.metal"]);
        let fake2 = Fake::new(40);
        fake2
            .seen
            .lock()
            .unwrap()
            .extend(l.iter().take(3).map(|(_, t)| t.clone()));
        let j2 = start(
            cfg(&docs, &shaders, 1, 5),
            plan(&docs, &shaders, "0100AAAA00000000", "cc"),
            fake2.clone(),
        );
        assert_eq!(j2.wait(Duration::from_secs(30)), Some(RunState::Done));
        let s = j2.snapshot();
        assert_eq!((s.compiled, s.skipped, s.total, s.done), (2, 3, 5, 5));
        let order = fake2.order.lock().unwrap().clone();
        assert!(
            order.ends_with(&["0004_b.metal".to_string(), "0003_b.metal".to_string()]),
            "after the probe of what was done, only the two new ones: {order:?}"
        );
    }

    /// The compiler service died on one library: it is marked failed (never tried again by this stamp), the run goes on after a pause, and nothing loops.
    struct Crashy {
        calls: Mutex<Vec<(String, Instant)>>,
    }
    impl Compiler for Crashy {
        fn compile(&self, name: &str, text: &[u8], _flags: u32) -> Result<f64, String> {
            self.calls
                .lock()
                .unwrap()
                .push((name.to_string(), Instant::now()));
            std::thread::sleep(Duration::from_millis(2));
            if String::from_utf8_lossy(text).contains("// crash") {
                return Err("Compiler encountered XPC_ERROR_CONNECTION_INTERRUPTED".into());
            }
            Ok(2.0)
        }
        fn label(&self) -> String {
            "le test".into()
        }
    }

    #[test]
    fn a_library_that_kills_the_compiler_service_is_marked_failed_once_and_the_run_waits_then_goes_on()
     {
        let d = tmp("crash");
        let mut l = libs(6);
        l[3].1 = "// ms=1\n// crash\n".into();
        let l2: Vec<(&str, String)> = l.iter().map(|(n, t)| (n.as_str(), t.clone())).collect();
        let (docs, shaders) = game(&d, &l2, &[]);
        let c = Arc::new(Crashy {
            calls: Mutex::new(Vec::new()),
        });
        let j = start(
            cfg(&docs, &shaders, 1, 0),
            plan(&docs, &shaders, "0100AAAA00000000", "cc"),
            c.clone(),
        );
        j.set_service_pause_ms(400);
        assert_eq!(j.wait(Duration::from_secs(30)), Some(RunState::Done));
        let s = j.snapshot();
        assert_eq!((s.failed, s.service_deaths, s.done, s.total), (1, 1, 6, 6));
        assert!(
            s.log
                .iter()
                .any(|l| l.contains("le compilateur de Metal est mort sur 0003_b.metal")),
            "{:?}",
            s.log
        );
        let calls = c.calls.lock().unwrap().clone();
        let at = calls.iter().position(|(n, _)| n == "0003_b.metal").unwrap();
        assert_eq!(
            calls.iter().filter(|(n, _)| n == "0003_b.metal").count(),
            1,
            "never retried"
        );
        assert!(
            calls[at + 1].1 - calls[at].1 >= Duration::from_millis(390),
            "the next library waited for the service: {:?}",
            calls[at + 1].1 - calls[at].1
        );
        let text = fs::read_to_string(docs.join("games/0100AAAA00000000/prepare.tsv")).unwrap();
        assert!(
            text.lines()
                .any(|l| l.starts_with("0003_b.metal\t") && l.ends_with("\t-1"))
        );
        // the next run of this stamp does not try it again
        let c2 = Arc::new(Crashy {
            calls: Mutex::new(Vec::new()),
        });
        let j2 = start(
            cfg(&docs, &shaders, 1, 0),
            plan(&docs, &shaders, "0100AAAA00000000", "cc"),
            c2.clone(),
        );
        assert_eq!(j2.wait(Duration::from_secs(30)), Some(RunState::Done));
        assert_eq!(j2.snapshot().service_deaths, 0);
        assert!(
            !c2.calls
                .lock()
                .unwrap()
                .iter()
                .any(|(n, _)| n == "0003_b.metal")
        );
        // a source that is merely wrong is no death: no pause, no count
        let d = tmp("bad");
        let mut l = libs(4);
        l[1].1 = "// ms=1\n// bad\n".into();
        let l2: Vec<(&str, String)> = l.iter().map(|(n, t)| (n.as_str(), t.clone())).collect();
        let (docs, shaders) = game(&d, &l2, &[]);
        let j = start(
            cfg(&docs, &shaders, 1, 0),
            plan(&docs, &shaders, "0100AAAA00000000", "cc"),
            Fake::new(1),
        );
        assert_eq!(j.wait(Duration::from_secs(30)), Some(RunState::Done));
        assert_eq!((j.snapshot().failed, j.snapshot().service_deaths), (1, 0));
    }

    #[test]
    fn the_boot_head_follows_the_host_order_and_its_line_count() {
        // a seed of 1000 lines: the host builds ceil(500 * 100 / 1000) = 50% of the tasks before the first frame
        let mut seed = String::new();
        for i in 0..999 {
            seed.push_str(&format!("S\t{:016x}_b\t0\n", 0x1000 + i));
        }
        seed.push_str("S\t00000000000000a1_b\t0\n"); // the seen one, last in the seed
        let user = "S\tu0_b\t0\n# note\nS\tu1_b\t0\n";
        let seen = vec![
            "00000000000000a1_b".to_string(),
            "00000000000000a2_b".to_string(),
        ];
        let (names, lines) = boot_head_names(user, &seed, &seen, None);
        assert_eq!(
            lines, 502,
            "50% of 1003 lines (2 user, 1000 seed, 1 seen no list holds), rounded up"
        );
        assert_eq!(
            &names[..4],
            ["u0_b", "u1_b", "00000000000000a1_b", "00000000000000a2_b"],
            "this device's list, the seed's seen-first task, the seen shader no list holds, then the seed's order"
        );
        assert_eq!(names[4], format!("{:016x}_b", 0x1000));
        assert_eq!(names.len(), lines);
        // an environment's share, 100 meaning everything
        assert_eq!(boot_head_names(user, &seed, &seen, Some(100)).1, 1003);
        assert_eq!(boot_head_names(user, &seed, &seen, Some(1)).1, 11);
        // a seed of no more than 500 lines is built whole
        let short = "S\ta_b\t0\nC\tc_b\n";
        assert_eq!(boot_head_names("", short, &[], None).0, ["a_b", "c_b"]);
        assert!(boot_head_names("", "", &[], None).0.is_empty());
    }

    #[test]
    fn the_boot_head_of_a_pack_lists_its_libraries_with_their_side_libraries_and_the_kernels_seen()
    {
        let d = tmp("boot-head");
        let k = "00000000000000c1";
        let libs: Vec<(String, String)> =
            ["a_b", "a_bx", "b_b", "zz_b", "other_b", &format!("{k}_b")]
                .iter()
                .map(|n| (format!("{n}.metal"), format!("kernel {n}")))
                .collect();
        let l2: Vec<(&str, String)> = libs.iter().map(|(n, t)| (n.as_str(), t.clone())).collect();
        let (docs, shaders) = game(
            &d,
            &l2,
            &[
                ("pso_manifest.tsv", "S\ta_b\t0\nS\tabsent_b\t0\nC\tb_b\n"),
                ("shader_seen.tsv", &format!("{k}\n")),
                (
                    "shader_facts.tsv",
                    &format!("{k}\t{{\"local\":[8,8,1],\"shared\":0}}\n"),
                ),
            ],
        );
        let h = boot_head(&docs, &shaders, "0100AAAA00000000", "cc");
        assert!(h.nothing.is_none());
        let names: Vec<&str> = h.items.iter().map(|i| i.name.as_str()).collect();
        // the seen kernel is a line no list holds: it comes right after the seed's seen-first tasks; `a_b` and its side library go together, mains before sides
        assert_eq!(
            names,
            [
                "00000000000000c1_b.metal",
                "a_b.metal",
                "b_b.metal",
                "a_bx.metal"
            ]
        );
        assert_eq!(h.missing, 1, "absent_b is in no library");
        assert!(h.items.iter().all(|i| i.size > 0 && i.boot));
        let none = boot_head(&docs, &shaders, "0100BBBB00000000", "cc");
        assert!(none.nothing.is_some() && none.items.is_empty());
    }

    #[test]
    fn mixed_metallib_and_metal_pack_plans_only_metal_and_counts_matching_prepared() {
        let dir = crate::testutil::TempDir::new("air-prep-plan");
        let docs = dir.path().join("docs");
        let shaders = dir.path().join("shaders");
        let folder = shaders.join("0100AAAA00000000").join("b-cc");
        fs::create_dir_all(&folder).unwrap();
        fs::create_dir_all(docs.join("games/0100AAAA00000000")).unwrap();
        fs::write(folder.join("0001_b.metallib"), b"MTLB").unwrap();
        fs::write(folder.join("0002_b.metallib"), b"MTLB").unwrap();
        fs::write(
            folder.join("0003_b.metal"),
            b"fragment float4 main0() { return 0; }",
        )
        .unwrap();
        let p = plan(&docs, &shaders, "0100AAAA00000000", "cc");
        assert!(p.nothing.is_none());
        let names: Vec<&str> = p.items.iter().map(|it| it.name.as_str()).collect();
        assert_eq!(names, vec!["0003_b.metal"]);
        let game = docs.join("games/0100AAAA00000000");
        fs::create_dir_all(&game).unwrap();
        let hdr = state_header("cc", true, "stamp1");
        // rows of sources the pack no longer has (now .metallib) are not prepared libraries of this plan
        fs::write(
            game.join("prepare.tsv"),
            format!("{hdr}\n0001_b.metal\t0\t12\n0002_b.metal\t0\t15\n"),
        )
        .unwrap();
        assert_eq!(
            prepared_count_in(&docs, "0100AAAA00000000", "cc", true, "stamp1", &p.items),
            0
        );
        fs::write(
            game.join("prepare.tsv"),
            format!("{hdr}\n0001_b.metal\t0\t12\n0003_b.metal\t0\t15\n"),
        )
        .unwrap();
        assert_eq!(
            prepared_count_in(&docs, "0100AAAA00000000", "cc", true, "stamp1", &p.items),
            1
        );
    }

    #[test]
    fn layer_pack_reports_nothing_to_prepare_instead_of_rebuild() {
        for (dir_name, file_name, api) in [
            ("vk", "vk_shaders.tsv", "vk"),
            ("gl", "gl_shaders.tsv", "gl"),
        ] {
            let dir = crate::testutil::TempDir::new(&format!("prep-layer-{api}"));
            let docs = dir.path().join("docs");
            let shaders = dir.path().join("shaders");
            let tid = "0100CCCC00000000";
            let layer_dir = shaders.join(tid).join(dir_name);
            fs::create_dir_all(&layer_dir).unwrap();
            fs::create_dir_all(docs.join("games").join(tid)).unwrap();
            fs::write(layer_dir.join(file_name), "k\n").unwrap();
            let p = plan(&docs, &shaders, tid, "cc");
            let msg = p.nothing.as_deref().unwrap_or("");
            assert!(
                !msg.contains("reconstruis"),
                "{api} layer pack must not ask for rebuild: {msg}"
            );
            assert!(
                msg.contains("couche") || msg.contains(api),
                "{api} layer pack should explain no Metal preparation: {msg}"
            );
        }
    }

    #[test]
    fn scope_start_keeps_the_used_compute_kernels_outside_played_and_seen() {
        let dir = crate::testutil::TempDir::new("scope-start-compute");
        let docs = dir.path().join("docs");
        let shaders = dir.path().join("shaders");
        let pack = shaders.join("0100BBBB00000000");
        let folder = pack.join("b-cc");
        fs::create_dir_all(&folder).unwrap();
        fs::create_dir_all(docs.join("games/0100BBBB00000000")).unwrap();
        for k in ["0000000000000001", "0000000000000002"] {
            fs::write(
                folder.join(format!("{k}_b.metal")),
                b"fragment float4 main0() { return 0; }",
            )
            .unwrap();
        }
        for k in ["000000000000000c", "000000000000000d"] {
            fs::write(
                folder.join(format!("{k}_b.metal")),
                b"kernel void main0() {}",
            )
            .unwrap();
        }
        fs::write(pack.join("shader_seen.tsv"), "0000000000000001\n").unwrap();
        fs::write(
            pack.join("shader_facts.tsv"),
            "000000000000000c\t{\"local\":[8,8,1],\"shared\":0}\n000000000000000d\t{\"local\":[8,8,1],\"shared\":0}\n",
        )
        .unwrap();
        // the seed list asks for kernel c (a `C` row): it is part of the start although its group is `seed`; kernel d, which nothing asks for, is not
        fs::write(pack.join("pso_manifest.tsv"), "C\t000000000000000c_b\n").unwrap();
        let mut p = plan(&docs, &shaders, "0100BBBB00000000", "cc");
        assert_eq!(p.start_count(), 2);
        p.restrict_to_start();
        let mut names: Vec<&str> = p.items.iter().map(|it| it.name.as_str()).collect();
        names.sort();
        assert_eq!(
            names,
            vec!["0000000000000001_b.metal", "000000000000000c_b.metal"]
        );
        assert!(p.items.iter().all(|it| it.boot));
        assert_eq!(p.start_count(), 2);
        assert_eq!(p.groups.iter().map(|(_, n)| *n).sum::<usize>(), 2);
    }

    #[test]
    fn full_run_after_start_run_recompiles_boot_at_tail_while_noop_resume_skips() {
        let d = tmp("boot_after_start");
        let (docs, shaders) = start_scope_game(&d);
        let p = plan(&docs, &shaders, "0100AAAA00000000", "cc");

        // 1. « Début du jeu » run prepares only the 3 boot libraries
        let mut c_start = cfg(&docs, &shaders, 1, 0);
        c_start.flags |= FLAG_SCOPE_START;
        let fake1 = Fake::new(1);
        let j1 = start(c_start, p.clone(), fake1.clone());
        assert_eq!(j1.wait(Duration::from_secs(30)), Some(RunState::Done));
        j1.join();
        assert_eq!(fake1.order.lock().unwrap().len(), 3);

        // 2. Subsequent full run compiles the 5 non-boot libraries AND re-compiles the 3 boot libraries
        // at the tail so they stay newest in Metal's FIFO ring cache.
        let fake2 = Fake::new(1);
        let j2 = start(cfg(&docs, &shaders, 1, 0), p.clone(), fake2.clone());
        assert_eq!(j2.wait(Duration::from_secs(30)), Some(RunState::Done));
        j2.join();
        let order2 = fake2.order.lock().unwrap().clone();
        assert_eq!(
            order2.len(),
            8,
            "all 8 libraries compiled (5 rest + 3 boot refreshed at tail)"
        );
        assert_eq!(
            &order2[5..],
            &[
                format!("{:016x}_b.metal", 2),
                format!("{:016x}_b.metal", 1),
                format!("{:016x}_b.metal", 5),
            ]
        );

        // 3. A no-op full resume where nothing new is compiled still skips all 8 libraries.
        let fake3 = Fake::new(1);
        let j3 = start(cfg(&docs, &shaders, 1, 0), p, fake3.clone());
        assert_eq!(j3.wait(Duration::from_secs(30)), Some(RunState::Done));
        let s3 = j3.snapshot();
        j3.join();
        assert_eq!(s3.compiled, 0);
        assert_eq!(s3.skipped, 8);
    }

    #[test]
    fn huge_learned_library_is_kept() {
        let d = tmp("huge_learned");
        let docs = d.join("docs");
        let shaders = d.join("shaders");
        let pack = shaders.join("0100CCCC00000000");
        let folder = pack.join("b-cc");
        let learned = docs.join("games/0100CCCC00000000/learned_shaders/b-cc");
        fs::create_dir_all(&folder).unwrap();
        fs::create_dir_all(&learned).unwrap();
        let big = vec![b' '; (HUGE_LIBRARY_BYTES as usize) + 64];
        fs::write(learned.join("00000000000000aa_b.metal"), &big).unwrap();
        let p = plan(&docs, &shaders, "0100CCCC00000000", "cc");
        assert_eq!(p.huge_skipped, 0);
        assert_eq!(p.huge_named.len(), 1);
        assert_eq!(p.items.len(), 1);
        assert_eq!(p.items[0].group, Group::Learned);
    }

    #[test]
    fn failed_boot_library_is_never_retried_and_multiworker_still_refreshes_boot_tail() {
        let d = tmp("failed_boot_and_multiworker");
        let names: Vec<String> = (1..=8).map(|i| format!("{i:016x}")).collect();
        let l: Vec<(String, String)> = names
            .iter()
            .enumerate()
            .map(|(idx, n)| {
                let body = if idx == 4 {
                    "// bad\nkernel fail".to_string()
                } else if idx == 7 {
                    "// ms=40\nkernel slow".to_string()
                } else {
                    format!("// ms=1\nkernel {n}")
                };
                (format!("{n}_b.metal"), body)
            })
            .collect();
        let l2: Vec<(&str, String)> = l.iter().map(|(n, t)| (n.as_str(), t.clone())).collect();
        let seen = format!("# seen\n{}\n{}\n", names[0], names[1]);
        let (docs, shaders) = game(&d, &l2, &[("shader_seen.tsv", seen.as_str())]);
        fs::create_dir_all(docs.join("games/0100AAAA00000000")).unwrap();
        fs::write(
            docs.join("games/0100AAAA00000000/pso_user.tsv"),
            format!("S\t{}_b\t0\n", names[4]),
        )
        .unwrap();
        let p = plan(&docs, &shaders, "0100AAAA00000000", "cc");

        // 1. « Début du jeu » run: item 5 fails (-1), items 1 and 2 succeed
        let mut c_start = cfg(&docs, &shaders, 1, 0);
        c_start.flags |= FLAG_SCOPE_START;
        let fake1 = Fake::new(1);
        let j1 = start(c_start, p.clone(), fake1.clone());
        assert_eq!(j1.wait(Duration::from_secs(30)), Some(RunState::Done));
        let s1 = j1.snapshot();
        j1.join();
        assert_eq!(s1.failed, 1);
        assert_eq!(s1.compiled, 2);

        // 2. Full run with 2 workers: non-boot items compile (including slow item 8),
        // boot items 1 and 2 are refreshed at the tail, and failed boot item 5 is NOT retried.
        let fake2 = Fake::new(1);
        let j2 = start(cfg(&docs, &shaders, 2, 0), p, fake2.clone());
        assert_eq!(j2.wait(Duration::from_secs(30)), Some(RunState::Done));
        let s2 = j2.snapshot();
        j2.join();
        let order2 = fake2.order.lock().unwrap().clone();
        assert!(
            !order2.contains(&format!("{:016x}_b.metal", 5)),
            "failed -1 boot item must not be retried"
        );
        assert!(
            order2.contains(&format!("{:016x}_b.metal", 1)),
            "boot item 1 must be refreshed"
        );
        assert!(
            order2.contains(&format!("{:016x}_b.metal", 2)),
            "boot item 2 must be refreshed"
        );
        assert_eq!(s2.compiled, 7, "5 non-boot + 2 succeeded boot items");
    }

    #[test]
    fn boot_duplicate_of_non_boot_still_compiles_and_failed_duplicate_stays_failed() {
        let d = tmp("boot_dup_and_failed_dup");
        let shared = "fragment float4 main0() { return 1; }".to_string();
        let bad = "// bad\nfragment float4 main0() { return 2; }".to_string();
        let (docs, shaders) = game(
            &d,
            &[
                ("0000000000000001_b.metal", shared.clone()),
                ("0000000000000002_b.metal", shared),
                ("0000000000000003_b.metal", bad.clone()),
                ("0000000000000004_b.metal", bad),
            ],
            &[("shader_seen.tsv", "0000000000000002\n")],
        );

        let p = plan(&docs, &shaders, "0100AAAA00000000", "cc");
        let fake = Fake::new(1);
        let j = start(cfg(&docs, &shaders, 1, 0), p, fake.clone());
        assert_eq!(j.wait(Duration::from_secs(30)), Some(RunState::Done));
        j.join();

        let order = fake.order.lock().unwrap().clone();
        assert!(
            order.contains(&"0000000000000002_b.metal".to_string()),
            "boot item 2 must still compile at the tail even though non-boot item 1 had the same source: {order:?}"
        );
        // Only 0000000000000001 and 0000000000000002 succeeded; 0000000000000003 and 0000000000000004 must both be -1 (not prepared)
        let state = fs::read_to_string(docs.join("games/0100AAAA00000000/prepare.tsv")).unwrap();
        let rows = parse_state(&state, &state_header("cc", true, "test"));
        assert!(rows["0000000000000003_b.metal"].1 < 0);
        assert!(rows["0000000000000004_b.metal"].1 < 0);
        assert_eq!(
            prepared_count(&docs, "0100AAAA00000000", "cc", true, "test"),
            2
        );
    }

    #[test]
    fn start_done_marker_records_pre_cap_start_count_when_truncated_by_cap_mib() {
        let d = tmp("start_done_cap");
        let big_body = "x".repeat(600 << 10); // ~600 KiB each -> 2 items > 1 MiB
        let (docs, shaders) = game(
            &d,
            &[
                ("0000000000000001_b.metal", big_body.clone()),
                ("0000000000000002_b.metal", big_body.clone()),
                ("0000000000000003_b.metal", big_body),
            ],
            &[(
                "shader_seen.tsv",
                "0000000000000001\n0000000000000002\n0000000000000003\n",
            )],
        );
        let p = plan(&docs, &shaders, "0100AAAA00000000", "cc");
        assert_eq!(p.start_count(), 3);
        let mut c = cfg(&docs, &shaders, 1, 0);
        c.cap_mib = 1;
        c.flags |= FLAG_SCOPE_START;
        let j = start(c, p.clone(), Fake::new(1));
        assert_eq!(j.wait(Duration::from_secs(30)), Some(RunState::Done));
        j.join();
        assert_eq!(
            start_done_cap_mib(&docs, "0100AAAA00000000", "cc", true, "test"),
            Some((1, 3))
        );
    }

    #[test]
    fn prior_failed_boot_row_does_not_poison_previously_succeeded_duplicate_boot_row() {
        let d = tmp("prior_failed_boot_dup");
        let shared = "fragment float4 main0() { return 1; }".to_string();
        let (docs, shaders) = game(
            &d,
            &[
                ("0000000000000001_b.metal", shared.clone()),
                ("0000000000000002_b.metal", shared),
                (
                    "0000000000000003_b.metal",
                    "fragment float4 main0() { return 3; }".to_string(),
                ),
            ],
            &[("shader_seen.tsv", "0000000000000001\n0000000000000002\n")],
        );
        let p = plan(&docs, &shaders, "0100AAAA00000000", "cc");
        let dg = digest(b"fragment float4 main0() { return 1; }");
        let state_path = docs.join("games/0100AAAA00000000/prepare.tsv");
        fs::create_dir_all(state_path.parent().unwrap()).unwrap();
        // Item 2 (earlier in compile order, since boot items are reversed) failed (-1); item 1 succeeded (10 ms)
        fs::write(
            &state_path,
            format!(
                "{}\n{}\n{}\n",
                state_header("cc", true, "test"),
                state_row("0000000000000002_b.metal", &dg, -1).trim_end(),
                state_row("0000000000000001_b.metal", &dg, 10).trim_end(),
            ),
        )
        .unwrap();

        let fake = Fake::new(1);
        let j = start(cfg(&docs, &shaders, 1, 0), p, fake.clone());
        assert_eq!(j.wait(Duration::from_secs(30)), Some(RunState::Done));
        j.join();

        let order = fake.order.lock().unwrap().clone();
        assert!(
            order.contains(&"0000000000000001_b.metal".to_string()),
            "previously succeeded boot item 1 must still be refreshed, not poisoned by item 2's -1: {order:?}"
        );
        let state = fs::read_to_string(&state_path).unwrap();
        let rows = parse_state(&state, &state_header("cc", true, "test"));
        assert!(rows["0000000000000001_b.metal"].1 >= 0);
        assert!(rows["0000000000000002_b.metal"].1 < 0);
    }

    #[test]
    fn skipped_failure_does_not_poison_later_duplicate_after_prior_success() {
        let d = tmp("skip_fail_no_poison");
        let shared = "fragment float4 main0() { return 1; }".to_string();
        let (docs, shaders) = game(
            &d,
            &[
                ("0000000000000001.metal", shared.clone()),
                ("0000000000000002.metal", shared.clone()),
                ("0000000000000003.metal", shared),
            ],
            &[],
        );
        let p = plan(&docs, &shaders, "0100AAAA00000000", "cc");
        let dg = digest(b"fragment float4 main0() { return 1; }");
        let state_path = docs.join("games/0100AAAA00000000/prepare.tsv");
        fs::create_dir_all(state_path.parent().unwrap()).unwrap();
        // `start()` reverses non-boot items, so compile order is 3 -> 2 -> 1.
        // 3 failed (-1), 2 succeeded (10), and 1 (absent) must deduplicate to 0, not -1.
        fs::write(
            &state_path,
            format!(
                "{}\n{}\n{}\n",
                state_header("cc", true, "test"),
                state_row("0000000000000003.metal", &dg, -1).trim_end(),
                state_row("0000000000000002.metal", &dg, 10).trim_end(),
            ),
        )
        .unwrap();

        let fake = Fake::new(0);
        let j = start(cfg(&docs, &shaders, 1, 0), p, fake.clone());
        assert_eq!(j.wait(Duration::from_secs(30)), Some(RunState::Done));
        j.join();

        let order = fake.order.lock().unwrap().clone();
        assert!(
            !order.contains(&"0000000000000001.metal".to_string()),
            "1 should be deduplicated against 2's prior success, not compiled: {order:?}"
        );
        let state = fs::read_to_string(&state_path).unwrap();
        let rows = parse_state(&state, &state_header("cc", true, "test"));
        assert_eq!(rows["0000000000000001.metal"].1, 0);
    }

    #[test]
    fn plan_counts_air_metallibs_with_loose_dedup_and_all_air_pack() {
        let d = crate::testutil::TempDir::new("prepare_air_count");
        let docs = d.path().join("docs");
        let shaders = docs.join("shaders");
        let tid = "0100AAAA00000000";
        let folder = shaders.join(tid).join("b-cc");
        fs::create_dir_all(&folder).unwrap();
        fs::create_dir_all(docs.join("games").join(tid)).unwrap();
        // Mixed pack: 2 .metallib + 1 .metal
        fs::write(folder.join("aaaa000000000001_b.metallib"), b"MTLB").unwrap();
        fs::write(folder.join("aaaa000000000002_b.metallib"), b"MTLB").unwrap();
        fs::write(
            folder.join("aaaa000000000003_b.metal"),
            b"fragment float4 main0() { return 1; }",
        )
        .unwrap();
        let p = plan(&docs, &shaders, tid, "cc");
        assert_eq!(p.air_count, 2);
        assert_eq!(p.in_pack, 1);
        assert_eq!(p.items.len(), 1);
        assert!(p.nothing.is_none());

        // All-.metallib pack: nothing to compile, air_count still reported
        fs::remove_file(folder.join("aaaa000000000003_b.metal")).unwrap();
        let p2 = plan(&docs, &shaders, tid, "cc");
        assert_eq!(p2.air_count, 2);
        assert_eq!(p2.in_pack, 2);
        assert!(p2.nothing.is_some());
    }

    #[test]
    fn side_sources_of_air_units_are_left_to_play_and_the_rest_is_prepared() {
        let d = crate::testutil::TempDir::new("prepare_air_sides");
        let docs = d.path().join("docs");
        let shaders = docs.join("shaders");
        let tid = "0100AAAA00000000";
        let folder = shaders.join(tid).join("b-cc");
        let game = docs.join("games").join(tid);
        fs::create_dir_all(&folder).unwrap();
        fs::create_dir_all(&game).unwrap();
        let src = b"vertex float4 main0() { return 1; }";
        // unit 1 is AIR: its main and one side are .metallib, its pulling / depth / shadow sides stayed .metal
        fs::write(folder.join("aaaa000000000001_b.metallib"), b"MTLB").unwrap();
        fs::write(folder.join("aaaa000000000001_bx.metallib"), b"MTLB").unwrap();
        for s in ["bp", "bd", "bv", "bf"] {
            fs::write(folder.join(format!("aaaa000000000001_{s}.metal")), src).unwrap();
        }
        // unit 2 is not AIR: its main and its side stay in the plan
        fs::write(folder.join("aaaa000000000002_b.metal"), src).unwrap();
        fs::write(folder.join("aaaa000000000002_bp.metal"), src).unwrap();
        // this device's list names unit 1: still left to play, it is an AIR unit
        fs::write(
            game.join("pso_user.tsv"),
            "S\taaaa000000000001_b\tvs\nS\taaaa000000000002_b\tvs\n",
        )
        .unwrap();
        let p = plan(&docs, &shaders, tid, "cc");
        let names: Vec<&str> = p.items.iter().map(|it| it.name.as_str()).collect();
        assert_eq!(p.air_sides_skipped, 3, "{names:?}");
        assert!(names.contains(&"aaaa000000000002_b.metal"), "{names:?}");
        assert!(names.contains(&"aaaa000000000002_bp.metal"), "{names:?}");
        // C-2.15: the integer-input side of a shader the game shows is one its pipelines ask for
        let unit1 = |names: Vec<&str>| {
            names
                .iter()
                .filter(|n| n.starts_with("aaaa000000000001"))
                .map(|n| n.to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(unit1(names), ["aaaa000000000001_bv.metal"]);
        assert!(p.nothing.is_none());
        let head = boot_head(&docs, &shaders, tid, "cc");
        assert_eq!(
            unit1(head.items.iter().map(|it| it.name.as_str()).collect()),
            ["aaaa000000000001_bv.metal"]
        );
        // a shader nothing asked for keeps all its sides out
        fs::write(game.join("pso_user.tsv"), "S\taaaa000000000002_b\tvs\n").unwrap();

        // an all-AIR pack whose only sources are sides: nothing to prepare, and the card says why
        fs::remove_file(folder.join("aaaa000000000002_b.metal")).unwrap();
        fs::remove_file(folder.join("aaaa000000000002_bp.metal")).unwrap();
        let p2 = plan(&docs, &shaders, tid, "cc");
        assert!(p2.items.is_empty());
        assert_eq!(p2.air_sides_skipped, 4);
        assert!(
            p2.nothing.as_deref().unwrap_or("").contains("à la demande"),
            "{:?}",
            p2.nothing
        );

        // a learned side of an AIR unit (the game asked for it while it ran) is still prepared,
        // even when its base unit is also listed in pso_user.tsv (which gives it Group::Played).
        fs::remove_file(folder.join("aaaa000000000001_bv.metal")).unwrap();
        let ldir = game.join("learned_shaders").join("b-cc");
        fs::create_dir_all(&ldir).unwrap();
        fs::write(ldir.join("aaaa000000000003_bp.metal"), src).unwrap();
        fs::write(folder.join("aaaa000000000003_b.metallib"), b"MTLB").unwrap();
        fs::write(
            game.join("pso_user.tsv"),
            "S\taaaa000000000001_b\tvs\nS\taaaa000000000003_b\tvs\n",
        )
        .unwrap();
        let p3 = plan(&docs, &shaders, tid, "cc");
        assert_eq!(
            p3.items
                .iter()
                .map(|it| it.name.as_str())
                .collect::<Vec<_>>(),
            ["aaaa000000000003_bp.metal"]
        );
        let bh3 = boot_head(&docs, &shaders, tid, "cc");
        assert_eq!(
            bh3.items
                .iter()
                .map(|it| it.name.as_str())
                .collect::<Vec<_>>(),
            ["aaaa000000000003_bp.metal"]
        );
    }

    #[test]
    fn worker_stays_alive_to_drain_retry_queue_when_effective_drops_to_one() {
        let d = tmp("xpc_retry_in_flight");
        let (docs, shaders) = game(
            &d,
            &[
                (
                    "0000000000000001.metal",
                    "fragment float4 a() { return 1; }".into(),
                ),
                (
                    "0000000000000002.metal",
                    "fragment float4 b() { return 2; }".into(),
                ),
            ],
            &[],
        );
        let p = plan(&docs, &shaders, "0100AAAA00000000", "cc");

        struct XpcDeathOnceCompiler {
            job: Mutex<Option<Arc<Job>>>,
            first_death_done: AtomicBool,
            entered: std::sync::Barrier,
            calls: Mutex<Vec<String>>,
        }
        impl Compiler for XpcDeathOnceCompiler {
            fn compile(&self, name: &str, _src: &[u8], _flags: u32) -> Result<f64, String> {
                self.calls.lock().unwrap().push(name.to_string());
                if name == "0000000000000001.metal"
                    && !self.first_death_done.swap(true, Ordering::AcqRel)
                {
                    // Both workers have claimed their items; worker 0 finishes quickly while
                    // this worker stalls briefly, then fails with XPC death while effective() is still 2.
                    self.entered.wait();
                    std::thread::sleep(Duration::from_millis(40));
                    return Err("XPC_ERROR_CONNECTION_INTERRUPTED".into());
                }
                if name == "0000000000000002.metal" {
                    self.entered.wait();
                }
                Ok(20.0)
            }
            fn label(&self) -> String {
                "xpc-once".into()
            }
        }

        let comp = Arc::new(XpcDeathOnceCompiler {
            job: Mutex::new(None),
            first_death_done: AtomicBool::new(false),
            entered: std::sync::Barrier::new(2),
            calls: Mutex::new(Vec::new()),
        });
        let c = cfg(&docs, &shaders, 2, 0);
        let j = start(c, p, comp.clone());
        *comp.job.lock().unwrap() = Some(j.clone());
        j.sh.service_pause_ms.store(60, Ordering::Relaxed);

        let wait_start = Instant::now();
        while j.sh.service_deaths.load(Ordering::Relaxed) == 0 {
            assert!(
                wait_start.elapsed() < Duration::from_secs(5),
                "timed out waiting for service_deaths; snap={:?}",
                j.snapshot()
            );
            std::thread::sleep(Duration::from_millis(2));
        }
        j.set_cooling(true);
        j.set_heat(1, false);

        let st = j.wait(Duration::from_secs(10));
        j.join();
        assert_eq!(st, Some(RunState::Done));
        let snap = j.snapshot();
        assert_eq!(snap.done, 2);
        assert_eq!(snap.failed, 0);
        assert_eq!(snap.compiled, 2);
        let calls = comp.calls.lock().unwrap();
        assert_eq!(
            calls
                .iter()
                .filter(|n| n.as_str() == "0000000000000001.metal")
                .count(),
            2,
            "worker 0 must drain retried item after worker 1 hits XPC death"
        );
    }

    #[test]
    fn modified_pack_recompiles_changed_library_on_resume() {
        let d = tmp("pack_identity_resume");
        let docs = d.join("docs");
        let shaders = docs.join("shaders/classic_v1"); // the app's packs are in the flags' cache profile, not in Documents/shaders itself
        let tid = "0100AAAA00000000";
        let pack = shaders.join(tid);
        fs::create_dir_all(&pack).unwrap();
        fs::create_dir_all(docs.join("games").join(tid)).unwrap();
        let img = pack.join("b-cc.img");
        let done = || done_cap_mib(&docs, tid, "cc", true, "test");

        let lib_a = "fragment float4 a() { return 1; }";
        let lib_b_v1 = "fragment float4 b() { return 2; }";
        let lib_b_v2 = "fragment float4 b() { return 3; } // changed";
        fs::write(
            &img,
            make_image(&[
                ("0000000000000001.metal", lib_a.as_bytes()),
                ("0000000000000002.metal", lib_b_v1.as_bytes()),
            ]),
        )
        .unwrap();

        let fake1 = Fake::new(20);
        let p1 = plan(&docs, &shaders, tid, "cc");
        let j1 = start(cfg(&docs, &shaders, 1, 0), p1, fake1.clone());
        assert_eq!(j1.wait(Duration::from_secs(10)), Some(RunState::Done));
        j1.join();
        assert_eq!(fake1.order.lock().unwrap().len(), 2);
        plan(&docs, &shaders, tid, "cc");
        assert_eq!(done(), Some(0), "the same library: still prepared");

        // Modify b-cc.img with a different size & mtime, keeping lib_a unchanged and changing lib_b.
        std::thread::sleep(Duration::from_millis(20));
        fs::write(
            &img,
            make_image(&[
                ("0000000000000001.metal", lib_a.as_bytes()),
                ("0000000000000002.metal", lib_b_v2.as_bytes()),
            ]),
        )
        .unwrap();

        // C-5.6: a rebuilt library is not the one that was prepared: the card (its plan, then the marker) offers the preparation again
        let fake2 = Fake::new(20);
        let p2 = plan(&docs, &shaders, tid, "cc");
        assert_eq!(done(), None);
        let j2 = start(cfg(&docs, &shaders, 1, 0), p2, fake2.clone());
        assert_eq!(j2.wait(Duration::from_secs(10)), Some(RunState::Done));
        j2.join();
        assert_eq!(done(), Some(0));
        let compiled_run2 = fake2.order.lock().unwrap().clone();
        assert_eq!(
            compiled_run2,
            vec!["0000000000000002.metal".to_string()],
            "changed library must be recompiled while unchanged library is skipped"
        );
    }
}
