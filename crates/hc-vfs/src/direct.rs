//! DirectArchive for `.nsp` / `.xci` (and `.nsz` / `.xcz` when random access is possible): the
//! programme's RomFS **read in place**, at any offset, never extracted.
//!
//! An NCA's RomFS is AES-128-CTR, often LZ4-stored, may be sparse, and an update superposes it on
//! its base. [`DirectRomFs`] serves the **same logical byte stream** as the full extraction
//! ([`crate::extract::LogicalRomFs`], the same chooser and readers) to concurrent random reads:
//!
//! ```text
//!   read_at(off, len) ──► blocks of `Config::block` bytes ──► cache hit?  copy
//!                                                         └─► miss: job ──► worker k (own File,
//!                                                              own LogicalRomFs) decodes the
//!                                                              block, inserts it, wakes readers
//! ```
//!
//! Why worker threads: the decoders borrow their `File` (`Image<'a>`) and some are not `Sync`, so
//! each worker opens the container itself and keeps its file and its stream on its own stack. A
//! solid `.ncz` (a backward seek restarts decompression from the start) gets one worker, and is
//! refused outright unless [`Config::allow_solid_ncz`].
//!
//! The cache is an LRU of `Config::cache_blocks` decoded blocks, shared by all readers; a block
//! being decoded is marked in flight, so two readers that miss it wait for one decode. The
//! decompressed blocks of an `NCZBLOCK` `.ncz` are shared too ([`crate::ncz::SharedBlocks`]). A
//! sequential read asks for the next [`Config::readahead`] blocks ahead of time. The caller's
//! buffer is filled by `memcpy`, never by a system call (the 64 KiB bounce rule of
//! `contracts/hyper_abi.h`, seam 1).
//!
//! The keys passed to [`DirectRomFs::open`] stay in this process's Rust heap: never logged, never
//! written to a descriptor, never handed to the engine.

#![deny(unsafe_code)]

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread::JoinHandle;

use hc_keys::Keys;

use crate::extract::{self, LogicalRomFs, LogicalSource, Opened, Options};
use crate::ncz::SharedBlocks;

/// What to mount: the container, and the one holding the update when the image is a base + update
/// merge (the same path for a SuperXCI that carries both).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spec {
    pub container: PathBuf,
    pub update: Option<PathBuf>,
    /// An add-on content (DLC) instead of the programme: the RomFS of this title's Data NCA (`extract::logical_aoc_romfs`); `update` is then `None`.
    pub aoc: Option<u64>,
    /// The programme's title, in a container of several applications (`extract::Options::title`):
    /// `None` reads what `extract` reads by default.  A descriptor records the title it was written
    /// for, and its mount passes it here, so a collection's non-default game mounts its own RomFS.
    pub title: Option<u64>,
}

/// The identity of a mounted image: where its bytes come from and how long it is.  A descriptor
/// records it when written; a mount refuses a container that no longer matches it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub source: LogicalSource,
    pub len: u64,
}

impl fmt::Display for Identity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "titre {:016X}, programme {}{}, {} octets",
            self.source.title_id,
            self.source.program,
            self.source
                .update
                .as_deref()
                .map(|u| format!(" + mise à jour {u}"))
                .unwrap_or_default(),
            self.len
        )
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Config {
    /// Decoding threads (at least 1).  A solid `.ncz` always gets exactly one.
    pub workers: usize,
    /// The cache granularity, a power of two of at least 4 KiB.  256 KiB covers whole LZ4 blocks
    /// (64 KiB on the measured titles) so a block is never decoded twice for two neighbours.
    pub block: usize,
    /// Decoded blocks kept (the LRU's capacity).
    pub cache_blocks: usize,
    /// Blocks requested ahead when a read continues the previous one.
    pub readahead: usize,
    /// Mount a `.ncz` whose body is one solid zstd stream anyway (tests, measurements).
    pub allow_solid_ncz: bool,
    /// Mount an `NCZBLOCK` `.ncz` in the envelope no real file has exercised, the XCI/HFS0 of an
    /// `.xcz` ([`crate::ncz::Error::UntestedNczBlockEnvelope`]). Off by default, as
    /// [`extract::Options::allow_untested_ncz_envelope`], whose environment switch opens it too.
    pub allow_untested_ncz_envelope: bool,
}

impl Default for Config {
    fn default() -> Config {
        Config {
            workers: 4,
            block: 256 << 10,
            cache_blocks: 64,
            readahead: 4,
            allow_solid_ncz: false,
            allow_untested_ncz_envelope: false,
        }
    }
}

#[derive(Debug)]
pub enum Error {
    /// The container, or the RomFS stream inside it, could not be opened (the decoder's reason).
    Open(String),
    /// A `.ncz` with a solid zstd body: no random access (see the module documentation).
    SolidNcz(String),
    /// The container is not the one the descriptor was written for.
    Identity { expected: String, found: String },
    /// A configuration the mount cannot use.
    Config(String),
    /// A block failed to decode after the mount opened.
    Read(String),
    /// A worker thread could not be started or stopped answering.
    Worker(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Open(e) => write!(f, "DirectArchive: ouverture: {e}"),
            Error::SolidNcz(n) => write!(
                f,
                "DirectArchive: {n} est un .ncz à flux zstd continu (solid) : aucun accès aléatoire \
                 possible (chaque retour en arrière redécompresse depuis le début) — extraire RomFS.img"
            ),
            Error::Identity { expected, found } => write!(
                f,
                "DirectArchive: le conteneur ne correspond plus au descripteur (attendu {expected}, trouvé {found})"
            ),
            Error::Config(e) => write!(f, "DirectArchive: configuration: {e}"),
            Error::Read(e) => write!(f, "DirectArchive: lecture: {e}"),
            Error::Worker(e) => write!(f, "DirectArchive: fil de décodage: {e}"),
        }
    }
}

impl std::error::Error for Error {}

/// Counters of a mount, for the logs and the measurements.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Stats {
    pub reads: u64,
    pub bytes: u64,
    pub hits: u64,
    pub misses: u64,
    pub decoded_blocks: u64,
    pub readahead_blocks: u64,
}

#[derive(Default)]
struct Counters {
    reads: AtomicU64,
    bytes: AtomicU64,
    hits: AtomicU64,
    misses: AtomicU64,
    decoded: AtomicU64,
    readahead: AtomicU64,
}

struct Slot {
    data: Arc<Vec<u8>>,
    freq: u8,
    in_main: bool,
    /// a reader has taken this block once (the one it was decoded or read ahead for). That first collection is not a hit: a block read once, as a scan reads, must stay a candidate
    /// for the small queue's eviction; only a later collection raises `freq`
    collected: bool,
}

#[derive(Default)]
struct State {
    blocks: HashMap<u64, Slot>,
    small: VecDeque<u64>,
    main: VecDeque<u64>,
    cap: usize,
    /// a ceiling a memory warning ([`DirectRomFs::trim_cache`]) set: `set_cache_cap` may lower the cap under it but never raise it over it, until the hold expires
    ceiling: Option<(usize, std::time::Instant)>,
    inflight: HashSet<u64>,
    failed: HashMap<u64, String>,
    /// blocks a `fetch` is waiting for (block -> readers): never evicted, so a block decoded for a reader is still there when it comes to take it (concurrent readers on a small cache
    /// used to evict each other's blocks before they were collected: decoded again, over and over)
    pins: HashMap<u64, u32>,
}

impl State {
    fn new(cap: usize) -> Self {
        State {
            cap,
            ..State::default()
        }
    }

    fn pin(&mut self, b: u64) {
        *self.pins.entry(b).or_insert(0) += 1;
    }

    fn unpin(&mut self, b: u64) {
        if let Some(n) = self.pins.get_mut(&b) {
            *n -= 1;
            if *n == 0 {
                self.pins.remove(&b);
            }
        }
    }

