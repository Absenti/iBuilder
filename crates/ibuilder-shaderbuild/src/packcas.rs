//! Single-file append-only zstd-packed shader translation cache (`DMSBCASP1`).
//!
//! Replaces up to 40,000+ tiny files under `Documents/shadercache/` with two files:
//! `cas-<chain>.pack` (append-only zstd frames, the source of truth) and `cas-<chain>.idx` (an
//! append-only LOG of index records, `DMSBIDX2`), eliminating directory-walk slowdowns on iOS
//! while keeping `shader_cache_keep=1` fast.
//!
//! **I/O cost.** An insert appends one pack record and one ~100-byte index record: the bytes
//! written are linear in the number of entries (the first version rewrote the whole index on every
//! insert: ~70 GB of flash writes for 42k entries, under the global mutex). A cache hit only marks
//! the entry touched in memory; the touches are appended to the log in batches, by [`PackCas::flush`]
//! and when the store goes, so the recency (`last_touch`) the compaction orders by survives a restart.
//!
//! **Crash safety.** The index is a hint: a record is appended only after its pack record is
//! written, so on open every pack record past the last one the log knows is found by a scan and the
//! torn tail (a half-written record) is cut off. A damaged or stale index is rebuilt from the pack.
//!
//! **Damaged data never panics.** Every length read from the files is checked; a record that does
//! not decode is a typed [`PackError::Corrupt`] (a miss for the cache, and the entry is forgotten so
//! that the build writes it again). The zstd frames carry a content checksum.
//!
//! **Bounded growth.** With a limit (`set_limit`, the pipeline's `shader_cache_gib`) the pack is
//! compacted (least recently used dropped) when it passes the limit by a quarter: by an insert, and at the end of a build.

use crate::cache::{Meta, encode, entry_can_supply_tables, pack_frame, write_atomic};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const PACK_MAGIC: &[u8; 8] = b"DMSBCASP";
const PACK_VERSION: u32 = 1;
/// Uncompressed `DMSBCAS1` payload record: used when the cache is discarded at the end of the build (`shader_cache_keep=0`).
const PACK_VERSION_RAW: u32 = 2;
const IDX_MAGIC: &[u8; 8] = b"DMSBIDX2";
const MAX_ENTRY_BYTES: usize = 64 << 20;
/// the largest record (header + zstd frame) a pack may hold: a zstd frame of `MAX_ENTRY_BYTES` plus slack
const MAX_RECORD_BYTES: u64 = MAX_ENTRY_BYTES as u64 + (1 << 20);
/// the fixed part of a record: magic, version, digest length, frame length
const REC_FIXED: usize = 8 + 4 + 2 + 8;
/// touches batched in memory before they are appended to the index log
const TOUCH_BATCH: usize = 4096;

pub type PackEntry = (Meta, Vec<(String, Vec<u8>)>);
pub type PackHeader = (Meta, Vec<(String, u64, u64)>);

/// Summary of a differential CAS export (`PackCas::export_delta`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DeltaExportStats {
    pub exported_entries: usize,
    pub skipped_entries: usize,
    pub bytes: u64,
}

/// Summary of a differential CAS import (`PackCas::import_delta`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DeltaImportStats {
    pub imported_entries: usize,
    pub skipped_existing: usize,
    pub bytes: u64,
}

/// What a pack operation can fail with: the drive (`Io`), the data (`Corrupt`), or a request that cannot be stored (`TooLarge`)
#[derive(Debug)]
pub enum PackError {
    Io(io::Error),
    /// the bytes read do not decode (the reason is for the log)
    Corrupt(&'static str),
    /// the entry is larger than a pack record may be
    TooLarge(usize),
}

impl PackError {
    /// a full drive (what the build tells the player about)
    pub fn is_disk_full(&self) -> bool {
        matches!(self, PackError::Io(e) if crate::cache::is_disk_full(e))
    }
}

impl fmt::Display for PackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PackError::Io(e) => write!(f, "pack i/o: {e}"),
            PackError::Corrupt(why) => write!(f, "pack entry damaged: {why}"),
            PackError::TooLarge(n) => write!(f, "pack entry too large ({n} bytes)"),
        }
    }
}

impl std::error::Error for PackError {}

impl From<io::Error> for PackError {
    fn from(e: io::Error) -> Self {
        PackError::Io(e)
    }
}

impl From<PackError> for io::Error {
    fn from(e: PackError) -> Self {
        match e {
            PackError::Io(e) => e,
            other => io::Error::new(io::ErrorKind::InvalidData, other.to_string()),
        }
    }
}

fn corrupt<T>(why: &'static str) -> Result<T, PackError> {
    Err(PackError::Corrupt(why))
}

#[derive(Clone, Debug)]
struct IndexEntry {
    offset: u64,
    total_len: u64,
    last_touch: u64,
    /// the touch is not in the index log yet
    dirty: bool,
}

struct Inner {
    /// shared with readers: a reader holds the file it saw the offset of, so a compaction that replaces the pack cannot move bytes under it
    file: Arc<File>,
    /// the index log, opened for appending; `None` once an append failed (the next flush rewrites the log whole)
    idx: Option<File>,
    end_offset: u64,
    entries: HashMap<String, IndexEntry>,
    dirty: usize,
    /// records in the log (live and superseded): a log with many superseded records is rewritten
    idx_records: usize,
    limit: u64,
    next_compact_at: u64,
    pinned: HashSet<[u8; 32]>,
}

fn pin_key(digest: &str) -> [u8; 32] {
    if digest.len() == 64 {
        let mut out = [0u8; 32];
        let b = digest.as_bytes();
        let mut ok = true;
        for (i, slot) in out.iter_mut().enumerate() {
            let h = match b[i * 2] {
                c @ b'0'..=b'9' => c - b'0',
                c @ b'a'..=b'f' => c - b'a' + 10,
                c @ b'A'..=b'F' => c - b'A' + 10,
                _ => {
                    ok = false;
                    break;
                }
            };
            let l = match b[i * 2 + 1] {
                c @ b'0'..=b'9' => c - b'0',
                c @ b'a'..=b'f' => c - b'a' + 10,
                c @ b'A'..=b'F' => c - b'A' + 10,
                _ => {
                    ok = false;
                    break;
                }
            };
            *slot = (h << 4) | l;
        }
        if ok {
            return out;
        }
    }
    Sha256::digest(digest.as_bytes()).into()
}

/// Thread-safe single-file append-only CAS store.
pub struct PackCas {
    pack_path: PathBuf,
    idx_path: PathBuf,
    inner: Mutex<Inner>,
    pack_written: AtomicU64,
    idx_written: AtomicU64,
    compactions: AtomicU64,
    /// a compaction that failed was said in the log (once per store)
    compact_failed: AtomicBool,
    /// 0 = the wall clock; a test sets it
    clock: AtomicU64,
    /// true = zstd-compressed records (PACK_VERSION=1); false = raw uncompressed records (PACK_VERSION_RAW=2)
    compress: AtomicBool,
    /// the index was rebuilt from the pack on open (it was missing, damaged or stale)
    rebuilt: bool,
}

impl std::fmt::Debug for PackCas {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PackCas")
            .field("pack_path", &self.pack_path)
            .finish()
    }
}

impl PackCas {
    fn now(&self) -> u64 {
        match self.clock.load(Ordering::Relaxed) {
            0 => now_secs(),
            t => t,
        }
    }