    /// O(1) scan-resistant S3-FIFO eviction: one-hit scan blocks stay in `small` and do not
    /// displace hot `main` entries. A pinned block (a reader is waiting for it) is never
    /// evicted: when nothing else is left the cache stays over its limit until the readers have
    /// taken their blocks (at most the blocks of the reads in flight).
    fn evict_to(&mut self, limit: usize) -> usize {
        let mut evicted = 0usize;
        let small_cap = (limit / 4).max(1);
        // pinned candidates passed over since the last eviction or promotion: once every queued block has been passed, the rest is pinned
        let mut passed = 0usize;
        // pinned `small` blocks passed since `small` last lost one: once all are pinned, `main` is evicted instead (an over-full, all-pinned `small` used to keep the cache over its limit
        // with unpinned `main` blocks left in place)
        let mut small_passed = 0usize;
        while self.blocks.len() > limit {
            if passed > self.small.len() + self.main.len() {
                break;
            }
            if (self.small.len() > small_cap && small_passed < self.small.len())
                || self.main.is_empty()
            {
                let Some(b) = self.small.pop_front() else {
                    break;
                };
                let Some(slot) = self.blocks.get_mut(&b) else {
                    continue;
                };
                if slot.in_main {
                    continue;
                }
                if self.pins.contains_key(&b) {
                    self.small.push_back(b);
                    passed += 1;
                    small_passed += 1;
                    continue;
                }
                passed = 0;
                small_passed = 0;
                if slot.freq > 0 {
                    slot.freq = 0;
                    slot.in_main = true;
                    self.main.push_back(b);
                } else {
                    self.blocks.remove(&b);
                    evicted += 1;
                }
            } else {
                let Some(b) = self.main.pop_front() else {
                    break;
                };
                let Some(slot) = self.blocks.get_mut(&b) else {
                    continue;
                };
                if self.pins.contains_key(&b) {
                    self.main.push_back(b);
                    passed += 1;
                    continue;
                }
                passed = 0;
                if slot.freq > 0 {
                    slot.freq -= 1;
                    self.main.push_back(b);
                } else {
                    self.blocks.remove(&b);
                    evicted += 1;
                }
            }
        }
        evicted
    }
}

struct Shared {
    state: Mutex<State>,
    cap: std::sync::atomic::AtomicUsize,
    ready: Condvar,
    counters: Counters,
    /// The `NCZBLOCK` blocks the workers decompressed, when there is more than one worker.
    ncz_blocks: Arc<SharedBlocks>,
}

impl Shared {
    fn insert(&self, block: u64, data: Result<Vec<u8>, String>) {
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        st.inflight.remove(&block);
        match data {
            Ok(d) => {
                // an earlier failure of this block (a readahead nobody waited for) is over: a later read must not report it
                st.failed.remove(&block);
                let existing_main = st.blocks.get(&block).map(|s| s.in_main).unwrap_or(false);
                st.blocks.insert(
                    block,
                    Slot {
                        data: Arc::new(d),
                        freq: 0,
                        in_main: existing_main,
                        collected: false,
                    },
                );
                if !existing_main {
                    st.small.push_back(block);
                }
                let cap = st.cap;
                st.evict_to(cap);
            }
            Err(e) => {
                st.failed.insert(block, e);
            }
        }
        drop(st);
        self.ready.notify_all();
    }
}

/// 8-slot concurrent sequential stream tracker so up to 8 parallel readers (audio, streaming,
/// shader/asset loads) trigger adaptive readahead independently without cancelling each other.
struct StreamTracker {
    slots: [(u64, u64, u32); 8], // (end_offset, recency_tick, streak)
    tick: u64,
}

impl StreamTracker {
    fn new() -> Self {
        StreamTracker {
            slots: [(u64::MAX, 0, 0); 8],
            tick: 0,
        }
    }

    fn advance(&mut self, off: u64, end: u64) -> u32 {
        self.tick += 1;
        let t = self.tick;
        if let Some(s) = self.slots.iter_mut().find(|s| s.0 == off) {
            s.0 = end;
            s.1 = t;
            s.2 = s.2.saturating_add(1);
            return s.2;
        }
        if let Some(victim) = self.slots.iter_mut().min_by_key(|s| s.1) {
            *victim = (end, t, 0);
        }
        0
    }
}

/// Blocks to ask for ahead of a reader whose stream has continued `streak` times (at least 1), with `base` the configured readahead: half of it at the first continuation, all of it at the
/// second, doubled from the third on, but never fewer than the configured value (a mount set up with a deep readahead keeps it: the doubling is capped at 8 blocks only for a small one).
pub fn readahead_for(streak: u32, base: u64) -> u64 {
    match streak {
        0 | 1 => (base / 2).max(1),
        2 => base,
        _ => (base * 2).min(base.max(8)),
    }
}

/// How long the ceiling of a memory warning holds against the adaptive cap.
pub const CACHE_CEILING_HOLD: std::time::Duration = std::time::Duration::from_secs(60);

/// Computes an adaptive DirectArchive block cache capacity from free device memory.
pub fn adaptive_cache_blocks(avail_bytes: u64, block_bytes: usize) -> usize {
    let b = block_bytes.max(4096) as u64;
    let target_bytes: u64 = if avail_bytes < 600 << 20 {
        8 << 20
    } else if avail_bytes < 1200 << 20 {
        16 << 20
    } else if avail_bytes < 2200 << 20 {
        32 << 20
    } else {
        64 << 20
    };
    (target_bytes / b).max(8) as usize
}

/// A mounted RomFS: thread-safe positioned reads of the programme's logical image.
pub struct DirectRomFs {
    identity: Identity,
    block: u64,
    readahead: u64,
    shared: Arc<Shared>,
    jobs: Mutex<Option<mpsc::Sender<u64>>>,
    workers: Mutex<Vec<JoinHandle<()>>>,
    streams: Mutex<StreamTracker>,
    worker_count: usize,
}

type Ready = mpsc::Sender<Result<Identity, Error>>;

/// One worker: opens the container(s), builds the stream, reports, then decodes blocks until the
/// job channel closes.  The `File`s and the stream live on this stack frame for the worker's life.
fn worker(
    spec: Spec,
    keys: Arc<Keys>,
    block: u64,
    allow_ncz_envelope: bool,
    jobs: Arc<Mutex<mpsc::Receiver<u64>>>,
    shared: Arc<Shared>,
    ready: Ready,
) {
    let opts = Options {
        allow_untested_ncz_envelope: allow_ncz_envelope,
        title: spec.title,
        ..Options::default()
    };
    let open = |p: &std::path::Path| {
        Opened::open(p, &keys, &opts).map_err(|e| Error::Open(format!("{}: {e}", p.display())))
    };
    let base = match open(&spec.container) {
        Ok(o) => o,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    // A SuperXCI names itself as its own update: one `Opened` serves both roles.
    let other = match &spec.update {
        Some(u) if u != &spec.container => match open(u) {
            Ok(o) => Some(o),
            Err(e) => {
                let _ = ready.send(Err(e));
                return;
            }
        },
        _ => None,
    };
    base.share_ncz_blocks(&shared.ncz_blocks, 0);
    if let Some(o) = &other {
        o.share_ncz_blocks(&shared.ncz_blocks, 1);
    }
    let stream: Result<LogicalRomFs<'_>, extract::Error> = match &spec.update {
        None if spec.aoc.is_some() => {
            extract::logical_aoc_romfs(&base, &keys, &opts, spec.aoc.unwrap_or_default())
        }
        None => extract::logical_romfs(&base, &keys, &opts),
        Some(_) => {
            extract::logical_merged_romfs(&base, other.as_ref().unwrap_or(&base), &keys, &opts)
        }
    };
    let stream = match stream {
        Ok(s) => s,
        Err(e) => {
            let _ = ready.send(Err(Error::Open(format!(
                "{}: {e}",
                spec.container.display()
            ))));
            return;
        }
    };
    let identity = Identity {
        source: stream.source().clone(),
        len: stream.len(),
    };
    if ready.send(Ok(identity)).is_err() {
        return;
    }
    drop(ready);
    let len = stream.len();
    loop {
        let job = {
            let rx = jobs.lock().unwrap_or_else(|p| p.into_inner());
            rx.recv()
        };
        let Ok(b) = job else { break };
        let r = match b.checked_mul(block) {
            None => Err(format!("débordement d'offset pour le bloc {b}")),
            Some(start) if start >= len => Err(format!(
                "bloc {b} (0x{start:x}) hors de l'image ({len} octets)"
            )),
            Some(start) => match usize::try_from(block.min(len - start)) {
                Err(_) => Err(format!("taille de bloc invalide pour le bloc {b}")),
                Ok(n) => {
                    let mut buf = Vec::new();
                    match buf.try_reserve_exact(n) {
                        Err(e) => Err(format!("allocation impossible ({n} octets): {e}")),
                        Ok(()) => {
                            buf.resize(n, 0);
                            stream
                                .read_at(start, &mut buf)
                                .map(|_| buf)
                                .map_err(|e| e.to_string())
                        }
                    }
                }
            },
        };
        shared.counters.decoded.fetch_add(1, Ordering::Relaxed);
        shared.insert(b, r);
    }
}