    pub fn open(dir: &Path, chain: &str) -> io::Result<Self> {
        fs::create_dir_all(dir)?;
        let pack_path = dir.join(format!("cas-{chain}.pack"));
        let idx_path = dir.join(format!("cas-{chain}.idx"));
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&pack_path)?;
        let file_len = file.metadata()?.len();
        let index =
            load_index(&idx_path, file_len).filter(|l| index_is_of(&l.entries, &file, file_len));
        let (mut entries, idx_records, torn) = match index {
            Some(l) => (l.entries, l.records, l.torn),
            None => (HashMap::new(), 0, true),
        };
        let rebuilt = torn && entries.is_empty() && file_len > 0;
        // the pack is the truth: records past the last one the index knows (a crash between the two appends) are scanned in, a torn tail is cut
        let known_end = entries
            .values()
            .map(|e| e.offset + e.total_len)
            .max()
            .unwrap_or(0);
        let (found, scanned_end) = scan_records(&file, known_end, file_len, now_secs())?;
        let end_offset = scanned_end.max(known_end);
        let recovered = !found.is_empty();
        for (d, e) in found {
            entries.insert(d, e);
        }
        if end_offset < file_len {
            file.set_len(end_offset)?;
        }
        let mut cas = Self {
            pack_path,
            idx_path,
            inner: Mutex::new(Inner {
                file: Arc::new(file),
                idx: None,
                end_offset,
                entries,
                dirty: 0,
                idx_records,
                limit: 0,
                next_compact_at: 0,
                pinned: HashSet::new(),
            }),
            pack_written: AtomicU64::new(0),
            idx_written: AtomicU64::new(0),
            compactions: AtomicU64::new(0),
            compact_failed: AtomicBool::new(false),
            clock: AtomicU64::new(0),
            compress: AtomicBool::new(true),
            rebuilt,
        };
        {
            let st = cas.inner.get_mut().unwrap();
            let live = st.entries.len();
            let wasteful = idx_records > live.saturating_mul(2) + 1024;
            if torn || recovered || wasteful || !cas.idx_path.exists() {
                let n = save_index(&cas.idx_path, &st.entries)?;
                cas.idx_written.fetch_add(n, Ordering::Relaxed);
                st.idx_records = live;
            }
            st.idx = Some(OpenOptions::new().append(true).open(&cas.idx_path)?);
        }
        Ok(cas)
    }

    /// The pack's bound in bytes (0 = unbounded): past it by a quarter an insert compacts, and so does `compact_if_over_limit`.
    /// The quarter is what keeps a full cache from being rewritten at each build. This call drops nothing: a build sets the limit before its lookups, and a paused build's pack is past it
    /// with the very shaders the lookups are about to find (and pin).
    pub fn set_limit(&self, max_bytes: u64) {
        let mut st = self.inner.lock().unwrap();
        st.limit = max_bytes;
        st.next_compact_at = max_bytes.saturating_add(max_bytes / 4);
    }

    pub fn len(&self) -> usize {
        self.inner.lock().unwrap().entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Sorted list of all live digests currently stored in this pack.
    pub fn digests(&self) -> Vec<String> {
        let mut out: Vec<String> = self.inner.lock().unwrap().entries.keys().cloned().collect();
        out.sort();
        out
    }

    /// Exports only records whose digest is NOT in `exclude_digests` into `out_path` (atomic write),
    /// copying the already-compressed `DMSBCASP` frames verbatim with zero recompression.
    pub fn export_delta(
        &self,
        exclude_digests: &HashSet<String>,
        out_path: &Path,
    ) -> Result<DeltaExportStats, PackError> {
        let (file, to_copy, skipped) = {
            let st = self.inner.lock().unwrap();
            let mut list: Vec<(String, u64, u64)> = Vec::new();
            let mut skipped = 0usize;
            for (d, e) in &st.entries {
                if exclude_digests.contains(d) {
                    skipped += 1;
                } else {
                    list.push((d.clone(), e.offset, e.total_len));
                }
            }
            list.sort_by(|a, b| a.0.cmp(&b.0));
            (st.file.clone(), list, skipped)
        };

        if let Some(parent) = out_path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let tmp_path = out_path.with_extension(format!("tmp.{}", std::process::id()));
        let mut out_file = std::io::BufWriter::with_capacity(
            256 * 1024,
            OpenOptions::new()
                .create(true)
                .truncate(true)
                .write(true)
                .open(&tmp_path)?,
        );
        let mut exported = 0usize;
        let mut bytes = 0u64;
        let write_res: Result<(), PackError> = (|| {
            for (digest, offset, total_len) in to_copy {
                if total_len < REC_FIXED as u64 || total_len > MAX_RECORD_BYTES {
                    return corrupt("invalid record length during delta export");
                }
                let mut raw = vec![0u8; total_len as usize];
                file.read_exact_at(&mut raw, offset)?;
                // Validate framing matches expected digest before emitting.
                let _ = decode_record(&digest, &raw)?;
                out_file.write_all(&raw)?;
                bytes += total_len;
                exported += 1;
            }
            out_file.flush()?;
            out_file.get_ref().sync_all()?;
            Ok(())
        })();
        drop(out_file);
        if let Err(e) = write_res {
            let _ = fs::remove_file(&tmp_path);
            return Err(e);
        }
        if let Err(e) = fs::rename(&tmp_path, out_path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(e.into());
        }
        Ok(DeltaExportStats {
            exported_entries: exported,
            skipped_entries: skipped,
            bytes,
        })
    }

    /// Validates every `DMSBCASP` record in `delta_path` and appends only digests missing from this
    /// pack. Any corrupt record rejects the import before mutating the pack.
    pub fn import_delta(&self, delta_path: &Path) -> Result<DeltaImportStats, PackError> {
        let delta_file = File::open(delta_path)?;
        let file_len = delta_file.metadata()?.len();
        // (digest, file_offset, length) of each validated record: never buffers the whole delta in RAM.
        let mut parsed: Vec<(String, u64, usize)> = Vec::new();
        let mut pos = 0u64;
        while pos < file_len {
            let rem = file_len - pos;
            if rem < REC_FIXED as u64 {
                return corrupt("truncated delta record header");
            }
            let mut hdr = [0u8; 14];
            delta_file.read_exact_at(&mut hdr, pos)?;
            if &hdr[0..8] != PACK_MAGIC {
                return corrupt("bad delta pack magic");
            }
            let ver = u32::from_le_bytes(hdr[8..12].try_into().unwrap());
            if ver != PACK_VERSION && ver != PACK_VERSION_RAW {
                return corrupt("bad delta pack version");
            }
            let dlen = u16::from_le_bytes(hdr[12..14].try_into().unwrap()) as usize;
            let prefix_len = 14 + dlen + 8;
            if dlen == 0 || dlen > 1024 || (prefix_len as u64) > rem {
                return corrupt("bad delta digest length");
            }
            let mut rest_hdr = vec![0u8; dlen + 8];
            delta_file.read_exact_at(&mut rest_hdr, pos + 14)?;
            let digest = std::str::from_utf8(&rest_hdr[..dlen])
                .map_err(|_| PackError::Corrupt("non-UTF8 delta digest"))?
                .to_string();
            let clen_u64 = u64::from_le_bytes(rest_hdr[dlen..dlen + 8].try_into().unwrap());
            let total = prefix_len
                .checked_add(
                    usize::try_from(clen_u64)
                        .map_err(|_| PackError::Corrupt("delta length overflow"))?,
                )
                .ok_or(PackError::Corrupt("delta record overflow"))?;
            if total as u64 > MAX_RECORD_BYTES || (total as u64) > rem {
                return corrupt("truncated delta record payload");
            }
            let mut raw = vec![0u8; total];
            delta_file.read_exact_at(&mut raw, pos)?;
            // Verify full zstd + CAS1 payload integrity before accepting anything.
            let _ = decode_record(&digest, &raw)?;
            parsed.push((digest, pos, total));
            pos += total as u64;
        }

        let now = self.now();
        let mut imported = 0usize;
        let mut skipped = 0usize;
        let mut bytes = 0u64;
        for (digest, start, len) in parsed {
            if self.inner.lock().unwrap().entries.contains_key(&digest) {
                skipped += 1;
                continue;
            }
            // read again and checked again outside the lock: the bytes written are the bytes checked, even if the
            // delta file changed since the first pass
            let mut raw = vec![0u8; len];
            delta_file.read_exact_at(&mut raw, start)?;
            let _ = decode_record(&digest, &raw)?;
            let mut st = self.inner.lock().unwrap();
            if st.entries.contains_key(&digest) {
                skipped += 1;
                continue;
            }
            let off = st.end_offset;
            // written at `end_offset` like `put` (not at the file's end): a failed write leaves `end_offset` where it was, so the bytes past it are a tail the next insert overwrites, never under an entry
            st.file.write_all_at(&raw, off)?;
            let total_len = raw.len() as u64;
            st.end_offset = off + total_len;
            self.pack_written.fetch_add(total_len, Ordering::Relaxed);
            let e = IndexEntry {
                offset: off,
                total_len,
                last_touch: now,
                dirty: false,
            };
            let line = encode_index_record(&digest, &e);
            st.entries.insert(digest, e);
            self.append_index(&mut st, &line, 1);
            imported += 1;
            bytes += total_len;
        }
        // bounded like `put`: past the limit by a quarter the pack is compacted (the imported entries are the newest)
        let mut st = self.inner.lock().unwrap();
        let limit = st.limit;
        if limit > 0 && st.end_offset > st.next_compact_at {
            let _ = self.compact_locked(&mut st, limit);
        }
        Ok(DeltaImportStats {
            imported_entries: imported,
            skipped_existing: skipped,
            bytes,
        })
    }

    pub fn bytes_on_disk(&self) -> u64 {
        fs::metadata(&self.pack_path).map(|m| m.len()).unwrap_or(0)
    }

    /// bytes this store has written to the pack / to the index (the cost of the inserts, which must be linear in their number)
    pub fn bytes_written(&self) -> (u64, u64) {
        (
            self.pack_written.load(Ordering::Relaxed),
            self.idx_written.load(Ordering::Relaxed),
        )
    }

    pub fn compactions(&self) -> u64 {
        self.compactions.load(Ordering::Relaxed)
    }

    /// the index was rebuilt from the pack on open
    pub fn was_rebuilt(&self) -> bool {
        self.rebuilt
    }

    /// the entry's last use (unix seconds), as the compaction sees it
    pub fn last_touch(&self, digest: &str) -> Option<u64> {
        self.inner
            .lock()
            .unwrap()
            .entries
            .get(digest)
            .map(|e| e.last_touch)
    }

    pub fn get(&self, digest: &str) -> Result<Option<PackEntry>, PackError> {
        self.get_inner(digest, false, decode_record)
    }

    /// Reads `digest` and pins it atomically under the same lock so no concurrent compaction can evict it before the caller uses it.
    pub fn get_and_pin(&self, digest: &str) -> Result<Option<PackEntry>, PackError> {
        self.get_inner(digest, true, decode_record)
    }

    /// Verifies `digest` integrity and parses its metadata and file table without copying file payloads, pinning it atomically.
    pub fn get_header_and_pin(&self, digest: &str) -> Result<Option<PackHeader>, PackError> {
        self.get_inner(digest, true, decode_record_header)
    }

    fn get_inner<T>(
        &self,
        digest: &str,
        pin: bool,
        decode: impl FnOnce(&str, &[u8]) -> Result<T, PackError>,
    ) -> Result<Option<T>, PackError> {
        let now = self.now();
        let (file, offset, total_len) = {
            let mut guard = self.inner.lock().unwrap();
            let st = &mut *guard;
            let Some(e) = st.entries.get_mut(digest) else {
                return Ok(None);
            };
            if pin {
                st.pinned.insert(pin_key(digest));
            }
            if e.last_touch != now {
                e.last_touch = now;
                if !e.dirty {
                    e.dirty = true;
                    st.dirty += 1;
                }
            }
            let (offset, total_len) = (e.offset, e.total_len);
            if st.dirty >= TOUCH_BATCH {
                let _ = self.flush_locked(st);
            }
            (st.file.clone(), offset, total_len)
        };
        let res = (|| {
            if total_len < REC_FIXED as u64 || total_len > MAX_RECORD_BYTES {
                return corrupt("record length");
            }
            let mut raw = vec![0u8; total_len as usize];
            match file.read_exact_at(&mut raw, offset) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => {
                    return corrupt("record past the end of the pack");
                }
                Err(e) => return Err(e.into()),
            }
            decode(digest, &raw)
        })();
        match res {
            Ok(entry) => Ok(Some(entry)),
            Err(PackError::Corrupt(why)) => {
                // forget it: the build makes it again and `put` appends a good record (the log's later record wins)
                let mut st = self.inner.lock().unwrap();
                if st.entries.get(digest).is_some_and(|e| e.offset == offset) {
                    st.entries.remove(digest);
                    st.idx = None;
                }
                Err(PackError::Corrupt(why))
            }
            Err(e) => Err(e),
        }
    }

    pub fn put(
        &self,
        digest: &str,
        meta: &Meta,
        files: &[(String, Vec<u8>)],
    ) -> Result<(), PackError> {
        self.put_inner(digest, meta, files, false)
    }

    /// Inserts `digest` and pins it atomically under the same lock before any auto-compaction can run.
    /// Controls whether newly written records are zstd-compressed (`true`, default) or stored raw (`false`, for transient builds).
    pub fn set_compress(&self, compress: bool) {
        self.compress.store(compress, Ordering::Relaxed);
    }

    pub fn put_pinned(
        &self,
        digest: &str,
        meta: &Meta,
        files: &[(String, Vec<u8>)],
    ) -> Result<(), PackError> {
        self.put_inner(digest, meta, files, true)
    }

    fn put_inner(
        &self,
        digest: &str,
        meta: &Meta,
        files: &[(String, Vec<u8>)],
        pin: bool,
    ) -> Result<(), PackError> {
        let payload = encode(meta, files);
        if payload.len() > MAX_ENTRY_BYTES {
            return Err(PackError::TooLarge(payload.len()));
        }
        if digest.len() > u16::MAX as usize {
            return corrupt("digest too long");
        }
        // compressed outside the lock: the workers do not wait for each other's zstd
        let record = if self.compress.load(Ordering::Relaxed) {
            let compressed = pack_frame(&payload)?;
            encode_record_version(PACK_VERSION, digest, &compressed)
        } else {
            encode_record_version(PACK_VERSION_RAW, digest, &payload)
        };
        let now = self.now();
        let new_has_tables = entry_can_supply_tables(meta, files.iter().map(|(n, _)| n.as_str()));
        let mut st = self.inner.lock().unwrap();
        if let Some((existing_offset, existing_total_len)) =
            st.entries.get(digest).map(|e| (e.offset, e.total_len))
        {
            let keep_existing = if !new_has_tables {
                true
            } else if existing_total_len >= REC_FIXED as u64
                && existing_total_len <= MAX_RECORD_BYTES
            {
                let mut raw = vec![0u8; existing_total_len as usize];
                if st.file.read_exact_at(&mut raw, existing_offset).is_ok()
                    && let Ok((old_meta, old_files)) = decode_record(digest, &raw)
                {
                    entry_can_supply_tables(&old_meta, old_files.iter().map(|(n, _)| n.as_str()))
                } else {
                    false
                }
            } else {
                false
            };
            if keep_existing {
                if pin {
                    st.pinned.insert(pin_key(digest));
                }
                return Ok(());
            }
        }
        let off = st.end_offset;
        // a failed write leaves `end_offset` where it was: the next insert overwrites the partial record (and a crash leaves a torn tail the next open cuts)
        st.file.write_all_at(&record, off)?;
        self.pack_written
            .fetch_add(record.len() as u64, Ordering::Relaxed);
        st.end_offset = off + record.len() as u64;
        let entry = IndexEntry {
            offset: off,
            total_len: record.len() as u64,
            last_touch: now,
            dirty: false,
        };
        let line = encode_index_record(digest, &entry);
        st.entries.insert(digest.to_string(), entry);
        if pin {
            st.pinned.insert(pin_key(digest));
        }
        self.append_index(&mut st, &line, 1);
        let limit = st.limit;
        if limit > 0 && st.end_offset > st.next_compact_at {
            let _ = self.compact_locked(&mut st, limit);
        }
        Ok(())
    }

    /// Appends the touches (recency) not yet in the index log
    pub fn flush(&self) -> io::Result<()> {
        let mut st = self.inner.lock().unwrap();
        self.flush_locked(&mut st)
    }

    fn flush_locked(&self, st: &mut Inner) -> io::Result<()> {
        if st.idx.is_none() {
            // an append failed earlier (or there is no log yet): the log is written whole
            let n = save_index(&self.idx_path, &st.entries)?;
            self.idx_written.fetch_add(n, Ordering::Relaxed);
            st.idx_records = st.entries.len();
            st.idx = Some(OpenOptions::new().append(true).open(&self.idx_path)?);
            for e in st.entries.values_mut() {
                e.dirty = false;
            }
            st.dirty = 0;
            return Ok(());
        }
        if st.dirty == 0 {
            return Ok(());
        }
        let mut buf = Vec::with_capacity(st.dirty * 96);
        let mut n = 0;
        for (d, e) in st.entries.iter_mut() {
            if e.dirty {
                buf.extend_from_slice(&encode_index_record(d, e));
                e.dirty = false;
                n += 1;
            }
        }
        st.dirty = 0;
        self.append_index(st, &buf, n);
        Ok(())
    }

    /// one `write` of whole records at the end of the log; a failure drops the handle so that the next flush rewrites the log (an entry missing from the log is found again by the scan of the pack)
    fn append_index(&self, st: &mut Inner, bytes: &[u8], records: usize) {
        if let Some(f) = st.idx.as_mut() {
            if f.write_all(bytes).is_ok() {
                self.idx_written
                    .fetch_add(bytes.len() as u64, Ordering::Relaxed);
                st.idx_records += records;
            } else {
                st.idx = None;
            }
        }
    }

    /// Pins `digest` so `compact` will not evict it until `clear_pins` is called.
    pub fn pin(&self, digest: &str) {
        self.inner.lock().unwrap().pinned.insert(pin_key(digest));
    }

    /// Releases all pinned digests.
    pub fn clear_pins(&self) {
        let mut st = self.inner.lock().unwrap();
        st.pinned.clear();
        st.next_compact_at = st.limit.saturating_add(st.limit / 4);
    }

    /// Compacts the pack to its configured limit when it is past it by a quarter (as an insert does).
    pub fn compact_if_over_limit(&self) -> io::Result<(usize, u64)> {
        let mut st = self.inner.lock().unwrap();
        let limit = st.limit;
        if limit > 0 && st.end_offset > st.next_compact_at {
            self.compact_locked(&mut st, limit)
        } else {
            Ok((0, st.end_offset))
        }
    }

    /// Rewrites the pack keeping only the most recently touched entries under `max_bytes`.
    pub fn compact(&self, max_bytes: u64) -> io::Result<(usize, u64)> {
        let mut st = self.inner.lock().unwrap();
        self.compact_locked(&mut st, max_bytes)
    }

    fn compact_locked(&self, st: &mut Inner, max_bytes: u64) -> io::Result<(usize, u64)> {
        let r = self.compact_now(st, max_bytes);
        if let Err(e) = &r {
            // a drive too full for the copy, most of the time: every insert that follows would write it again (gigabytes each) and fail the same way. The next try is a quarter of
            // the limit further on, or at the end of the build (`clear_pins`)
            st.next_compact_at = st.end_offset.saturating_add((st.limit / 4).max(1));
            if !self.compact_failed.swap(true, Ordering::Relaxed) {
                ibuilder_pipeline::diag::log_line(&format!(
                    "shader cache: {} could not be cut back to its limit ({e}): it is kept as it is and grows by a quarter of the limit before the next try",
                    self.pack_path.display()
                ));
            }
        }
        r
    }

    fn compact_now(&self, st: &mut Inner, max_bytes: u64) -> io::Result<(usize, u64)> {
        if st.end_offset <= max_bytes {
            return Ok((0, st.end_offset));
        }
        let mut ordered: Vec<(String, IndexEntry, bool)> = st
            .entries
            .iter()
            .map(|(k, v)| {
                let pinned = st.pinned.contains(&pin_key(k));
                (k.clone(), v.clone(), pinned)
            })
            .collect();
        // pinned first, then newest first so we keep the hottest entries (a tie: the later record)
        ordered.sort_by_key(|a| (!a.2, std::cmp::Reverse((a.1.last_touch, a.1.offset))));

        let mut keep_list: Vec<(String, IndexEntry)> = Vec::new();
        let mut out_bytes = 0u64;
        let mut dropped = 0usize;
        for (digest, entry, pinned) in ordered {
            if !pinned && out_bytes + entry.total_len > max_bytes && !keep_list.is_empty() {
                dropped += 1;
                continue;
            }
            out_bytes += entry.total_len;
            keep_list.push((digest, entry));
        }
        if dropped == 0 && out_bytes == st.end_offset {
            if st.limit > 0 {
                st.next_compact_at = st.end_offset.saturating_add(st.limit / 4);
            }
            return Ok((0, st.end_offset));
        }
        // Re-sort kept records by original offset ascending for sequential I/O.
        keep_list.sort_by_key(|(_, e)| e.offset);

        let tmp_pack = self.pack_path.with_extension("pack.tmp");
        let mut kept = HashMap::new();
        let mut out_off = 0u64;
        // open for reading too: this handle is the pack's once it is renamed, so nothing that can fail is left between the rename and the new offsets
        let written = (|| -> io::Result<File> {
            let file = OpenOptions::new()
                .create(true)
                .truncate(true)
                .read(true)
                .write(true)
                .open(&tmp_pack)?;
            let mut dst = io::BufWriter::with_capacity(4 << 20, file);
            let mut buf = Vec::new();
            for (digest, entry) in keep_list {
                buf.resize(entry.total_len as usize, 0);
                if st.file.read_exact_at(&mut buf, entry.offset).is_err() {
                    // a record that cannot be read is dropped, not carried over
                    dropped += 1;
                    continue;
                }
                dst.write_all(&buf)?;
                self.pack_written
                    .fetch_add(buf.len() as u64, Ordering::Relaxed);
                kept.insert(
                    digest,
                    IndexEntry {
                        offset: out_off,
                        total_len: entry.total_len,
                        last_touch: entry.last_touch,
                        dirty: false,
                    },
                );
                out_off += entry.total_len;
            }
            dst.into_inner().map_err(|e| e.into_error())
        })();
        let new_pack = written.inspect_err(|_| {
            let _ = fs::remove_file(&tmp_pack);
        })?;
        // The new pack has other offsets: the old index goes first, and its append handle with it. A kill between the two renames then finds no index and scans the pack, instead of
        // believing offsets of the old one; a failed save_index makes the next flush write the index whole. An index that cannot be removed keeps the old pack too.
        st.idx = None;
        match fs::remove_file(&self.idx_path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => fs::rename(&tmp_pack, &self.pack_path),
        }
        .inspect_err(|_| {
            let _ = fs::remove_file(&tmp_pack);
        })?;
        st.file = Arc::new(new_pack);
        st.end_offset = out_off;
        st.entries = kept;
        st.dirty = 0;
        let n = save_index(&self.idx_path, &st.entries)?;
        self.idx_written.fetch_add(n, Ordering::Relaxed);
        st.idx_records = st.entries.len();
        st.idx = Some(OpenOptions::new().append(true).open(&self.idx_path)?);
        if st.limit > 0 {
            if dropped == 0 {
                st.next_compact_at = st.end_offset.max(st.limit).saturating_add(st.limit / 4);
            } else {
                st.next_compact_at = st.limit.saturating_add(st.limit / 4);
            }
        }
        self.compactions.fetch_add(1, Ordering::Relaxed);
        Ok((dropped, out_off))
    }
}