impl DirectRomFs {
    /// Opens `spec` with the default [`Config`].
    pub fn open(spec: &Spec, keys: Arc<Keys>) -> Result<DirectRomFs, Error> {
        DirectRomFs::open_with(spec, keys, Config::default(), None)
    }

    /// Opens `spec`; when `expect` is given, a container whose programme, update, title or image
    /// length differs is refused ([`Error::Identity`]) before any read.
    pub fn open_with(
        spec: &Spec,
        keys: Arc<Keys>,
        cfg: Config,
        expect: Option<&Identity>,
    ) -> Result<DirectRomFs, Error> {
        if !cfg.block.is_power_of_two() || cfg.block < 4096 {
            return Err(Error::Config(format!(
                "bloc de {} octets (puissance de deux >= 4096)",
                cfg.block
            )));
        }
        if cfg.cache_blocks < 4 {
            return Err(Error::Config(format!(
                "cache de {} blocs (au moins 4)",
                cfg.cache_blocks
            )));
        }
        let block = cfg.block as u64;
        let shared = Arc::new(Shared {
            state: Mutex::new(State::new(cfg.cache_blocks)),
            cap: std::sync::atomic::AtomicUsize::new(cfg.cache_blocks),
            ready: Condvar::new(),
            counters: Counters::default(),
            ncz_blocks: Arc::default(),
        });
        let (tx, rx) = mpsc::channel::<u64>();
        let rx = Arc::new(Mutex::new(rx));
        let mut handles = Vec::new();
        let spawn = |handles: &mut Vec<JoinHandle<()>>,
                     k: usize|
         -> Result<mpsc::Receiver<Result<Identity, Error>>, Error> {
            let (rtx, rrx) = mpsc::channel();
            let (spec, keys, rx, shared) = (spec.clone(), keys.clone(), rx.clone(), shared.clone());
            let allow_ncz_envelope = cfg.allow_untested_ncz_envelope;
            let h = std::thread::Builder::new()
                .name(format!("romfs-direct-{k}"))
                .spawn(move || worker(spec, keys, block, allow_ncz_envelope, rx, shared, rtx))
                .map_err(|e| Error::Worker(e.to_string()))?;
            handles.push(h);
            Ok(rrx)
        };
        let wait = |r: mpsc::Receiver<Result<Identity, Error>>| -> Result<Identity, Error> {
            r.recv().map_err(|_| {
                Error::Worker("le fil s'est arrêté avant d'ouvrir le conteneur".into())
            })?
        };
        // The first worker decides: identity, and whether the stream can take random reads at all.
        let first = spawn(&mut handles, 0)?;
        let identity = match wait(first) {
            Ok(i) => i,
            Err(e) => {
                drop(tx);
                for h in handles {
                    let _ = h.join();
                }
                return Err(e);
            }
        };
        let refuse = |e: Error, tx: mpsc::Sender<u64>, handles: Vec<JoinHandle<()>>| {
            drop(tx);
            for h in handles {
                let _ = h.join();
            }
            Err(e)
        };
        if let Some(want) = expect
            && want != &identity
        {
            return refuse(
                Error::Identity {
                    expected: want.to_string(),
                    found: identity.to_string(),
                },
                tx,
                handles,
            );
        }
        if identity.source.solid_ncz && !cfg.allow_solid_ncz {
            let n = identity
                .source
                .update
                .clone()
                .unwrap_or_else(|| identity.source.program.clone());
            return refuse(Error::SolidNcz(n), tx, handles);
        }
        let count = if identity.source.solid_ncz {
            1
        } else {
            cfg.workers.max(1)
        };
        // One worker has nobody to share with and keeps its private caches (a solid stream's case).
        // No job has been sent yet, so every decode sees this.
        if count > 1 {
            shared.ncz_blocks.set_readers(count);
        }
        let mut pending = Vec::new();
        for k in 1..count {
            match spawn(&mut handles, k) {
                Ok(r) => pending.push(r),
                Err(e) => return refuse(e, tx, handles),
            }
        }
        for r in pending {
            match wait(r) {
                Ok(i) if i == identity => {}
                Ok(i) => {
                    return refuse(
                        Error::Identity {
                            expected: identity.to_string(),
                            found: i.to_string(),
                        },
                        tx,
                        handles,
                    );
                }
                Err(e) => return refuse(e, tx, handles),
            }
        }
        Ok(DirectRomFs {
            identity,
            block,
            readahead: cfg.readahead as u64,
            shared,
            jobs: Mutex::new(Some(tx)),
            workers: Mutex::new(handles),
            streams: Mutex::new(StreamTracker::new()),
            worker_count: count,
        })
    }

    pub fn identity(&self) -> &Identity {
        &self.identity
    }

    /// The logical image's length.
    pub fn len(&self) -> u64 {
        self.identity.len
    }

    pub fn is_empty(&self) -> bool {
        self.identity.len == 0
    }

    pub fn workers(&self) -> usize {
        self.worker_count
    }

    pub fn stats(&self) -> Stats {
        let c = &self.shared.counters;
        Stats {
            reads: c.reads.load(Ordering::Relaxed),
            bytes: c.bytes.load(Ordering::Relaxed),
            hits: c.hits.load(Ordering::Relaxed),
            misses: c.misses.load(Ordering::Relaxed),
            decoded_blocks: c.decoded.load(Ordering::Relaxed),
            readahead_blocks: c.readahead.load(Ordering::Relaxed),
        }
    }

    /// The cache granularity in bytes ([`Config::block`]): what `set_cache_cap`'s blocks are made of.
    pub fn block_bytes(&self) -> u64 {
        self.block
    }

    /// Adjusts the maximum cached block count dynamically (for memory-pressure adaptation). A ceiling a [`trim_cache`](Self::trim_cache) set holds it: the cap goes no higher than that
    /// until the hold ([`CACHE_CEILING_HOLD`]) has passed.
    pub fn set_cache_cap(&self, blocks: usize) {
        self.set_cache_cap_at(blocks, std::time::Instant::now());
    }

    fn set_cache_cap_at(&self, blocks: usize, now: std::time::Instant) {
        let mut st = self.shared.state.lock().unwrap_or_else(|p| p.into_inner());
        if let Some((_, since)) = st.ceiling
            && now.saturating_duration_since(since) >= CACHE_CEILING_HOLD
        {
            st.ceiling = None;
        }
        let mut cap = blocks.max(4);
        if let Some((ceil, _)) = st.ceiling {
            cap = cap.min(ceil);
        }
        st.cap = cap;
        self.shared.cap.store(cap, Ordering::Relaxed);
        st.evict_to(cap);
    }

    /// The current maximum cached block count.
    pub fn cache_cap(&self) -> usize {
        self.shared.cap.load(Ordering::Relaxed)
    }

    /// Evicts cold blocks down to `target_blocks` immediately (e.g. on iOS memory warning) and
    /// clamps `cap` so the next reads do not immediately refill past it. The clamp is a ceiling that
    /// stays: the adaptive `set_cache_cap` that runs every few reads cannot undo it until the hold has passed.
    pub fn trim_cache(&self, target_blocks: usize) -> u64 {
        let mut st = self.shared.state.lock().unwrap_or_else(|p| p.into_inner());
        let cap = st.cap.min(target_blocks.max(4));
        st.cap = cap;
        st.ceiling = Some((cap, std::time::Instant::now()));
        self.shared.cap.store(cap, Ordering::Relaxed);
        let freed = st.evict_to(target_blocks);
        drop(st); // the workers' lock is not held while the other cache's is taken
        freed as u64 * self.block + self.shared.ncz_blocks.clear()
    }

    fn send(&self, block: u64) -> Result<(), Error> {
        let jobs = self.jobs.lock().unwrap_or_else(|p| p.into_inner());
        match jobs.as_ref() {
            Some(tx) => tx
                .send(block)
                .map_err(|_| Error::Worker("plus aucun fil de décodage".into())),
            None => Err(Error::Worker("montage fermé".into())),
        }
    }

    /// Fills `buf` with the image at `off`.  Returns the bytes read: `buf.len()`, fewer at the end
    /// of the image, 0 at or past it.  Safe to call from any number of threads at once.
    pub fn read_at(&self, off: u64, buf: &mut [u8]) -> Result<usize, Error> {
        let len = self.identity.len;
        if off >= len || buf.is_empty() {
            return Ok(0);
        }
        let n = (buf.len() as u64).min(len - off) as usize;
        let c = &self.shared.counters;
        c.reads.fetch_add(1, Ordering::Relaxed);
        // Large reads go a window at a time, so one read never needs more blocks than the cache holds.
        let cap = self.shared.cap.load(Ordering::Relaxed);
        let window = (cap / 4).max(1) as u64;
        let mut done = 0usize;
        while done < n {
            let at = off + done as u64;
            let first = at / self.block;
            let last = ((off + n as u64 - 1) / self.block).min(first.saturating_add(window - 1));
            if first == last {
                let mut st = self.shared.state.lock().unwrap_or_else(|p| p.into_inner());
                if let Some(slot) = st.blocks.get_mut(&first) {
                    if slot.collected {
                        slot.freq = slot.freq.saturating_add(1).min(3);
                    } else {
                        slot.collected = true;
                    }
                    c.hits.fetch_add(1, Ordering::Relaxed);
                    let data = Arc::clone(&slot.data);
                    drop(st);
                    let bstart = first.checked_mul(self.block).ok_or_else(|| {
                        Error::Read(format!("débordement d'offset pour le bloc {first}"))
                    })?;
                    let from = usize::try_from(at.saturating_sub(bstart)).unwrap_or(usize::MAX);
                    let avail = data.len().checked_sub(from).ok_or_else(|| {
                        Error::Read(format!(
                            "bloc {first} tronqué ({} octets, offset interne {from})",
                            data.len()
                        ))
                    })?;
                    let take = avail.min(n - done);
                    if take == 0 {
                        return Err(Error::Read(format!(
                            "bloc {first} vide à l'offset 0x{at:x}"
                        )));
                    }
                    buf[done..done + take].copy_from_slice(&data[from..from + take]);
                    done += take;
                    continue;
                }
            }
            let blocks = self.fetch(first, last)?;
            for (i, data) in blocks.iter().enumerate() {
                let b = first + i as u64;
                let bstart = b
                    .checked_mul(self.block)
                    .ok_or_else(|| Error::Read(format!("débordement d'offset pour le bloc {b}")))?;
                let from = usize::try_from(at.saturating_sub(bstart)).unwrap_or(usize::MAX);
                let avail = data.len().checked_sub(from).ok_or_else(|| {
                    Error::Read(format!(
                        "bloc {b} tronqué ({} octets, offset interne {from})",
                        data.len()
                    ))
                })?;
                let take = avail.min(n - done);
                if take == 0 {
                    return Err(Error::Read(format!("bloc {b} vide à l'offset 0x{at:x}")));
                }
                buf[done..done + take].copy_from_slice(&data[from..from + take]);
                done += take;
                if done == n {
                    break;
                }
            }
        }
        c.bytes.fetch_add(n as u64, Ordering::Relaxed);
        // A sequential reader: ask for what follows before it is needed, scaling with streak.
        let end = off + n as u64;
        let streak = self
            .streams
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .advance(off, end);
        if streak > 0 && self.readahead > 0 {
            let ra = readahead_for(streak, self.readahead);
            let next = end.div_ceil(self.block);
            let stop = len.div_ceil(self.block).min(next.saturating_add(ra));
            let mut st = self.shared.state.lock().unwrap_or_else(|p| p.into_inner());
            let mut asked = Vec::new();
            for b in next..stop {
                if !st.blocks.contains_key(&b) && !st.inflight.contains(&b) {
                    st.inflight.insert(b);
                    asked.push(b);
                }
            }
            drop(st);
            for b in asked {
                c.readahead.fetch_add(1, Ordering::Relaxed);
                if self.send(b).is_err() {
                    self.shared.insert(b, Err("montage fermé".into()));
                }
            }
        }
        Ok(n)
    }

    /// Blocks `first..=last`, decoded: cached ones at once, the others asked of the workers (at
    /// most once each, whoever asks) and waited for.
    fn fetch(&self, first: u64, last: u64) -> Result<Vec<Arc<Vec<u8>>>, Error> {
        let c = &self.shared.counters;
        let count = (last - first + 1) as usize;
        let mut got: Vec<Option<Arc<Vec<u8>>>> = vec![None; count];
        // blocks of this read that are pinned (missing when first looked for) and not taken yet
        let mut pinned = vec![false; count];
        let mut st = self.shared.state.lock().unwrap_or_else(|p| p.into_inner());
        let mut first_pass = true;
        loop {
            let mut ask = Vec::new();
            let mut missing = false;
            for (i, slot) in got.iter_mut().enumerate() {
                if slot.is_some() {
                    continue;
                }
                let b = first + i as u64;
                // a failure is this read's only when it waited for the block (pinned): one recorded before (a readahead nobody waited for) is dropped and the block asked again
                if let Some(e) = st.failed.remove(&b)
                    && pinned[i]
                {
                    for (j, p) in pinned.iter().enumerate() {
                        if *p {
                            st.unpin(first + j as u64);
                        }
                    }
                    return Err(Error::Read(format!(
                        "bloc {b} (0x{:x}): {e}",
                        b.saturating_mul(self.block)
                    )));
                }
                if let Some(s) = st.blocks.get_mut(&b) {
                    // the first collection of a block is not a hit (a scan collects every block once); a second one is
                    if s.collected {
                        s.freq = s.freq.saturating_add(1).min(3);
                    } else {
                        s.collected = true;
                    }
                    *slot = Some(s.data.clone());
                    if first_pass {
                        c.hits.fetch_add(1, Ordering::Relaxed);
                    }
                    if pinned[i] {
                        pinned[i] = false;
                        st.unpin(b);
                    }
                    continue;
                }
                missing = true;
                if !pinned[i] {
                    pinned[i] = true;
                    st.pin(b);
                }
                if first_pass {
                    c.misses.fetch_add(1, Ordering::Relaxed);
                }
                // Not cached and nobody decoding it (or it was evicted before this reader took it).
                if st.inflight.insert(b) {
                    ask.push(b);
                }
            }
            first_pass = false;
            if !missing {
                break;
            }
            if !ask.is_empty() {
                drop(st);
                for b in ask {
                    if let Err(e) = self.send(b) {
                        self.shared.insert(b, Err(e.to_string()));
                    }
                }
                st = self.shared.state.lock().unwrap_or_else(|p| p.into_inner());
                continue;
            }
            st = self
                .shared
                .ready
                .wait(st)
                .unwrap_or_else(|p| p.into_inner());
        }
        // the pins held the cache over its limit when the blocks were taken: back to it now
        let cap = st.cap;
        if st.blocks.len() > cap {
            st.evict_to(cap);
        }
        drop(st);
        Ok(got
            .into_iter()
            .map(|g| g.expect("every block fetched"))
            .collect())
    }
}