impl Drop for PackCas {
    /// the touches of this build reach the index log
    fn drop(&mut self) {
        let _ = self.flush();
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg_attr(not(test), allow(dead_code))]
fn encode_record(digest: &str, compressed: &[u8]) -> Vec<u8> {
    encode_record_version(PACK_VERSION, digest, compressed)
}

fn encode_record_version(version: u32, digest: &str, body: &[u8]) -> Vec<u8> {
    let db = digest.as_bytes();
    let mut out = Vec::with_capacity(REC_FIXED + db.len() + body.len());
    out.extend_from_slice(PACK_MAGIC);
    out.extend_from_slice(&version.to_le_bytes());
    out.extend_from_slice(&(db.len() as u16).to_le_bytes());
    out.extend_from_slice(db);
    out.extend_from_slice(&(body.len() as u64).to_le_bytes());
    out.extend_from_slice(body);
    out
}

/// A bounds-checked reader: every read that would pass the end is a [`PackError::Corrupt`], never a panic
struct Cur<'a> {
    b: &'a [u8],
    pos: usize,
}

impl<'a> Cur<'a> {
    fn take(&mut self, n: usize, why: &'static str) -> Result<&'a [u8], PackError> {
        let end = self.pos.checked_add(n).ok_or(PackError::Corrupt(why))?;
        let s = self.b.get(self.pos..end).ok_or(PackError::Corrupt(why))?;
        self.pos = end;
        Ok(s)
    }
    fn u16(&mut self, why: &'static str) -> Result<u16, PackError> {
        Ok(u16::from_le_bytes(self.take(2, why)?.try_into().unwrap()))
    }
    fn u32(&mut self, why: &'static str) -> Result<u32, PackError> {
        Ok(u32::from_le_bytes(self.take(4, why)?.try_into().unwrap()))
    }
    fn u64(&mut self, why: &'static str) -> Result<u64, PackError> {
        Ok(u64::from_le_bytes(self.take(8, why)?.try_into().unwrap()))
    }
    fn left(&self) -> usize {
        self.b.len() - self.pos
    }
}

fn unpack_record_plain(want: &str, raw: &[u8]) -> Result<Vec<u8>, PackError> {
    let mut c = Cur { b: raw, pos: 0 };
    if c.take(8, "short record")? != PACK_MAGIC {
        return corrupt("bad pack magic");
    }
    let ver = c.u32("short record")?;
    if ver != PACK_VERSION && ver != PACK_VERSION_RAW {
        return corrupt("bad pack version");
    }
    let dlen = c.u16("short record")? as usize;
    if c.take(dlen, "truncated digest")? != want.as_bytes() {
        return corrupt("record is another entry's");
    }
    let clen = c.u64("truncated pack")?;
    let clen = usize::try_from(clen).map_err(|_| PackError::Corrupt("short zstd frame"))?;
    let body = c.take(clen, "short zstd frame")?;
    if ver == PACK_VERSION_RAW {
        if body.len() > MAX_ENTRY_BYTES {
            return corrupt("raw record exceeds max entry size");
        }
        return Ok(body.to_vec());
    }
    crate::cache::unpack_frame(body, MAX_ENTRY_BYTES)
        .map_err(|_| PackError::Corrupt("zstd frame does not decode"))
}

fn decode_record(want: &str, raw: &[u8]) -> Result<PackEntry, PackError> {
    let plain = unpack_record_plain(want, raw)?;
    decode_plain_dmsbcas1(&plain)
}

fn decode_record_header(want: &str, raw: &[u8]) -> Result<PackHeader, PackError> {
    let plain = unpack_record_plain(want, raw)?;
    decode_plain_dmsbcas1_header(&plain)
}

fn decode_plain_dmsbcas1_header(plain: &[u8]) -> Result<PackHeader, PackError> {
    let mut c = Cur { b: plain, pos: 0 };
    if c.take(8, "bad CAS1 magic")? != crate::cache::MAGIC {
        return corrupt("bad CAS1 magic");
    }
    let mlen = c.u32("bad meta")? as usize;
    let meta =
        Meta::from_json(c.take(mlen, "bad meta")?).ok_or(PackError::Corrupt("bad meta json"))?;
    let count = c.u32("bad count")? as usize;
    if count > c.left() / 10 {
        return corrupt("file count exceeds the entry");
    }
    let mut hdrs = Vec::with_capacity(count);
    for _ in 0..count {
        let nl = c.u16("bad name")? as usize;
        let name = String::from_utf8(c.take(nl, "bad name")?.to_vec())
            .map_err(|_| PackError::Corrupt("bad name"))?;
        let len = c.u64("bad length")?;
        hdrs.push((name, len));
    }
    let mut files = Vec::with_capacity(count);
    let mut off = 0u64;
    for (name, len) in hdrs {
        let len_usize =
            usize::try_from(len).map_err(|_| PackError::Corrupt("truncated payload"))?;
        let _ = c.take(len_usize, "truncated payload")?;
        files.push((name, off, len));
        off += len;
    }
    Ok((meta, files))
}

fn decode_plain_dmsbcas1(plain: &[u8]) -> Result<PackEntry, PackError> {
    let mut c = Cur { b: plain, pos: 0 };
    if c.take(8, "bad CAS1 magic")? != crate::cache::MAGIC {
        return corrupt("bad CAS1 magic");
    }
    let mlen = c.u32("bad meta")? as usize;
    let meta =
        Meta::from_json(c.take(mlen, "bad meta")?).ok_or(PackError::Corrupt("bad meta json"))?;
    let count = c.u32("bad count")? as usize;
    // a header is at least 10 bytes (u16 name length + u64 data length): a count the rest cannot hold is damage, and never a reservation
    if count > c.left() / 10 {
        return corrupt("file count exceeds the entry");
    }
    let mut hdrs = Vec::with_capacity(count);
    for _ in 0..count {
        let nl = c.u16("bad name")? as usize;
        let name = String::from_utf8(c.take(nl, "bad name")?.to_vec())
            .map_err(|_| PackError::Corrupt("bad name"))?;
        let len = c.u64("bad length")?;
        hdrs.push((name, len));
    }
    let mut files = Vec::with_capacity(count);
    for (name, len) in hdrs {
        let len = usize::try_from(len).map_err(|_| PackError::Corrupt("truncated payload"))?;
        files.push((name, c.take(len, "truncated payload")?.to_vec()));
    }
    Ok((meta, files))
}

/// Walks the pack's records from `from` (a record boundary) to the end of the last whole one; returns the records found (index entries) and that end. A record that does not parse
/// ends the walk: what follows is a torn tail.
fn parse_record_at(file: &File, off: u64, file_len: u64, now: u64) -> Option<(String, IndexEntry)> {
    if off + REC_FIXED as u64 > file_len {
        return None;
    }
    let mut hdr = [0u8; 14];
    if file.read_exact_at(&mut hdr, off).is_err() || &hdr[..8] != PACK_MAGIC {
        return None;
    }
    let ver = u32::from_le_bytes(hdr[8..12].try_into().unwrap());
    if ver != PACK_VERSION && ver != PACK_VERSION_RAW {
        return None;
    }
    let dlen = u16::from_le_bytes(hdr[12..14].try_into().unwrap()) as usize;
    let mut db = vec![0u8; dlen + 8];
    if file.read_exact_at(&mut db, off + 14).is_err() {
        return None;
    }
    let digest = String::from_utf8(db[..dlen].to_vec()).ok()?;
    let clen = u64::from_le_bytes(db[dlen..dlen + 8].try_into().unwrap());
    let total = (REC_FIXED as u64 + dlen as u64).checked_add(clen)?;
    if total > MAX_RECORD_BYTES || off + total > file_len {
        return None;
    }
    Some((
        digest,
        IndexEntry {
            offset: off,
            total_len: total,
            last_touch: now,
            dirty: false,
        },
    ))
}

fn find_next_magic(file: &File, from: u64, file_len: u64) -> Option<u64> {
    let mut pos = from;
    let mut buf = vec![0u8; 64 << 10];
    let overlap = PACK_MAGIC.len() - 1;
    while pos + PACK_MAGIC.len() as u64 <= file_len {
        let to_read = ((file_len - pos) as usize).min(buf.len());
        if file.read_exact_at(&mut buf[..to_read], pos).is_err() {
            return None;
        }
        if let Some(idx) = memchr::memmem::find(&buf[..to_read], PACK_MAGIC) {
            return Some(pos + idx as u64);
        }
        if to_read <= overlap {
            break;
        }
        pos += (to_read - overlap) as u64;
    }
    None
}

fn scan_records(
    file: &File,
    from: u64,
    file_len: u64,
    now: u64,
) -> io::Result<(Vec<(String, IndexEntry)>, u64)> {
    let mut found = Vec::new();
    let mut off = from;
    while off + REC_FIXED as u64 <= file_len {
        if let Some((digest, entry)) = parse_record_at(file, off, file_len, now) {
            let total = entry.total_len;
            found.push((digest, entry));
            off += total;
            continue;
        }
        // Resync past a corrupt/evicted record if valid records follow it, instead of truncating them.
        let mut search = off + 1;
        let mut resynced = false;
        while let Some(cand) = find_next_magic(file, search, file_len) {
            if let Some((digest, entry)) = parse_record_at(file, cand, file_len, now) {
                let total = entry.total_len;
                found.push((digest, entry));
                off = cand + total;
                resynced = true;
                break;
            }
            search = cand + 1;
        }
        if !resynced {
            break;
        }
    }
    Ok((found, off))
}

fn encode_index_record(digest: &str, e: &IndexEntry) -> Vec<u8> {
    let db = digest.as_bytes();
    let mut out = Vec::with_capacity(2 + db.len() + 24);
    out.extend_from_slice(&(db.len() as u16).to_le_bytes());
    out.extend_from_slice(db);
    out.extend_from_slice(&e.offset.to_le_bytes());
    out.extend_from_slice(&e.total_len.to_le_bytes());
    out.extend_from_slice(&e.last_touch.to_le_bytes());
    out
}

/// Writes the index log whole (atomically): the magic and one record per live entry. Returns the bytes written.
fn save_index(path: &Path, entries: &HashMap<String, IndexEntry>) -> io::Result<u64> {
    let mut out = Vec::with_capacity(8 + entries.len() * 96);
    out.extend_from_slice(IDX_MAGIC);
    for (digest, e) in entries {
        out.extend_from_slice(&encode_index_record(digest, e));
    }
    write_atomic(path, &out)?;
    Ok(out.len() as u64)
}

/// Whether the index is this pack's: its first and its last entry are where it says. An index of the pack before a compaction fails at the last one, every record after the first dropped one
/// having moved (an app killed between the two files left such a pair behind)
fn index_is_of(entries: &HashMap<String, IndexEntry>, pack: &File, pack_len: u64) -> bool {
    let there = |(digest, e): (&String, &IndexEntry)| {
        parse_record_at(pack, e.offset, pack_len, 0)
            .is_some_and(|(d, r)| d == *digest && r.total_len == e.total_len)
    };
    let at = |x: &(&String, &IndexEntry)| x.1.offset;
    entries.iter().min_by_key(at).is_none_or(there)
        && entries.iter().max_by_key(at).is_none_or(there)
}

struct LoadedIndex {
    entries: HashMap<String, IndexEntry>,
    /// records in the log, superseded ones included
    records: usize,
    /// the log ended in a record that did not parse, or an entry lay outside the pack (the log is rewritten)
    torn: bool,
}

/// Reads the index log. `None`: no usable log (missing, another version, or entries that lie outside the pack: the caller rebuilds from the pack). A torn last record is reported, not fatal.
fn load_index(path: &Path, pack_len: u64) -> Option<LoadedIndex> {
    let raw = fs::read(path).ok()?;
    if raw.len() < 8 || &raw[..8] != IDX_MAGIC {
        return None;
    }
    let mut c = Cur { b: &raw, pos: 8 };
    let mut entries: HashMap<String, IndexEntry> = HashMap::new();
    let mut records = 0usize;
    let mut torn = false;
    while c.left() > 0 {
        let rec = (|| -> Result<(String, IndexEntry), PackError> {
            let dl = c.u16("idx")? as usize;
            let digest = String::from_utf8(c.take(dl, "idx")?.to_vec())
                .map_err(|_| PackError::Corrupt("idx"))?;
            let offset = c.u64("idx")?;
            let total_len = c.u64("idx")?;
            let last_touch = c.u64("idx")?;
            Ok((
                digest,
                IndexEntry {
                    offset,
                    total_len,
                    last_touch,
                    dirty: false,
                },
            ))
        })();
        match rec {
            Ok((d, e)) => {
                let end = e.offset.checked_add(e.total_len)?;
                if e.total_len < REC_FIXED as u64
                    || e.total_len > MAX_RECORD_BYTES
                    || end > pack_len
                {
                    return None;
                }
                records += 1;
                entries.insert(d, e);
            }
            Err(_) => {
                torn = true;
                break;
            }
        }
    }
    Some(LoadedIndex {
        entries,
        records,
        torn,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ibsb-packcas-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn meta() -> Meta {
        Meta {
            tables: true,
            locs: vec![0, 1],
            ..Default::default()
        }
    }

    #[test]
    fn roundtrip_rebuild_and_lru_compaction() {
        let dir = tmpdir("rt");
        let cas = PackCas::open(&dir, "ce42b3f44d72").unwrap();
        let meta = meta();
        let payload = b"fragment float4 main0() { return float4(1.0); }\n".repeat(40);
        for i in 0..5 {
            let d = format!("{i:064x}");
            cas.put(&d, &meta, &[(format!("{i}_b.metal"), payload.clone())])
                .unwrap();
        }
        assert_eq!(cas.len(), 5);
        let got = cas.get(&format!("{:064x}", 2)).unwrap().unwrap();
        assert_eq!(got.0, meta);
        assert_eq!(got.1[0].1, payload);
        drop(cas);

        // Delete .idx and verify automatic rebuild from .pack
        fs::remove_file(dir.join("cas-ce42b3f44d72.idx")).unwrap();
        let reopened = PackCas::open(&dir, "ce42b3f44d72").unwrap();
        assert_eq!(reopened.len(), 5);
        assert!(reopened.was_rebuilt());

        // Compact down below current size
        let before = reopened.bytes_on_disk();
        let (dropped, after) = reopened.compact(before / 2).unwrap();
        assert!(dropped > 0 && after <= before);
        assert!(reopened.len() < 5 && !reopened.is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    /// a pack record wrapping `plain` as the zstd frame (a valid record whose CAS1 payload is whatever the test says)
    fn record_of(digest: &str, plain: &[u8]) -> Vec<u8> {
        encode_record(digest, &pack_frame(plain).unwrap())
    }

    fn cas1_header(count: u32) -> Vec<u8> {
        let m = Meta::default().to_json();
        let mut plain = Vec::new();
        plain.extend_from_slice(crate::cache::MAGIC);
        plain.extend_from_slice(&(m.len() as u32).to_le_bytes());
        plain.extend_from_slice(&m);
        plain.extend_from_slice(&count.to_le_bytes());
        plain
    }

    #[test]
    fn a_corrupt_count_or_length_is_an_error_not_a_panic() {
        // a count the file cannot hold
        let d = "a".repeat(64);
        let dir = tmpdir("count");
        fs::write(
            dir.join("cas-c.pack"),
            record_of(&d, &cas1_header(u32::MAX)),
        )
        .unwrap();
        let cas = PackCas::open(&dir, "c").unwrap();
        assert!(matches!(cas.get(&d), Err(PackError::Corrupt(_))));
        // the damaged entry is forgotten (a miss next time), and a good one can be put in its place
        assert!(cas.get(&d).unwrap().is_none());
        cas.put(&d, &meta(), &[("x".into(), vec![1, 2, 3])])
            .unwrap();
        assert_eq!(cas.get(&d).unwrap().unwrap().1[0].1, vec![1, 2, 3]);
        drop(cas);
        // ... also after a restart: the later record wins
        let cas = PackCas::open(&dir, "c").unwrap();
        assert_eq!(cas.get(&d).unwrap().unwrap().1[0].1, vec![1, 2, 3]);
        let _ = fs::remove_dir_all(&dir);

        // a name length / data length past the payload
        let mut p = cas1_header(1);
        p.extend_from_slice(&u16::MAX.to_le_bytes());
        assert!(matches!(
            decode_plain_dmsbcas1(&p),
            Err(PackError::Corrupt(_))
        ));
        let mut p = cas1_header(1);
        p.extend_from_slice(&1u16.to_le_bytes());
        p.push(b'n');
        p.extend_from_slice(&u64::MAX.to_le_bytes());
        assert!(matches!(
            decode_plain_dmsbcas1(&p),
            Err(PackError::Corrupt(_))
        ));
    }

    #[test]
    fn every_truncation_and_bit_flip_of_a_record_decodes_to_an_error_or_the_entry() {
        let digest = "b".repeat(64);
        let files = vec![
            ("k_b.json".to_string(), b"{\"a\": 1}".to_vec()),
            ("k_b.metal".to_string(), vec![9u8; 300]),
        ];
        let plain = encode(&meta(), &files);
        for n in 0..plain.len() {
            assert!(decode_plain_dmsbcas1(&plain[..n]).is_err(), "prefix {n}");
        }
        assert_eq!(decode_plain_dmsbcas1(&plain).unwrap().1, files);
        let rec = encode_record(&digest, &pack_frame(&plain).unwrap());
        for n in 0..rec.len() {
            assert!(decode_record(&digest, &rec[..n]).is_err(), "prefix {n}");
        }
        for i in 0..rec.len() {
            let mut bad = rec.clone();
            bad[i] ^= 0xA5;
            // never a panic; and never other bytes than were written (the frame's checksum, the digest and the lengths are checked)
            if let Ok((_, f)) = decode_record(&digest, &bad) {
                assert_eq!(f, files, "flip at {i} decoded to other bytes");
            }
        }
        assert!(
            decode_record(&"c".repeat(64), &rec).is_err(),
            "another entry's record"
        );
    }

    #[test]
    fn a_damaged_pack_or_index_file_is_recovered_without_a_panic() {
        let dir = tmpdir("damage");
        let cas = PackCas::open(&dir, "c").unwrap();
        for i in 0..20u32 {
            cas.put(
                &format!("{i:064x}"),
                &meta(),
                &[("f".into(), vec![i as u8; 200])],
            )
            .unwrap();
        }
        drop(cas);
        let pack = dir.join("cas-c.pack");
        let idx = dir.join("cas-c.idx");
        let good_pack = fs::read(&pack).unwrap();
        let good_idx = fs::read(&idx).unwrap();

        // a torn tail: half a record appended after the last one
        let mut torn = good_pack.clone();
        torn.extend_from_slice(&good_pack[..40]);
        fs::write(&pack, &torn).unwrap();
        let cas = PackCas::open(&dir, "c").unwrap();
        assert_eq!(cas.len(), 20);
        assert_eq!(
            cas.bytes_on_disk(),
            good_pack.len() as u64,
            "the torn tail is cut"
        );
        cas.put(
            &format!("{:064x}", 99),
            &meta(),
            &[("f".into(), vec![7; 50])],
        )
        .unwrap();
        drop(cas);
        let cas = PackCas::open(&dir, "c").unwrap();
        assert_eq!(cas.len(), 21, "an entry put after the cut is found again");
        assert_eq!(
            cas.get(&format!("{:064x}", 99)).unwrap().unwrap().1[0].1,
            vec![7; 50]
        );
        drop(cas);

        // an index that lies (an entry past the end of the pack), garbage, and a truncated one
        fs::write(&pack, &good_pack).unwrap();
        let mut lying = good_idx.clone();
        let n = lying.len();
        lying[n - 16..n - 8].copy_from_slice(&u64::MAX.to_le_bytes());
        for bad in [
            lying,
            vec![0xFF; 500],
            good_idx[..good_idx.len() - 7].to_vec(),
            good_idx[..5].to_vec(),
        ] {
            fs::write(&idx, &bad).unwrap();
            let cas = PackCas::open(&dir, "c").unwrap();
            assert_eq!(cas.len(), 20);
            for i in 0..20u32 {
                let got = cas.get(&format!("{i:064x}")).unwrap().unwrap();
                assert_eq!(got.1[0].1, vec![i as u8; 200]);
            }
        }

        // a flipped byte in the middle of the pack: that entry is an error, the others read, nothing panics
        let mut flipped = good_pack.clone();
        let mid = flipped.len() / 2;
        flipped[mid] ^= 0xFF;
        fs::write(&pack, &flipped).unwrap();
        let cas = PackCas::open(&dir, "c").unwrap();
        let mut bad = 0;
        for i in 0..20u32 {
            match cas.get(&format!("{i:064x}")) {
                Ok(Some(e)) => assert_eq!(e.1[0].1, vec![i as u8; 200]),
                Ok(None) => {}
                Err(PackError::Corrupt(_)) => bad += 1,
                Err(e) => panic!("{e}"),
            }
        }
        assert!(bad <= 1, "{bad}");
        // a pack cut short: the entries that lay beyond the cut are gone, the rest read
        drop(cas);
        fs::write(&pack, &good_pack[..good_pack.len() / 2]).unwrap();
        fs::write(&idx, &good_idx).unwrap();
        let cas = PackCas::open(&dir, "c").unwrap();
        assert!(!cas.is_empty() && cas.len() < 20);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn forty_thousand_inserts_write_a_linear_number_of_bytes() {
        let dir = tmpdir("40k");
        let cas = PackCas::open(&dir, "c").unwrap();
        let n = 40_000u64;
        for i in 0..n {
            let d = format!("{i:064x}");
            cas.put(
                &d,
                &meta(),
                &[(
                    format!("{i}_b.metal"),
                    format!("float x{i};\n").into_bytes(),
                )],
            )
            .unwrap();
        }
        assert_eq!(cas.len() as u64, n);
        let (pack, idx) = cas.bytes_written();
        // one ~100-byte index record per insert: 4 MB, not the ~70 GB of rewriting the whole index each time
        assert!(idx <= n * 120, "index bytes written: {idx}");
        assert!(pack <= n * 400, "pack bytes written: {pack}");
        eprintln!(
            "40k inserts: pack {pack} B, index {idx} B (quadratic rewriting would be ~{} B)",
            n * n / 2 * 88
        );
        drop(cas);
        let cas = PackCas::open(&dir, "c").unwrap();
        assert!(!cas.was_rebuilt());
        assert_eq!(cas.len() as u64, n);
        assert_eq!(
            cas.bytes_written().1,
            0,
            "a clean index is not rewritten on open"
        );
        let got = cas.get(&format!("{:064x}", 31_337)).unwrap().unwrap();
        assert_eq!(got.1[0].1, b"float x31337;\n".to_vec());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn concurrent_inserts_and_reads_agree() {
        let dir = tmpdir("conc");
        let cas = PackCas::open(&dir, "c").unwrap();
        std::thread::scope(|s| {
            for t in 0..4u32 {
                let cas = &cas;
                s.spawn(move || {
                    for i in 0..500u32 {
                        let k = t * 1000 + i;
                        let d = format!("{k:064x}");
                        cas.put(&d, &meta(), &[("f".into(), k.to_le_bytes().to_vec())])
                            .unwrap();
                        assert_eq!(
                            cas.get(&d).unwrap().unwrap().1[0].1,
                            k.to_le_bytes().to_vec()
                        );
                    }
                });
            }
        });
        assert_eq!(cas.len(), 2000);
        drop(cas);
        let cas = PackCas::open(&dir, "c").unwrap();
        assert!(!cas.was_rebuilt());
        assert_eq!(cas.len(), 2000);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn touches_survive_a_restart_and_decide_what_compaction_keeps() {
        let dir = tmpdir("touch");
        let cas = PackCas::open(&dir, "c").unwrap();
        cas.clock.store(1_000, Ordering::Relaxed);
        let ds: Vec<String> = (0..6u32).map(|i| format!("{i:064x}")).collect();
        for d in &ds {
            cas.put(d, &meta(), &[("f".into(), vec![1u8; 4000])])
                .unwrap();
        }
        // a later build uses entries 1 and 4
        cas.clock.store(5_000, Ordering::Relaxed);
        cas.get(&ds[1]).unwrap().unwrap();
        cas.get(&ds[4]).unwrap().unwrap();
        drop(cas); // flushes the touches
        let cas = PackCas::open(&dir, "c").unwrap();
        assert!(!cas.was_rebuilt());
        assert_eq!(cas.last_touch(&ds[1]), Some(5_000));
        assert_eq!(cas.last_touch(&ds[4]), Some(5_000));
        assert_eq!(cas.last_touch(&ds[0]), Some(1_000));
        // the pack is cut to two records' worth: the two touched ones stay
        let rec = cas.bytes_on_disk() / 6;
        let (dropped, _) = cas.compact(rec * 2 + rec / 2).unwrap();
        assert_eq!(dropped, 4);
        assert!(cas.get(&ds[1]).unwrap().is_some() && cas.get(&ds[4]).unwrap().is_some());
        assert!(cas.get(&ds[0]).unwrap().is_none());
        drop(cas);
        let cas = PackCas::open(&dir, "c").unwrap();
        assert_eq!(cas.len(), 2);
        assert!(!cas.was_rebuilt());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_limit_bounds_the_pack_while_inserting() {
        let dir = tmpdir("limit");
        let cas = PackCas::open(&dir, "c").unwrap();
        // incompressible payloads of ~2 KB: every record is about the same size
        let payload = |i: u32| -> Vec<u8> {
            let mut x = i.wrapping_mul(2654435761).wrapping_add(1);
            (0..2000)
                .map(|_| {
                    x ^= x << 13;
                    x ^= x >> 17;
                    x ^= x << 5;
                    x as u8
                })
                .collect()
        };
        let limit = 100_000u64;
        cas.set_limit(limit);
        for i in 0..400u32 {
            cas.put(&format!("{i:064x}"), &meta(), &[("f".into(), payload(i))])
                .unwrap();
            assert!(
                cas.bytes_on_disk() <= limit + limit / 4 + 4096,
                "pack grew to {}",
                cas.bytes_on_disk()
            );
        }
        assert!(cas.compactions() >= 1);
        // the newest entries are the ones kept, and they read back whole
        let last = format!("{:064x}", 399);
        assert_eq!(cas.get(&last).unwrap().unwrap().1[0].1, payload(399));
        assert!(cas.get(&format!("{:064x}", 0)).unwrap().is_none());
        drop(cas);
        // a smaller limit on the next open: the end of the build compacts
        let cas = PackCas::open(&dir, "c").unwrap();
        cas.set_limit(20_000);
        cas.compact_if_over_limit().unwrap();
        assert!(cas.bytes_on_disk() <= 20_000 + 4096);
        assert!(cas.get(&last).unwrap().is_some());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_reader_survives_a_compaction_that_moves_its_entry() {
        let dir = tmpdir("race");
        let cas = PackCas::open(&dir, "c").unwrap();
        for i in 0..50u32 {
            cas.put(
                &format!("{i:064x}"),
                &meta(),
                &[("f".into(), vec![i as u8; 3000])],
            )
            .unwrap();
        }
        let stop = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|s| {
            s.spawn(|| {
                while !stop.load(Ordering::Relaxed) {
                    for i in 0..50u32 {
                        if let Ok(Some(e)) = cas.get(&format!("{i:064x}")) {
                            assert_eq!(e.1[0].1, vec![i as u8; 3000]);
                        }
                    }
                }
            });
            for round in 0..20 {
                let _ = cas.compact(cas.bytes_on_disk().saturating_sub(1).max(1));
                for i in 0..5u32 {
                    let k = 1000 + round * 5 + i;
                    cas.put(
                        &format!("{k:064x}"),
                        &meta(),
                        &[("f".into(), vec![k as u8; 3000])],
                    )
                    .unwrap();
                }
            }
            stop.store(true, Ordering::Relaxed);
        });
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_oversized_entry_is_a_typed_error() {
        let dir = tmpdir("big");
        let cas = PackCas::open(&dir, "c").unwrap();
        let r = cas.put(
            &"d".repeat(64),
            &meta(),
            &[("f".into(), vec![0u8; MAX_ENTRY_BYTES + 1])],
        );
        assert!(matches!(r, Err(PackError::TooLarge(_))));
        assert!(cas.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pinned_entries_survive_compact() {
        let dir = tmpdir("pin");
        let cas = PackCas::open(&dir, "c").unwrap();
        let payload = |i: u32| -> Vec<u8> {
            let mut x = i.wrapping_mul(2654435761).wrapping_add(1);
            (0..3000)
                .map(|_| {
                    x ^= x << 13;
                    x ^= x >> 17;
                    x ^= x << 5;
                    x as u8
                })
                .collect()
        };
        let old_pinned = format!("{:064x}", 0);
        cas.clock.store(100, Ordering::Relaxed);
        cas.put(&old_pinned, &meta(), &[("f".into(), payload(0))])
            .unwrap();
        cas.pin(&old_pinned);

        for i in 1..20u32 {
            cas.clock.store(100 + i as u64, Ordering::Relaxed);
            cas.put(&format!("{i:064x}"), &meta(), &[("f".into(), payload(i))])
                .unwrap();
        }
        // Compact down to a tight limit where oldest unpinned entries must be evicted.
        cas.compact(10_000).unwrap();
        assert_eq!(
            cas.get(&old_pinned).unwrap().unwrap().1[0].1,
            payload(0),
            "pinned oldest entry must survive compact"
        );
        assert!(
            cas.get(&format!("{:064x}", 1)).unwrap().is_none(),
            "unpinned old entry should be evicted"
        );

        // Once unpinned, compact to a smaller limit can evict it.
        cas.clear_pins();
        cas.compact(5_000).unwrap();
        assert!(
            cas.get(&old_pinned).unwrap().is_none(),
            "unpinned entry should be evicted on subsequent compact"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn put_pinned_survives_auto_compact_and_skips_useless_rewrites() {
        let dir = tmpdir("put-pinned");
        let cas = PackCas::open(&dir, "c").unwrap();
        let payload = |i: u32| -> Vec<u8> {
            let mut x = i.wrapping_mul(2654435761).wrapping_add(7);
            (0..3000)
                .map(|_| {
                    x ^= x << 13;
                    x ^= x >> 17;
                    x ^= x << 5;
                    x as u8
                })
                .collect()
        };
        // Limit smaller than two entries: every subsequent put_pinned is over limit + limit/4.
        cas.set_limit(4_000);
        for i in 0..8u32 {
            cas.clock.store(100 + i as u64, Ordering::Relaxed);
            let d = format!("{i:064x}");
            cas.put_pinned(&d, &meta(), &[("f".into(), payload(i))])
                .unwrap();
            assert!(
                cas.get_and_pin(&d).unwrap().is_some(),
                "freshly put_pinned entry {i} must never be evicted by its own auto-compact"
            );
        }
        assert_eq!(
            cas.compactions(),
            0,
            "when all entries are pinned and nothing is evictable, compact must exit early without rewriting the pack"
        );
        assert_eq!(cas.len(), 8);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_index_that_cannot_be_removed_stops_the_compaction() {
        let dir = tmpdir("idx-inval");
        let cas = PackCas::open(&dir, "c").unwrap();
        let payload = |i: u32| -> Vec<u8> {
            let mut x = i.wrapping_mul(1664525).wrapping_add(1013904223);
            (0..3000)
                .map(|_| {
                    x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                    (x >> 24) as u8
                })
                .collect()
        };
        for i in 0..4u32 {
            cas.clock.store(100 + i as u64, Ordering::Relaxed);
            cas.put(&format!("{i:064x}"), &meta(), &[("f".into(), payload(i))])
                .unwrap();
        }
        // Neither the old index can be removed nor a new one written: a non-empty directory is in its place. The pack stays as it was.
        fs::remove_file(&cas.idx_path).unwrap();
        fs::create_dir(&cas.idx_path).unwrap();
        fs::write(cas.idx_path.join("block"), b"x").unwrap();
        let err = cas.compact(4_000);
        assert!(
            err.is_err(),
            "an index that cannot be removed stops the compaction"
        );
        assert_eq!(cas.len(), 4);
        assert!(!cas.pack_path.with_extension("pack.tmp").exists());
        assert!(
            cas.inner.lock().unwrap().idx.is_none(),
            "the append handle goes with the index"
        );
        // Removing the obstruction lets flush() rewrite the clean index from in-memory entries.
        fs::remove_dir_all(&cas.idx_path).unwrap();
        cas.flush().unwrap();
        assert!(cas.inner.lock().unwrap().idx.is_some());
        drop(cas);
        let reopened = PackCas::open(&dir, "c").unwrap();
        assert!(
            !reopened.was_rebuilt(),
            "reopened pack should trust the rewritten index"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// A kill (or a full drive) after the compacted pack took the old one's place and before its index is written: the index of the old pack must not be read against the new one
    #[test]
    fn a_kill_between_the_compacted_pack_and_its_index_leaves_no_stale_index() {
        let dir = tmpdir("compact-kill");
        let cas = PackCas::open(&dir, "c").unwrap();
        let payload = |i: u32| -> Vec<u8> {
            let mut x = i.wrapping_mul(1664525).wrapping_add(1013904223);
            (0..3000)
                .map(|_| {
                    x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                    (x >> 24) as u8
                })
                .collect()
        };
        for i in 0..6u32 {
            cas.clock.store(100 + i as u64, Ordering::Relaxed);
            cas.put(&format!("{i:064x}"), &meta(), &[("f".into(), payload(i))])
                .unwrap();
            if i == 1 {
                cas.inner.lock().unwrap().idx = None; // the index log stops at two entries: it stays shorter than the compacted pack
            }
        }
        let old_index = fs::read(&cas.idx_path).unwrap();
        // the new index cannot be written: a folder is where its temporary file goes
        let mut tmp = cas.idx_path.as_os_str().to_owned();
        tmp.push(crate::cache::tmp_suffix());
        fs::create_dir(PathBuf::from(tmp)).unwrap();
        assert!(cas.compact(16_000).is_err());
        assert!(
            !cas.idx_path.exists(),
            "the old index went before the old pack"
        );
        let whole = |c: &PackCas| {
            assert_eq!(c.len(), 5, "the oldest entry was dropped, no other");
            for i in 1..6u32 {
                let (_, files) = c.get(&format!("{i:064x}")).unwrap().unwrap();
                assert_eq!(files[0].1, payload(i));
            }
        };
        whole(&cas); // the running build reads the new pack at the new offsets
        // what a kill at this point leaves on the drive, and what one left before the index went first
        for stale in [None, Some(old_index)] {
            let after = tmpdir("compact-kill-after");
            fs::copy(&cas.pack_path, after.join("cas-c.pack")).unwrap();
            if let Some(idx) = stale {
                fs::write(after.join("cas-c.idx"), idx).unwrap();
            }
            let back = PackCas::open(&after, "c").unwrap();
            assert!(back.was_rebuilt());
            whole(&back);
            drop(back);
            assert!(!PackCas::open(&after, "c").unwrap().was_rebuilt());
            let _ = fs::remove_dir_all(&after);
        }
        drop(cas);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn delta_export_sends_only_missing_digests_and_imports_cleanly() {
        let dir_a = tmpdir("delta-a");
        let dir_b = tmpdir("delta-b");
        let cas_a = PackCas::open(&dir_a, "chain1").unwrap();
        let cas_b = PackCas::open(&dir_b, "chain1").unwrap();

        for i in 0..4u32 {
            let d = format!("{i:064x}");
            cas_a
                .put(
                    &d,
                    &meta(),
                    &[("shader.metal".into(), format!("s{i}").into_bytes())],
                )
                .unwrap();
        }
        // Device B already has shaders 0 and 1.
        for i in 0..2u32 {
            let d = format!("{i:064x}");
            cas_b
                .put(
                    &d,
                    &meta(),
                    &[("shader.metal".into(), format!("s{i}").into_bytes())],
                )
                .unwrap();
        }

        let b_known: HashSet<String> = cas_b.digests().into_iter().collect();
        let delta_file = dir_a.join("delta.pack");
        let exp = cas_a.export_delta(&b_known, &delta_file).unwrap();
        assert_eq!(exp.exported_entries, 2);
        assert_eq!(exp.skipped_entries, 2);
        assert!(exp.bytes > 0);

        let imp = cas_b.import_delta(&delta_file).unwrap();
        assert_eq!(imp.imported_entries, 2);
        assert_eq!(imp.skipped_existing, 0);
        assert_eq!(cas_b.digests(), cas_a.digests());

        // Re-importing the same delta is a clean no-op.
        let imp2 = cas_b.import_delta(&delta_file).unwrap();
        assert_eq!(imp2.imported_entries, 0);
        assert_eq!(imp2.skipped_existing, 2);

        // Decoded content matches byte for byte.
        let (_, files) = cas_b.get(&format!("{:064x}", 3u32)).unwrap().unwrap();
        assert_eq!(files[0].1, b"s3");

        let _ = fs::remove_dir_all(&dir_a);
        let _ = fs::remove_dir_all(&dir_b);
    }

    #[test]
    fn delta_import_writes_at_end_offset_over_a_partial_tail() {
        let dir_a = tmpdir("delta-tail-a");
        let dir_b = tmpdir("delta-tail-b");
        let cas_a = PackCas::open(&dir_a, "chain1").unwrap();
        for i in 0..3u32 {
            let d = format!("{i:064x}");
            cas_a
                .put(
                    &d,
                    &meta(),
                    &[("shader.metal".into(), format!("s{i}").into_bytes())],
                )
                .unwrap();
        }
        let delta_file = dir_a.join("delta.pack");
        cas_a.export_delta(&HashSet::new(), &delta_file).unwrap();

        let cas_b = PackCas::open(&dir_b, "chain1").unwrap();
        let d9 = format!("{:064x}", 9u32);
        cas_b
            .put(&d9, &meta(), &[("own.metal".into(), b"own".to_vec())])
            .unwrap();
        // a `put` whose write failed half-way (ENOSPC): bytes past `end_offset`, which is unchanged
        let mut w = OpenOptions::new()
            .append(true)
            .open(dir_b.join("cas-chain1.pack"))
            .unwrap();
        w.write_all(b"DMSBCASP\x01\x00\x00\x00partial").unwrap();
        drop(w);

        let imp = cas_b.import_delta(&delta_file).unwrap();
        assert_eq!(imp.imported_entries, 3);
        for i in 0..3u32 {
            let (_, files) = cas_b.get(&format!("{i:064x}")).unwrap().unwrap();
            assert_eq!(files[0].1, format!("s{i}").into_bytes());
        }
        // the next insert must not overwrite an imported record
        let d8 = format!("{:064x}", 8u32);
        cas_b
            .put(&d8, &meta(), &[("next.metal".into(), b"next".to_vec())])
            .unwrap();
        drop(cas_b);

        let reopened = PackCas::open(&dir_b, "chain1").unwrap();
        assert_eq!(reopened.len(), 5);
        for i in 0..3u32 {
            let (_, files) = reopened.get(&format!("{i:064x}")).unwrap().unwrap();
            assert_eq!(files[0].1, format!("s{i}").into_bytes());
        }
        assert_eq!(reopened.get(&d8).unwrap().unwrap().1[0].1, b"next");
        assert_eq!(reopened.get(&d9).unwrap().unwrap().1[0].1, b"own");
        let _ = fs::remove_dir_all(&dir_a);
        let _ = fs::remove_dir_all(&dir_b);
    }

    #[test]
    fn delta_import_compacts_past_the_limit() {
        let dir_a = tmpdir("delta-limit-a");
        let dir_b = tmpdir("delta-limit-b");
        let cas_a = PackCas::open(&dir_a, "chain1").unwrap();
        for i in 0..20u32 {
            let d = format!("{i:064x}");
            let body: Vec<u8> = (0..4096u32)
                .map(|j| (j.wrapping_mul(2654435761).wrapping_add(i) >> 13) as u8)
                .collect();
            cas_a.put(&d, &meta(), &[("s.metal".into(), body)]).unwrap();
        }
        let delta_file = dir_a.join("delta.pack");
        let exp = cas_a.export_delta(&HashSet::new(), &delta_file).unwrap();
        let cas_b = PackCas::open(&dir_b, "chain1").unwrap();
        let limit = exp.bytes / 4;
        cas_b.set_limit(limit);
        cas_b.import_delta(&delta_file).unwrap();
        assert!(cas_b.bytes_on_disk() <= limit + limit / 4);
        assert!(cas_b.compactions() > 0 && cas_b.len() < 20);
        let _ = fs::remove_dir_all(&dir_a);
        let _ = fs::remove_dir_all(&dir_b);
    }

    #[test]
    fn delta_import_rejects_corrupt_record_without_corrupting_existing_pack() {
        let dir = tmpdir("delta-corrupt");
        let cas = PackCas::open(&dir, "chain1").unwrap();
        let d0 = format!("{:064x}", 10u32);
        cas.put(&d0, &meta(), &[("ok.metal".into(), b"good".to_vec())])
            .unwrap();

        let bad_delta = dir.join("bad.pack");
        fs::write(
            &bad_delta,
            b"DMSBCASP\x01\x00\x00\x00\x04\x00abcd\x05\x00\x00\x00\x00\x00\x00\x00corru",
        )
        .unwrap();
        assert!(cas.import_delta(&bad_delta).is_err());
        assert_eq!(cas.len(), 1);
        assert!(cas.get(&d0).unwrap().is_some());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_full_pack_is_not_rewritten_at_each_build() {
        let dir = tmpdir("full-pack");
        let body: Vec<u8> = (0..2000u32)
            .map(|j| (j.wrapping_mul(2654435761) >> 13) as u8)
            .collect();
        {
            let cas = PackCas::open(&dir, "c").unwrap();
            cas.set_compress(false);
            for i in 0..10u32 {
                cas.put(&format!("{i:064x}"), &meta(), &[("f".into(), body.clone())])
                    .unwrap();
            }
        }
        let cas = PackCas::open(&dir, "c").unwrap();
        let size = cas.bytes_on_disk();
        // past the limit by less than a quarter: kept as it is, at the open and at the end of the build
        cas.set_limit(size * 9 / 10);
        cas.clear_pins();
        cas.compact_if_over_limit().unwrap();
        assert_eq!((cas.compactions(), cas.len()), (0, 10));
        // past it by more: cut back to the limit, once
        cas.set_limit(size / 2);
        assert_eq!(
            (cas.compactions(), cas.len()),
            (0, 10),
            "not by the limit alone"
        );
        cas.compact_if_over_limit().unwrap();
        assert_eq!(cas.compactions(), 1);
        cas.compact_if_over_limit().unwrap();
        assert_eq!(cas.compactions(), 1);
        assert!(cas.bytes_on_disk() <= size / 2);
        let _ = fs::remove_dir_all(&dir);
    }

    /// C2-C-1.32: a compaction that fails (a full drive; here a folder where its copy goes) is not started again by every insert that follows
    #[test]
    fn a_failed_compaction_waits_for_a_quarter_of_the_limit() {
        let dir = tmpdir("failed-compaction");
        let cas = PackCas::open(&dir, "c").unwrap();
        cas.set_compress(false);
        let limit = 10_000u64;
        cas.set_limit(limit);
        fs::create_dir_all(dir.join("cas-c.pack.tmp")).unwrap();
        let put = |i: u32| {
            cas.put(
                &format!("{i:064x}"),
                &meta(),
                &[("f".into(), vec![i as u8; 1000])],
            )
            .unwrap();
            let st = cas.inner.lock().unwrap();
            (st.end_offset, st.next_compact_at)
        };
        // the first insert past the limit by a quarter tries, fails, and says when the next try is
        let mut i = 0;
        let (end, next) = loop {
            let r = put(i);
            i += 1;
            if r.0 > limit + limit / 4 {
                break r;
            }
        };
        assert_eq!(next, end + limit / 4);
        assert!(cas.compact_failed.load(Ordering::Relaxed));
        assert_eq!(
            put(i),
            (end + (end / u64::from(i)), next),
            "not tried again"
        );
        assert_eq!((cas.compactions(), cas.len()), (0, i as usize + 1));
        // room again: the next try is the one that was put off, and nothing was lost meanwhile
        fs::remove_dir(dir.join("cas-c.pack.tmp")).unwrap();
        while cas.compactions() == 0 {
            i += 1;
            assert!(i < 40);
            let (end, _) = put(i);
            assert!(end <= next || cas.compactions() == 1);
        }
        assert!(cas.bytes_on_disk() <= limit);
        assert!(cas.get(&format!("{i:064x}")).unwrap().is_some());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pinned_pack_advances_next_compact_at_and_resets_on_clear_pins() {
        let dir = tmpdir("next-compact-at");
        let cas = PackCas::open(&dir, "chain1").unwrap();
        let limit = 1024u64;
        cas.set_limit(limit);
        assert_eq!(
            cas.inner.lock().unwrap().next_compact_at,
            limit.saturating_add(limit / 4)
        );
        // Insert pinned entries until we pass limit + limit / 4
        for i in 0..8u32 {
            let d = format!("{i:064x}");
            let body: Vec<u8> = (0..512u32)
                .map(|j| (j.wrapping_mul(2654435761).wrapping_add(i) >> 13) as u8)
                .collect();
            cas.put_pinned(&d, &meta(), &[("s.metal".into(), body)])
                .unwrap();
        }
        {
            let st = cas.inner.lock().unwrap();
            assert!(st.end_offset > limit + limit / 4);
            assert!(
                st.next_compact_at >= st.end_offset,
                "next_compact_at ({}) should advance past end_offset ({}) when all entries are pinned",
                st.next_compact_at,
                st.end_offset
            );
        }
        assert_eq!(cas.compactions(), 0);
        cas.clear_pins();
        assert_eq!(
            cas.inner.lock().unwrap().next_compact_at,
            limit.saturating_add(limit / 4)
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn get_header_and_pin_verifies_and_pins_without_payload_copies() {
        let dir = tmpdir("header-and-pin");
        let cas = PackCas::open(&dir, "chain1").unwrap();
        let d = format!("{:064x}", 42u32);
        let files = vec![
            ("a.metal".to_string(), b"hello".to_vec()),
            ("b.json".to_string(), b"world!!!".to_vec()),
        ];
        cas.put(&d, &meta(), &files).unwrap();
        let (m, tbl) = cas.get_header_and_pin(&d).unwrap().unwrap();
        assert_eq!(m.c1, meta().c1);
        assert_eq!(m.cb, meta().cb);
        assert_eq!(
            tbl,
            vec![("a.metal".to_string(), 0, 5), ("b.json".to_string(), 5, 8),]
        );
        assert!(cas.inner.lock().unwrap().pinned.contains(&pin_key(&d)));
        let _ = fs::remove_dir_all(&dir);
    }
}