impl Drop for DirectRomFs {
    fn drop(&mut self) {
        // Closing the job channel ends every worker's loop; their files close with their stacks.
        self.jobs.lock().unwrap_or_else(|p| p.into_inner()).take();
        let handles = std::mem::take(&mut *self.workers.lock().unwrap_or_else(|p| p.into_inner()));
        for h in handles {
            let _ = h.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testgen as g;
    use std::fs;
    use std::path::Path;

    fn tmpdir(tag: &str) -> PathBuf {
        let n = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let d =
            std::env::temp_dir().join(format!("hc-vfs-direct-{}-{tag}-{n}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn keys() -> Arc<Keys> {
        Arc::new(g::keys())
    }

    fn small() -> Config {
        Config {
            workers: 3,
            block: 4096,
            cache_blocks: 8,
            readahead: 2,
            allow_solid_ncz: false,
            allow_untested_ncz_envelope: false,
        }
    }

    /// Every byte the mount serves equals the extracted `RomFS.img`, read whole, piecewise across
    /// block edges, and at random offsets from several threads at once.
    fn check_against_extraction(spec: &Spec, extracted: &Path, cfg: Config) -> DirectRomFs {
        let want = fs::read(extracted).unwrap();
        let m = DirectRomFs::open_with(spec, keys(), cfg, None).unwrap();
        assert_eq!(m.len(), want.len() as u64);
        let mut all = vec![0u8; want.len() + 100];
        assert_eq!(
            m.read_at(0, &mut all).unwrap(),
            want.len(),
            "short at the end only"
        );
        assert!(all[..want.len()] == want[..], "whole image");
        // odd sizes across block edges, sequential (exercises the readahead)
        let mut at = 0u64;
        let mut step = 1usize;
        while at < want.len() as u64 {
            let mut b = vec![0u8; step];
            let got = m.read_at(at, &mut b).unwrap();
            assert_eq!(
                &b[..got],
                &want[at as usize..at as usize + got],
                "at 0x{at:x}+{step}"
            );
            at += got as u64;
            step = step * 7 % 9001 + 1;
        }
        assert_eq!(m.read_at(want.len() as u64, &mut [0u8; 4]).unwrap(), 0);
        // random reads from four threads
        std::thread::scope(|s| {
            for t in 0..4u64 {
                let (m, want) = (&m, &want);
                s.spawn(move || {
                    let mut x = 0x1234_5678u64 + t;
                    for _ in 0..300 {
                        x ^= x << 13;
                        x ^= x >> 7;
                        x ^= x << 17;
                        let off = x % want.len() as u64;
                        let len = (x >> 40) as usize % 20_000 + 1;
                        let mut b = vec![0u8; len];
                        let got = m.read_at(off, &mut b).unwrap();
                        assert_eq!(&b[..got], &want[off as usize..off as usize + got]);
                    }
                });
            }
        });
        let st = m.stats();
        assert!(
            st.hits > 0 && st.misses > 0 && st.decoded_blocks > 0,
            "{st:?}"
        );
        m
    }

    fn extract_romfs(container: &Path, update: Option<&Path>, dir: &Path) -> PathBuf {
        let out = dir.join(format!("ex-{}", update.is_some()));
        match update {
            None => extract::extract_to(container, &g::keys(), &out).unwrap(),
            Some(u) => extract::extract_with_update(container, u, &g::keys(), &out).unwrap(),
        };
        out.join(extract::ROMFS_IMG)
    }

    #[test]
    fn a_plain_ctr_nsp_reads_like_its_extraction() {
        let dir = tmpdir("plain");
        let (files, empty) = g::sample_files();
        let image = g::romfs(&files, &empty);
        let nsp = dir.join("game.nsp");
        fs::write(
            &nsp,
            g::pfs0(&[
                ("prog.nca", g::program_nca(g::exefs(b"MAIN"), &image)),
                ("ctrl.nca", g::control_nca(b"NACP")),
            ]),
        )
        .unwrap();
        let spec = Spec {
            container: nsp.clone(),
            update: None,
            aoc: None,
            title: None,
        };
        let extracted = extract_romfs(&nsp, None, &dir);
        assert_eq!(fs::read(&extracted).unwrap(), image);
        let m = check_against_extraction(&spec, &extracted, small());
        assert_eq!(m.identity().source.program, "prog.nca");
        assert_eq!(m.identity().source.title_id, g::TITLE);
        assert!(!m.identity().source.compressed);
        assert_eq!(m.workers(), 3);
        drop(m);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn an_lz4_compressed_romfs_reads_like_its_extraction() {
        let dir = tmpdir("lz4");
        let (files, empty) = g::sample_files();
        let image = g::romfs(&files, &empty);
        let nsp = dir.join("game.nsp");
        fs::write(
            &nsp,
            g::pfs0(&[(
                "prog.nca",
                g::compressed_program_nca(g::exefs(b"MAIN"), &image, 0x1000),
            )]),
        )
        .unwrap();
        let spec = Spec {
            container: nsp.clone(),
            update: None,
            aoc: None,
            title: None,
        };
        let extracted = extract_romfs(&nsp, None, &dir);
        assert_eq!(
            fs::read(&extracted).unwrap(),
            image,
            "the extraction decodes the fixture"
        );
        let m = check_against_extraction(&spec, &extracted, small());
        assert!(m.identity().source.compressed);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_base_plus_update_merge_reads_like_its_extraction_in_one_or_two_containers() {
        let dir = tmpdir("merge");
        let (files, empty) = g::sample_files();
        let (base, update, image) = g::merged_pair(&files, &empty);
        // a SuperXCI: both in the secure partition of one card
        let xci = dir.join("super.xci");
        fs::write(
            &xci,
            g::xci(&[("base.nca", base.clone()), ("update.nca", update.clone())]),
        )
        .unwrap();
        let spec = Spec {
            container: xci.clone(),
            update: Some(xci.clone()),
            aoc: None,
            title: None,
        };
        let extracted = extract_romfs(&xci, Some(&xci), &dir);
        assert_eq!(fs::read(&extracted).unwrap(), image);
        let m = check_against_extraction(&spec, &extracted, small());
        assert_eq!(m.identity().source.program, "base.nca");
        assert_eq!(m.identity().source.update.as_deref(), Some("update.nca"));
        drop(m);
        // the base alone, in its own container, still presents the v0 image
        let b = dir.join("base.nsp");
        let u = dir.join("update.nsp");
        fs::write(&b, g::pfs0(&[("base.nca", base)])).unwrap();
        fs::write(&u, g::pfs0(&[("update.nca", update)])).unwrap();
        let alone = DirectRomFs::open_with(
            &Spec {
                container: b.clone(),
                update: None,
                aoc: None,
                title: None,
            },
            keys(),
            small(),
            None,
        )
        .unwrap();
        let mut head = [0u8; 8];
        alone.read_at(0x200, &mut head).unwrap();
        assert_eq!(&head, b"OLD-DATA");
        let both = DirectRomFs::open_with(
            &Spec {
                container: b,
                update: Some(u),
                aoc: None,
                title: None,
            },
            keys(),
            small(),
            None,
        )
        .unwrap();
        both.read_at(0x200, &mut head).unwrap();
        assert_eq!(&head, b"V22-DATA");
        let mut whole = vec![0u8; image.len()];
        both.read_at(0, &mut whole).unwrap();
        assert_eq!(whole, image);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_container_that_changed_is_refused_by_identity() {
        let dir = tmpdir("ident");
        let (files, empty) = g::sample_files();
        let image = g::romfs(&files, &empty);
        let nsp = dir.join("game.nsp");
        fs::write(
            &nsp,
            g::pfs0(&[("prog.nca", g::program_nca(g::exefs(b"MAIN"), &image))]),
        )
        .unwrap();
        let spec = Spec {
            container: nsp.clone(),
            update: None,
            aoc: None,
            title: None,
        };
        let m = DirectRomFs::open_with(&spec, keys(), small(), None).unwrap();
        let mut want = m.identity().clone();
        drop(m);
        assert!(DirectRomFs::open_with(&spec, keys(), small(), Some(&want)).is_ok());
        want.len += 1;
        let err = DirectRomFs::open_with(&spec, keys(), small(), Some(&want))
            .err()
            .unwrap();
        assert!(matches!(err, Error::Identity { .. }), "{err}");
        // and a missing container is an open error naming it
        let err = DirectRomFs::open_with(
            &Spec {
                container: dir.join("nope.nsp"),
                update: None,
                aoc: None,
                title: None,
            },
            keys(),
            small(),
            None,
        )
        .err()
        .unwrap();
        assert!(
            matches!(err, Error::Open(_)) && err.to_string().contains("nope.nsp"),
            "{err}"
        );
        fs::remove_dir_all(&dir).ok();
    }

    /// A `.nsz` whose `.ncz` is in `NCZBLOCK` blocks mounts like any container, no opt-in (proven
    /// on a real `nsz -C -B` file); the same entry inside an `.xcz` is refused by name unless the
    /// caller allows the untested envelope; a solid one is refused unless the caller allows it, and
    /// then gets exactly one worker.
    #[test]
    fn an_nsz_mounts_in_block_mode_and_a_solid_one_is_refused() {
        let dir = tmpdir("nsz");
        let (files, empty) = g::sample_files();
        let image = g::romfs(&files, &empty);
        let nca = g::program_nca_for_ncz(g::exefs(b"MAIN"), &image);
        let blocks = dir.join("blocks.nsz");
        fs::write(&blocks, g::pfs0(&[("prog.ncz", g::ncz(&nca, Some(14)))])).unwrap();
        // NCZBLOCK in a PFS0 is proven on a real file: extracted and mounted with no opt-in, identical.
        let spec = Spec {
            container: blocks.clone(),
            update: None,
            aoc: None,
            title: None,
        };
        let out = dir.join("ex-blocks");
        extract::extract_to_with(&blocks, &g::keys(), &out, &Options::default()).unwrap();
        let extracted = out.join(extract::ROMFS_IMG);
        assert_eq!(fs::read(&extracted).unwrap(), image);
        let m = check_against_extraction(&spec, &extracted, small());
        assert!(!m.identity().source.solid_ncz);
        assert_eq!(m.workers(), 3);
        drop(m);

        // The same entry in an `.xcz` (XCI/HFS0): the envelope is untested, so refused by name by
        // default, and mounted identically once both readers are told to.
        let xcz = dir.join("blocks.xcz");
        fs::write(&xcz, g::xci(&[("prog.ncz", g::ncz(&nca, Some(14)))])).unwrap();
        let xspec = Spec {
            container: xcz.clone(),
            update: None,
            aoc: None,
            title: None,
        };
        let err = DirectRomFs::open_with(&xspec, keys(), small(), None)
            .err()
            .unwrap();
        assert!(
            err.to_string().contains("NCZBLOCK") && err.to_string().contains("XCI/HFS0"),
            "{err}"
        );
        let xout = dir.join("ex-xcz");
        extract::extract_to_with(
            &xcz,
            &g::keys(),
            &xout,
            &Options::default().allowing_untested_ncz_envelope(),
        )
        .unwrap();
        assert_eq!(fs::read(xout.join(extract::ROMFS_IMG)).unwrap(), image);
        let cfg = Config {
            allow_untested_ncz_envelope: true,
            ..small()
        };
        drop(check_against_extraction(
            &xspec,
            &xout.join(extract::ROMFS_IMG),
            cfg,
        ));

        let solid = dir.join("solid.nsz");
        fs::write(&solid, g::pfs0(&[("prog.ncz", g::ncz(&nca, None))])).unwrap();
        let spec = Spec {
            container: solid,
            update: None,
            aoc: None,
            title: None,
        };
        let err = DirectRomFs::open_with(&spec, keys(), small(), None)
            .err()
            .unwrap();
        assert!(
            matches!(err, Error::SolidNcz(_)) && err.to_string().contains("prog.ncz"),
            "{err}"
        );
        let cfg = Config {
            allow_solid_ncz: true,
            ..small()
        };
        let m = DirectRomFs::open_with(&spec, keys(), cfg, None).unwrap();
        assert_eq!(m.workers(), 1, "one stream state: one worker");
        let mut whole = vec![0u8; image.len()];
        m.read_at(0, &mut whole).unwrap();
        assert_eq!(whole, image);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_bad_configuration_is_refused() {
        let spec = Spec {
            container: PathBuf::from("/nonexistent"),
            update: None,
            aoc: None,
            title: None,
        };
        let cfg = Config {
            block: 3000,
            ..Config::default()
        };
        assert!(matches!(
            DirectRomFs::open_with(&spec, keys(), cfg, None),
            Err(Error::Config(_))
        ));
        let cfg = Config {
            cache_blocks: 1,
            ..Config::default()
        };
        assert!(matches!(
            DirectRomFs::open_with(&spec, keys(), cfg, None),
            Err(Error::Config(_))
        ));
    }

    /// A one-entry cache cannot be configured, but a 4-entry one with reads spanning many blocks
    /// and readahead racing them must still return the right bytes (eviction before pickup).
    #[test]
    fn a_tiny_cache_under_contention_still_serves_the_right_bytes() {
        let dir = tmpdir("tiny");
        let (files, empty) = g::sample_files();
        let image = g::romfs(&files, &empty);
        let nsp = dir.join("game.nsp");
        fs::write(
            &nsp,
            g::pfs0(&[(
                "prog.nca",
                g::compressed_program_nca(g::exefs(b"MAIN"), &image, 0x1000),
            )]),
        )
        .unwrap();
        let cfg = Config {
            workers: 4,
            block: 4096,
            cache_blocks: 4,
            readahead: 3,
            allow_solid_ncz: false,
            allow_untested_ncz_envelope: false,
        };
        let m = DirectRomFs::open_with(
            &Spec {
                container: nsp,
                update: None,
                aoc: None,
                title: None,
            },
            keys(),
            cfg,
            None,
        )
        .unwrap();
        std::thread::scope(|s| {
            for t in 0..6usize {
                let (m, image) = (&m, &image);
                s.spawn(move || {
                    let mut at = (t * 50_000) % image.len();
                    for _ in 0..40 {
                        let len = 30_000.min(image.len() - at);
                        let mut b = vec![0u8; len];
                        assert_eq!(m.read_at(at as u64, &mut b).unwrap(), len);
                        assert!(b[..] == image[at..at + len]);
                        at = (at + len) % image.len();
                    }
                });
            }
        });
        fs::remove_dir_all(&dir).ok();
    }

    /// A block whose readahead failed while nobody waited for it is read again, not reported as a failure of a later read (one block or several);
    /// and a block decoded since is not one that failed.
    #[test]
    fn a_failure_nobody_waited_for_does_not_fail_a_later_read() {
        let dir = tmpdir("stale-fail");
        let (files, empty) = g::sample_files();
        let image = g::romfs(&files, &empty);
        let nsp = dir.join("game.nsp");
        fs::write(
            &nsp,
            g::pfs0(&[("prog.nca", g::program_nca(g::exefs(b"MAIN"), &image))]),
        )
        .unwrap();
        let spec = Spec {
            container: nsp,
            update: None,
            aoc: None,
            title: None,
        };
        let m = DirectRomFs::open_with(&spec, keys(), small(), None).unwrap();
        m.shared.insert(1, Err("EIO".into()));
        let mut b = vec![0u8; 3 * 4096];
        assert_eq!(m.read_at(0, &mut b).unwrap(), b.len());
        assert!(b[..] == image[..b.len()]);
        m.shared.insert(5, Err("EIO".into()));
        m.shared.insert(5, Ok(image[5 * 4096..6 * 4096].to_vec()));
        assert!(m.shared.state.lock().unwrap().failed.is_empty());
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn multi_stream_readahead_and_trim_cache() {
        let mut tracker = StreamTracker::new();
        assert_eq!(tracker.advance(0, 4096), 0);
        assert_eq!(tracker.advance(100_000, 104_096), 0);
        // Both streams continue independently without clobbering each other.
        assert!(tracker.advance(4096, 8192) > 0);
        assert!(tracker.advance(104_096, 108_192) > 0);

        let dir = std::env::temp_dir().join(format!("direct-v2-trim-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let nsp = dir.join("g.nsp");
        let big = vec![0xABu8; 64 * 1024];
        let prog = g::program_nca(g::exefs(b"M"), &g::romfs(&[("big.bin", big)], &[]));
        fs::write(
            &nsp,
            g::pfs0(&[("00000000000000000000000000000000.nca", prog)]),
        )
        .unwrap();
        let m = DirectRomFs::open_with(
            &Spec {
                container: nsp,
                update: None,
                aoc: None,
                title: None,
            },
            keys(),
            Config {
                workers: 2,
                block: 4096,
                cache_blocks: 16,
                readahead: 2,
                ..Config::default()
            },
            None,
        )
        .unwrap();
        let mut buf = vec![0u8; 32 * 1024];
        assert_eq!(m.read_at(0, &mut buf).unwrap(), buf.len());
        m.set_cache_cap(8);
        let freed = m.trim_cache(2);
        assert!(freed >= 4096);
        // the clamp sticks: the adaptive cap that follows (every 256 reads in the app) cannot undo it ...
        assert_eq!(m.cache_cap(), 4);
        m.set_cache_cap(256);
        assert_eq!(
            m.cache_cap(),
            4,
            "a lowered ceiling holds against the adaptive cap"
        );
        m.set_cache_cap(2);
        assert_eq!(m.cache_cap(), 4, "and the floor is 4");
        // ... until the hold has passed
        let later = std::time::Instant::now() + CACHE_CEILING_HOLD;
        m.set_cache_cap_at(256, later);
        assert_eq!(m.cache_cap(), 256);
        fs::remove_dir_all(&dir).ok();
    }

    /// A mount of a 1 MiB file (`big.bin`, patterned) in a plain NSP, with the given cache.
    fn big_mount(tag: &str, cfg: Config) -> (DirectRomFs, Vec<u8>, PathBuf) {
        let dir = tmpdir(tag);
        let big = g::pattern(7, 1 << 20);
        let image = g::romfs(&[("big.bin", big)], &[]);
        let nsp = dir.join("g.nsp");
        fs::write(
            &nsp,
            g::pfs0(&[("prog.nca", g::program_nca(g::exefs(b"M"), &image))]),
        )
        .unwrap();
        let m = DirectRomFs::open_with(
            &Spec {
                container: nsp,
                update: None,
                aoc: None,
                title: None,
            },
            keys(),
            cfg,
            None,
        )
        .unwrap();
        (m, image, dir)
    }

    /// A `.nsz` in `NCZBLOCK` blocks of 64 KiB, its big file compressible so that blocks are real
    /// zstd frames; `damage` makes that block of the stream one that does not decode.
    fn block_nsz(tag: &str, damage: Option<usize>) -> (Spec, Vec<u8>, PathBuf) {
        let dir = tmpdir(tag);
        let data: Vec<u8> = g::pattern(9, 3 << 20).iter().map(|b| b & 15).collect();
        let image = g::romfs(&[("big.bin", data)], &[]);
        let nca = g::program_nca_for_ncz(g::exefs(b"MAIN"), &image);
        let mut ncz = g::ncz(&nca, Some(16));
        if let Some(k) = damage {
            let at = ncz.windows(8).position(|w| w == b"NCZBLOCK").unwrap();
            let n = u32::from_le_bytes(ncz[at + 12..at + 16].try_into().unwrap()) as usize;
            let size = |i: usize| {
                let p = at + 24 + 4 * i;
                u32::from_le_bytes(ncz[p..p + 4].try_into().unwrap()) as usize
            };
            assert!(size(k) < 1 << 16, "a compressed block");
            let data_at = at + 24 + 4 * n + (0..k).map(size).sum::<usize>();
            ncz[data_at..data_at + 4].fill(0); // the frame's magic
        }
        let nsz = dir.join("g.nsz");
        fs::write(&nsz, g::pfs0(&[("prog.ncz", ncz)])).unwrap();
        let spec = Spec {
            container: nsz,
            update: None,
            aoc: None,
            title: None,
        };
        (spec, image, dir)
    }

    fn four_workers() -> Config {
        Config {
            workers: 4,
            block: 16 << 10,
            cache_blocks: 32,
            readahead: 4,
            ..Config::default()
        }
    }

    /// Four jobs under one `NCZBLOCK` block go to four workers: the block is inflated once, and the
    /// bytes are the image's, read in order, at random from several threads, and when the mount is
    /// dropped with blocks still asked ahead.
    #[test]
    fn the_workers_of_a_mount_inflate_an_ncz_block_once() {
        let (spec, image, dir) = block_nsz("once", None);
        let m = DirectRomFs::open_with(&spec, keys(), four_workers(), None).unwrap();
        let mut buf = vec![0u8; 16 << 10];
        let mut at = 0usize;
        while at < image.len() {
            let n = m.read_at(at as u64, &mut buf).unwrap();
            assert_eq!(&buf[..n], &image[at..at + n]);
            at += n;
        }
        let inflated = m.shared.ncz_blocks.inflated.load(Ordering::Relaxed);
        let blocks = (image.len() as u64).div_ceil(1 << 16) + 2;
        assert!(
            inflated > 0 && inflated <= blocks,
            "{inflated} inflated for {blocks} blocks"
        );
        drop(m);

        let want = dir.join("image.img");
        fs::write(&want, &image).unwrap();
        drop(check_against_extraction(&spec, &want, four_workers()));

        let m = DirectRomFs::open_with(&spec, keys(), four_workers(), None).unwrap();
        for i in 0..4u64 {
            m.read_at(i * 4096, &mut buf[..4096]).unwrap();
        }
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            drop(m);
            tx.send(()).unwrap();
        });
        rx.recv_timeout(std::time::Duration::from_secs(60))
            .expect("the drop joins every worker");
        fs::remove_dir_all(&dir).ok();
    }

    /// A memory warning lets go of the decompressed `NCZBLOCK` blocks too, and counts them; the reads that follow inflate them again and give the same bytes, also
    /// while other threads are reading.
    #[test]
    fn a_trim_lets_go_of_the_shared_ncz_blocks_under_readers() {
        let (spec, image, dir) = block_nsz("trim", None);
        let m = Arc::new(DirectRomFs::open_with(&spec, keys(), four_workers(), None).unwrap());
        let image = Arc::new(image);
        let read = |at: usize| {
            let mut b = vec![0u8; 16 << 10];
            let n = m.read_at(at as u64, &mut b).unwrap();
            assert!(b[..n] == image[at..at + n], "{at}");
        };
        let inflated = || m.shared.ncz_blocks.inflated.load(Ordering::Relaxed);
        for at in (0..image.len()).step_by(16 << 10) {
            read(at);
        }
        // more than the mount's own cache holds (32 blocks of 16 KiB): the blocks of 64 KiB are counted
        let freed = m.trim_cache(0);
        assert!(freed > 32 * (16 << 10), "{freed}");
        assert_eq!(m.trim_cache(0), 0, "nothing is left to give back");
        let before = inflated();
        read(image.len() - (16 << 10));
        assert!(inflated() > before, "the block was still held");

        let (tx, rx) = mpsc::channel();
        for t in 0..4usize {
            let (m, image, tx) = (m.clone(), image.clone(), tx.clone());
            std::thread::spawn(move || {
                let mut b = vec![0u8; 16 << 10];
                let reads = image.len().div_ceil(b.len());
                for i in 0..4 * reads {
                    let at = ((i + t * 7) % reads) * b.len();
                    let n = m.read_at(at as u64, &mut b).unwrap();
                    assert!(b[..n] == image[at..at + n], "{at}");
                }
                tx.send(()).unwrap();
            });
        }
        drop(tx);
        let mut done = 0;
        while done < 4 {
            m.trim_cache(0);
            match rx.recv_timeout(std::time::Duration::from_millis(1)) {
                Ok(()) => done += 1,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(e) => panic!("a reader failed: {e}"),
            }
        }
        fs::remove_dir_all(&dir).ok();
    }

    /// One block that does not decode: every reader that asks for it gets an error (none is left
    /// waiting for the worker that failed), and the blocks around it still read.
    #[test]
    fn a_damaged_ncz_block_fails_every_reader_of_it_and_no_other() {
        let (spec, image, dir) = block_nsz("damaged", Some(20));
        let m = Arc::new(DirectRomFs::open_with(&spec, keys(), four_workers(), None).unwrap());
        let image = Arc::new(image);
        let (tx, rx) = mpsc::channel();
        let reads = image.len().div_ceil(16 << 10) as u64;
        for t in 0..8u64 {
            let (m, image, tx) = (m.clone(), image.clone(), tx.clone());
            std::thread::spawn(move || {
                let (mut good, mut bad) = (0u64, 0u64);
                let mut b = vec![0u8; 16 << 10];
                // the stream's block 20 holds bytes of the image around 20 * 64 KiB
                for i in 0..reads {
                    let at = ((i + t * 3) % reads) * (16 << 10);
                    match m.read_at(at, &mut b) {
                        Ok(n) => {
                            assert!(b[..n] == image[at as usize..at as usize + n]);
                            good += 1;
                        }
                        Err(e) => {
                            assert!(e.to_string().contains("zstd"), "{e}");
                            bad += 1;
                        }
                    }
                }
                tx.send((good, bad)).unwrap();
            });
        }
        drop(tx);
        for _ in 0..8 {
            let (good, bad) = rx
                .recv_timeout(std::time::Duration::from_secs(60))
                .expect("no reader is left waiting");
            assert!(
                (1..=8).contains(&bad) && good == reads - bad,
                "{good} {bad}"
            );
        }
        drop(m);
        fs::remove_dir_all(&dir).ok();
    }

    fn slot(freq: u8) -> Slot {
        Slot {
            data: Arc::new(vec![0u8; 8]),
            freq,
            in_main: false,
            collected: true,
        }
    }

    /// A block a reader waits for is never evicted, even when it is the oldest and the cache is over its limit; once released it goes like any other.
    #[test]
    fn a_pinned_block_is_not_evicted() {
        let mut st = State::new(4);
        for b in 0..8u64 {
            st.blocks.insert(b, slot(0));
            st.small.push_back(b);
        }
        st.pin(0);
        st.pin(1);
        st.pin(1);
        st.evict_to(4);
        assert!(st.blocks.contains_key(&0) && st.blocks.contains_key(&1));
        assert_eq!(st.blocks.len(), 4, "the others made way");
        // everything left pinned: the cache stays over its limit instead of looping
        for b in 0..8u64 {
            st.pin(b);
        }
        assert_eq!(st.evict_to(1), 0);
        for b in 0..8u64 {
            st.unpin(b);
        }
        st.unpin(1);
        st.unpin(1);
        st.unpin(0);
        assert!(st.pins.is_empty() || st.pins.values().all(|n| *n > 0));
        st.evict_to(1);
        assert!(st.blocks.len() <= 1, "{}", st.blocks.len());
    }

    /// An over-full `small` whose blocks are all pinned does not hold eviction to it: the unpinned `main` blocks make way, so the cache gets back to its limit (only the small branch
    /// used to run, passing the pinned blocks until it gave up).
    #[test]
    fn an_all_pinned_small_queue_evicts_from_main() {
        let mut st = State::new(4);
        for b in 0..4u64 {
            st.blocks.insert(b, slot(0));
            st.small.push_back(b);
            st.pin(b);
        }
        for b in 10..14u64 {
            let mut s = slot(0);
            s.in_main = true;
            st.blocks.insert(b, s);
            st.main.push_back(b);
        }
        assert_eq!(st.evict_to(4), 4);
        assert_eq!(st.blocks.len(), 4);
        assert!(
            (0..4u64).all(|b| st.blocks.contains_key(&b)),
            "the pinned blocks stay"
        );
    }

    /// The first collection of a block is not a hit: a long scan cannot push a hot set out of the cache (it used to promote every scanned block to the main queue).
    #[test]
    fn a_scan_does_not_evict_the_hot_blocks() {
        let cfg = Config {
            workers: 2,
            block: 4096,
            cache_blocks: 16,
            readahead: 0,
            ..Config::default()
        };
        let (m, image, dir) = big_mount("scan", cfg);
        let nblocks = image.len().div_ceil(4096) as u64;
        let mut buf = vec![0u8; 4096];
        let read = |b: u64, buf: &mut [u8]| {
            let n = m.read_at(b * 4096, buf).unwrap();
            assert_eq!(
                &buf[..n],
                &image[(b * 4096) as usize..(b * 4096) as usize + n]
            );
        };
        // a hot set of 6 blocks, read three times
        for _ in 0..3 {
            for b in 0..6u64 {
                read(b, &mut buf);
            }
        }
        // one scan of everything else
        for b in 6..nblocks {
            read(b, &mut buf);
        }
        let decoded = m.stats().decoded_blocks;
        for b in 0..6u64 {
            read(b, &mut buf);
        }
        assert_eq!(
            m.stats().decoded_blocks,
            decoded,
            "the hot blocks survived the scan"
        );
        drop(m);
        fs::remove_dir_all(&dir).ok();
    }

    /// Concurrent readers of disjoint ranges on a small cache: each block is decoded once. A block decoded for a reader used to be evicted by another reader's blocks before it was taken,
    /// and decoded again (a livelock with small caches and many readers).
    #[test]
    fn concurrent_readers_on_a_small_cache_do_not_decode_a_block_twice() {
        for cache_blocks in [4usize, 8] {
            let cfg = Config {
                workers: 4,
                block: 4096,
                cache_blocks,
                readahead: 0,
                ..Config::default()
            };
            let (m, image, dir) = big_mount("conc", cfg);
            let m = Arc::new(m);
            let image = Arc::new(image);
            let nblocks = image.len().div_ceil(4096);
            let readers = 8usize;
            let per = nblocks.div_ceil(readers);
            let (tx, rx) = mpsc::channel();
            for t in 0..readers {
                let (m, image, tx) = (m.clone(), image.clone(), tx.clone());
                std::thread::spawn(move || {
                    let from = t * per * 4096;
                    if from < image.len() {
                        let to = ((t + 1) * per * 4096).min(image.len());
                        let mut b = vec![0u8; to - from];
                        let n = m.read_at(from as u64, &mut b).unwrap();
                        assert_eq!(n, to - from);
                        assert!(b[..] == image[from..to]);
                    }
                    tx.send(()).unwrap();
                });
            }
            drop(tx);
            for _ in 0..readers {
                rx.recv_timeout(std::time::Duration::from_secs(120))
                    .expect("the readers finish (no re-decode livelock)");
            }
            let st = m.stats();
            assert_eq!(
                st.decoded_blocks, nblocks as u64,
                "cache of {cache_blocks}: every block decoded once, not again after an eviction ({st:?})"
            );
            drop(m);
            fs::remove_dir_all(&dir).ok();
        }
    }

    #[test]
    fn readahead_grows_with_the_streak_and_never_drops_below_the_configured_depth() {
        // the default depth of 4: 2, 4, then 8
        assert_eq!(
            [1, 2, 3, 9].map(|s| readahead_for(s, 4)),
            [2, 4, 8, 8],
            "a stream's readahead grows"
        );
        // a deep mount keeps its depth (it was cut to 8 blocks)
        assert_eq!(readahead_for(5, 16), 16);
        assert_eq!(readahead_for(2, 16), 16);
        assert_eq!(readahead_for(1, 16), 8);
        // a shallow one is never zero
        assert_eq!(readahead_for(1, 1), 1);
        assert_eq!(readahead_for(3, 1), 2);
    }

    #[test]
    fn stream_tracker_tracks_eight_concurrent_streams_and_adaptive_cap() {
        let mut st = StreamTracker::new();
        for s in 0..8u64 {
            let base = s * 1000;
            assert_eq!(st.advance(base, base + 100), 0);
        }
        for s in 0..8u64 {
            let base = s * 1000;
            assert_eq!(st.advance(base + 100, base + 200), 1);
            assert_eq!(st.advance(base + 200, base + 300), 2);
            assert_eq!(st.advance(base + 300, base + 400), 3);
        }
        assert_eq!(adaptive_cache_blocks(400 << 20, 256 << 10), 32);
        assert_eq!(adaptive_cache_blocks(900 << 20, 256 << 10), 64);
        assert_eq!(adaptive_cache_blocks(1600 << 20, 256 << 10), 128);
        assert_eq!(adaptive_cache_blocks(3000 << 20, 256 << 10), 256);
    }
}
