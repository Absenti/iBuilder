//! The translation cache and the staging store of one build: a content-addressed folder, one file per finished shader.
//!
//! **Why not the engine's SQLite store.** `shader_cache.py` keeps every output of every shader in one database (`cas-<chain>.db`) that its key hashes the engine's own source text into
//! (`dmsh_build.CODE_FP`), so no key written here can equal one of the Python's; the outputs are what has to be identical, and they are proven so by the tests, not the keys. This store
//! needs no SQLite, no lock and no daemon:
//!
//! * **Entry** `<cas>/cas-<chain>.dmsb/<hh>/<digest>`: a container (below) of what the shader's `finish` produced, under its final library names, plus the facts the build takes from them
//!   (the tables' rows, the stage). `<digest>` is the sha256 of everything the outputs depend on (`key::digest`). Entries are immutable: written to a temporary name beside the entry and renamed
//!   into place (atomic on every filesystem the app runs on), so a reader sees a whole entry or none, two builds that make the same entry make the same bytes, and a kill leaves only a stray
//!   `.tmp` file (removed by the next build's sweep).
//! * **Prune-safe**: a build never trusts that an entry it has seen is still there. A hit is **hard-linked into the build's own stage folder** when it is looked up (so another build or the
//!   app's cache limit deleting the entry cannot take the bytes away from this build: unlink only drops a name), and the final library is composed from the stage folder. A filesystem
//!   without hard links falls back to reading the entry in place, and a vanished entry then is the one error the build reports (rerun: the entries that remain are hits).
//! * **Concurrency-safe**: two builds (a live translation during a game, the stage 3 build) can share a cache folder: nothing is updated in place.
//! * **Other chains** (`cas-<other>.dmsb`) can never hit (the chain is in the digest): `sweep_other_chains` removes them, as the pipeline's `shader_cache_folder` does for the
//!   engine's `cas-<other>.db` files.
//!
//! * **The previous library** (speed-up B6): a rebuild of a game whose library is stale (a game update, a DLC change, a re-split) keeps the old library aside at
//!   `<out_dir>/prev/b-<chain>.img` with its digests table (`library::digests_path`). `Store::open` finds it there by convention (the stage folder is `<out_dir>/_work/stage`), and a
//!   lookup the cache misses is served from the old image (`Stored::path` is the old image, the files' ranges are inside it): an unchanged shader is not translated again, and its bytes
//!   are the ones the digest promises, so the new image is the one a build without the old library makes. The counts are left in `<out_dir>/prev/reuse.tsv` when the store goes.
//!
//! * **A cache that is kept** (`Store::keep`, the pipeline's `shader_cache_keep=1`): the entries are written plain and linked to the stage entry as always (the drive's peak during
//!   the build is the same), and once the library is composed `pack_pending` **packs** them (`DMSBCAS2`: the same header, the files' bytes as one zstd frame, about a seventh of their size
//!   for Metal source) in place; a lookup that hits a packed entry **unpacks it into the stage folder** as a plain entry (the library is composed from the stage as always, so the image is
//!   the same bytes), and every hit touches the entry's modification time: `ibuilder_pipeline::shaderpack::prune_lru` then
//!   removes the least recently used entries to bring the folder under its limit. Packed and plain entries read the same; a plain one is never rewritten. The digests, and so every key, are untouched.
//!
//! Container (all integers little endian): `"DMSBCAS1"`, `u32 meta_len`, `meta` (JSON), `u32 count`, `count` x (`u16 name_len`, `name`, `u64 data_len`), then the files' bytes in that order.
//! The header is a few hundred bytes: a lookup reads it alone and knows every file's offset and size.
use serde_json::{Value, json};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

pub const MAGIC: &[u8; 8] = b"DMSBCAS1";
/// A packed entry: `"DMSBCAS2"`, `u32 meta_len`, `meta`, `u32 count`, `count` x (`u16 name_len`, `name`, `u64 data_len`), then ONE zstd frame of the files' bytes in that order
pub const MAGIC_PACKED: &[u8; 8] = b"DMSBCAS2";
/// zstd level of packed entries: level 1 packs Metal source about 6.8 times at hundreds of MB/s a thread (level 3: 6.5 times, slower)
const PACK_LEVEL: i32 = 1;
/// the largest unpacked entry a packed one may claim (a damaged length must not allocate more)
const PACK_MAX: usize = 1 << 30;

/// What the build keeps of a shader besides its files: the tables' rows (computed once, from the final files) and whether they were computed
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Meta {
    /// the `.metal` names `c1_guard` does not prove bounded
    pub c1: Vec<String>,
    /// `cb_extent`'s row `key\ttokens` for the shader's `_b.json`, if it has one
    pub cb: Option<(String, String)>,
    /// whether `c1` / `cb` were computed (a build with `tables=false` does not)
    pub tables: bool,
    /// the `user(locnN)` numbers of the shader's MSL (what `vs_pad` of a paired vertex shader reads of a pixel shader)
    pub locs: Vec<u32>,
}

impl Meta {
    pub(crate) fn to_json(&self) -> Vec<u8> {
        let cb = match &self.cb {
            Some((k, t)) => json!([k, t]),
            None => Value::Null,
        };
        json!({"tables": self.tables, "c1": self.c1, "cb": cb, "locs": self.locs})
            .to_string()
            .into_bytes()
    }
    pub(crate) fn from_json(b: &[u8]) -> Option<Meta> {
        let v: Value = serde_json::from_slice(b).ok()?;
        let c1 = v
            .get("c1")?
            .as_array()?
            .iter()
            .map(|x| x.as_str().map(str::to_string))
            .collect::<Option<Vec<_>>>()?;
        let cb = match v.get("cb")? {
            Value::Null => None,
            Value::Array(a) if a.len() == 2 => {
                Some((a[0].as_str()?.to_string(), a[1].as_str()?.to_string()))
            }
            _ => return None,
        };
        let locs = v
            .get("locs")?
            .as_array()?
            .iter()
            .map(|x| x.as_u64().map(|n| n as u32))
            .collect::<Option<Vec<_>>>()?;
        Some(Meta {
            c1,
            cb,
            tables: v.get("tables")?.as_bool()?,
            locs,
        })
    }
}

/// An entry on disk: where it is and where each file lies in it
#[derive(Clone, Debug)]
pub struct Stored {
    pub path: PathBuf,
    pub meta: Meta,
    /// name, offset in the container, length
    pub files: Vec<(String, u64, u64)>,
    /// `path` is a packed entry (`DMSBCAS2`): the offsets are into the unpacked bytes (the files one after the other), not into the file
    pub packed: bool,
    /// When served directly from `PackCas`, holds `(pack, digest)` so no `_work/stage/<digest>` file is needed.
    pub pack_cas: Option<(Arc<crate::packcas::PackCas>, String)>,
    /// False when committed with `cacheable = false` (`.nc` stage entry); must not be recorded in `precomputed_origins`.
    pub cacheable: bool,
}

impl Stored {
    pub fn total_bytes(&self) -> u64 {
        self.files.iter().map(|f| f.2).sum()
    }

    /// one file's bytes (`None`: the name is not in the entry); an I/O error is the entry vanishing or damaged
    pub fn read(&self, name: &str) -> Option<std::io::Result<Vec<u8>>> {
        let (_, off, len) = self.files.iter().find(|f| f.0 == name)?;
        if let Some((pack, digest)) = &self.pack_cas {
            let res = pack
                .get(digest)
                .map_err(std::io::Error::from)
                .and_then(|opt| {
                    let (_, files) = opt.ok_or_else(|| {
                        std::io::Error::new(std::io::ErrorKind::NotFound, "pack entry missing")
                    })?;
                    files
                        .into_iter()
                        .find(|(n, _)| n == name)
                        .map(|(_, data)| data)
                        .ok_or_else(|| {
                            std::io::Error::new(
                                std::io::ErrorKind::NotFound,
                                "file missing in pack entry",
                            )
                        })
                });
            return Some(res);
        }
        if self.packed {
            return Some(
                read_unpacked(&self.path)
                    .map(|raw| raw[*off as usize..(*off + *len) as usize].to_vec()),
            );
        }
        let go = || -> std::io::Result<Vec<u8>> {
            let f = File::open(&self.path)?;
            let mut v = vec![0u8; *len as usize];
            f.read_exact_at(&mut v, *off)?;
            ibuilder_libpack::plain(v) // a file of an earlier library may lie compressed in it
        };
        Some(go())
    }

    /// every file, in the entry's order
    pub fn read_all(&self) -> std::io::Result<Vec<(String, Vec<u8>)>> {
        if let Some((pack, digest)) = &self.pack_cas {
            let (_, files) = pack
                .get(digest)
                .map_err(std::io::Error::from)?
                .ok_or_else(|| {
                    std::io::Error::new(std::io::ErrorKind::NotFound, "pack entry missing")
                })?;
            return Ok(files);
        }
        if self.packed {
            let raw = read_unpacked(&self.path)?;
            return Ok(self
                .files
                .iter()
                .map(|(n, off, len)| {
                    (
                        n.clone(),
                        raw[*off as usize..(*off + *len) as usize].to_vec(),
                    )
                })
                .collect());
        }
        let f = File::open(&self.path)?;
        let mut out = Vec::with_capacity(self.files.len());
        for (n, off, len) in &self.files {
            let mut v = vec![0u8; *len as usize];
            f.read_exact_at(&mut v, *off)?;
            out.push((n.clone(), ibuilder_libpack::plain(v)?));
        }
        Ok(out)
    }
}

/// The container's bytes
pub fn encode(meta: &Meta, files: &[(String, Vec<u8>)]) -> Vec<u8> {
    let m = meta.to_json();
    let mut out = Vec::with_capacity(
        32 + m.len()
            + files
                .iter()
                .map(|f| f.0.len() + 10 + f.1.len())
                .sum::<usize>(),
    );
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&(m.len() as u32).to_le_bytes());
    out.extend_from_slice(&m);
    out.extend_from_slice(&(files.len() as u32).to_le_bytes());
    for (n, d) in files {
        out.extend_from_slice(&(n.len() as u16).to_le_bytes());
        out.extend_from_slice(n.as_bytes());
        out.extend_from_slice(&(d.len() as u64).to_le_bytes());
    }
    for (_, d) in files {
        out.extend_from_slice(d);
    }
    out
}

/// One zstd frame of `raw`, with its content checksum (a damaged packed entry is a miss, never other bytes than were written)
pub fn pack_frame(raw: &[u8]) -> std::io::Result<Vec<u8>> {
    use std::cell::RefCell;
    thread_local! {
        static COMP: RefCell<Option<zstd::bulk::Compressor<'static>>> = const { RefCell::new(None) };
    }
    COMP.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.is_none() {
            let mut c = zstd::bulk::Compressor::new(PACK_LEVEL)?;
            c.include_checksum(true)?;
            *slot = Some(c);
        }
        slot.as_mut().unwrap().compress(raw)
    })
}

/// Decompresses one zstd frame up to `cap` bytes, reusing a thread-local `Decompressor`.
pub fn unpack_frame(comp: &[u8], cap: usize) -> std::io::Result<Vec<u8>> {
    use std::cell::RefCell;
    thread_local! {
        static DECOMP: RefCell<Option<zstd::bulk::Decompressor<'static>>> = const { RefCell::new(None) };
    }
    DECOMP.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.is_none() {
            *slot = Some(zstd::bulk::Decompressor::new()?);
        }
        slot.as_mut().unwrap().decompress(comp, cap)
    })
}

/// A packed entry's bytes (`DMSBCAS2`)
pub fn encode_packed(meta: &Meta, files: &[(String, Vec<u8>)]) -> std::io::Result<Vec<u8>> {
    let m = meta.to_json();
    let mut raw = Vec::with_capacity(files.iter().map(|f| f.1.len()).sum());
    for (_, d) in files {
        raw.extend_from_slice(d);
    }
    let comp = pack_frame(&raw)?;
    let mut out = Vec::with_capacity(
        32 + m.len() + comp.len() + files.iter().map(|f| f.0.len() + 10).sum::<usize>(),
    );
    out.extend_from_slice(MAGIC_PACKED);
    out.extend_from_slice(&(m.len() as u32).to_le_bytes());
    out.extend_from_slice(&m);
    out.extend_from_slice(&(files.len() as u32).to_le_bytes());
    for (n, d) in files {
        out.extend_from_slice(&(n.len() as u16).to_le_bytes());
        out.extend_from_slice(n.as_bytes());
        out.extend_from_slice(&(d.len() as u64).to_le_bytes());
    }
    out.extend_from_slice(&comp);
    Ok(out)
}

/// Manifest table in a packed cache entry: `(meta, files_with_lengths, concatenated_bytes)`.
pub type PackedManifest = (Meta, Vec<(String, u64)>, Vec<u8>);

/// Decoded packed cache entry: `(meta, named_file_payloads)`.
pub type DecodedPack = (Meta, Vec<(String, Vec<u8>)>);

/// A packed entry unpacked: its meta, its files' names and lengths, and the files' bytes one after the other (`None`: not a packed entry, damaged, truncated, or its frame does not
/// unpack to the length its table says: the frame's checksum is verified)
pub fn unpack_raw(b: &[u8]) -> Option<PackedManifest> {
    if b.len() < 12 || &b[..8] != MAGIC_PACKED {
        return None;
    }
    let mlen = u32::from_le_bytes(b[8..12].try_into().ok()?) as usize;
    let mut p = 12usize;
    let meta = Meta::from_json(b.get(p..p.checked_add(mlen)?)?)?;
    p += mlen;
    let count = u32::from_le_bytes(b.get(p..p + 4)?.try_into().ok()?) as usize;
    p += 4;
    if count > 4096 {
        return None;
    }
    let mut table: Vec<(String, u64)> = Vec::with_capacity(count);
    let mut total = 0usize;
    for _ in 0..count {
        let nl = u16::from_le_bytes(b.get(p..p + 2)?.try_into().ok()?) as usize;
        p += 2;
        let name = std::str::from_utf8(b.get(p..p.checked_add(nl)?)?)
            .ok()?
            .to_string();
        p += nl;
        let dl = u64::from_le_bytes(b.get(p..p + 8)?.try_into().ok()?);
        p += 8;
        total = total
            .checked_add(usize::try_from(dl).ok()?)
            .filter(|t| *t <= PACK_MAX)?;
        table.push((name, dl));
    }
    let raw = unpack_frame(b.get(p..)?, total).ok()?;
    (raw.len() == total).then_some((meta, table, raw))
}

/// A packed entry read back whole (`None`: see [`unpack_raw`])
#[cfg(test)]
pub fn decode_packed(b: &[u8]) -> Option<DecodedPack> {
    let (meta, table, raw) = unpack_raw(b)?;
    let mut files = Vec::with_capacity(table.len());
    let mut at = 0usize;
    for (n, l) in table {
        files.push((n, raw[at..at + l as usize].to_vec()));
        at += l as usize;
    }
    Some((meta, files))
}

/// The files' bytes of a packed entry on disk, one after the other (an error: the entry is gone, damaged or not a packed one)
pub fn read_unpacked(path: &Path) -> std::io::Result<Vec<u8>> {
    let b = fs::read(path)?;
    unpack_raw(&b).map(|r| r.2).ok_or_else(|| {
        std::io::Error::other(format!("{} is not a whole packed entry", path.display()))
    })
}

/// A packed entry's header read from the file's start, its frame left alone (`None`: not a packed entry, or shorter than its header says): meta, names, and the offsets and lengths the
/// files have in the unpacked bytes
pub fn read_packed_header(path: &Path) -> Option<Stored> {
    let file = File::open(path).ok()?;
    let size = file.metadata().ok()?.len();
    let mut f = std::io::BufReader::with_capacity(4096, file);
    let mut head = [0u8; 12];
    f.read_exact(&mut head).ok()?;
    if &head[..8] != MAGIC_PACKED {
        return None;
    }
    let mlen = u32::from_le_bytes(head[8..12].try_into().unwrap()) as usize;
    if 12 + mlen as u64 + 4 > size || mlen > (1 << 24) {
        return None;
    }
    let mut mb = vec![0u8; mlen];
    f.read_exact(&mut mb).ok()?;
    let meta = Meta::from_json(&mb)?;
    let mut cb = [0u8; 4];
    f.read_exact(&mut cb).ok()?;
    let count = u32::from_le_bytes(cb) as usize;
    if count > 4096 {
        return None;
    }
    let (mut hdr, mut off) = (12 + mlen as u64 + 4, 0u64);
    let mut files = Vec::with_capacity(count);
    for _ in 0..count {
        let mut nl = [0u8; 2];
        f.read_exact(&mut nl).ok()?;
        let nl = u16::from_le_bytes(nl) as usize;
        let mut nb = vec![0u8; nl];
        f.read_exact(&mut nb).ok()?;
        let mut dl = [0u8; 8];
        f.read_exact(&mut dl).ok()?;
        let l = u64::from_le_bytes(dl);
        files.push((String::from_utf8(nb).ok()?, off, l));
        off = off.checked_add(l).filter(|o| *o <= PACK_MAX as u64)?;
        hdr += 2 + nl as u64 + 8;
    }
    if hdr >= size {
        return None; // no frame after the header
    }
    Some(Stored {
        path: path.to_path_buf(),
        meta,
        files,
        packed: true,
        pack_cas: None,
        cacheable: true,
    })
}

/// Sets a file's modification time to now (the kept cache's "last used"): a hit makes its entry the newest. A failure is of no consequence (the entry may be pruned earlier)
pub fn touch(path: &Path) {
    if let Ok(f) = fs::OpenOptions::new().write(true).open(path) {
        let _ = f.set_modified(std::time::SystemTime::now());
    }
}

/// `(name, offset, length)` of each file of an entry
type FilesTable = Vec<(String, u64, u64)>;

/// Whether `p` is the file `(dev, ino)` (one `stat`)
fn same_file(p: &Path, id: (u64, u64)) -> bool {
    use std::os::unix::fs::MetadataExt;
    fs::metadata(p).is_ok_and(|m| (m.dev(), m.ino()) == id)
}

/// A packed entry's meta and files table, as `(name, offset, length)` in the unpacked stream: `None` when its frame does not unpack
fn packed_entry(bytes: &[u8]) -> Option<(Meta, FilesTable)> {
    let (meta, table, _) = unpack_raw(bytes)?;
    let mut off = 0u64;
    let files = table
        .into_iter()
        .map(|(n, l)| {
            let f = (n, off, l);
            off += l;
            f
        })
        .collect();
    Some((meta, files))
}

/// Reads and checks an entry's header (`None`: absent, damaged, or shorter than its header says)
pub fn read_header(path: &Path) -> Option<Stored> {
    read_header_id(path).map(|(st, _)| st)
}

/// `read_header` and the identity (device, inode) of the file whose header it read
fn read_header_id(path: &Path) -> Option<(Stored, (u64, u64))> {
    use std::os::unix::fs::MetadataExt;
    let file = File::open(path).ok()?;
    let md = file.metadata().ok()?;
    let (size, id) = (md.len(), (md.dev(), md.ino()));
    // the header is a few small reads: one buffered read of the file's start instead of one system call each
    let mut f = std::io::BufReader::with_capacity(4096, file);
    let mut head = [0u8; 12];
    f.read_exact(&mut head).ok()?;
    if &head[..8] != MAGIC {
        return None;
    }
    let mlen = u32::from_le_bytes(head[8..12].try_into().unwrap()) as usize;
    if 12 + mlen as u64 + 4 > size || mlen > (1 << 24) {
        return None;
    }
    let mut mb = vec![0u8; mlen];
    f.read_exact(&mut mb).ok()?;
    let meta = Meta::from_json(&mb)?;
    let mut cb = [0u8; 4];
    f.read_exact(&mut cb).ok()?;
    let count = u32::from_le_bytes(cb) as usize;
    if count > 4096 {
        return None;
    }
    let mut table: Vec<(String, u64)> = Vec::with_capacity(count);
    let mut hdr = 12 + mlen as u64 + 4;
    for _ in 0..count {
        let mut nl = [0u8; 2];
        f.read_exact(&mut nl).ok()?;
        let nl = u16::from_le_bytes(nl) as usize;
        let mut nb = vec![0u8; nl];
        f.read_exact(&mut nb).ok()?;
        let mut dl = [0u8; 8];
        f.read_exact(&mut dl).ok()?;
        table.push((String::from_utf8(nb).ok()?, u64::from_le_bytes(dl)));
        hdr += 2 + nl as u64 + 8;
    }
    let mut off = hdr;
    let mut files = Vec::with_capacity(count);
    for (n, l) in table {
        files.push((n, off, l));
        off = off.checked_add(l)?;
    }
    if off != size {
        return None; // truncated (or longer than it says): not an entry
    }
    Some((
        Stored {
            path: path.to_path_buf(),
            meta,
            files,
            packed: false,
            pack_cas: None,
            cacheable: true,
        },
        id,
    ))
}

pub(crate) fn tmp_suffix() -> String {
    format!(
        ".tmp-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    )
    .replace(['(', ')'], "")
}

/// Writes `bytes` to `path` whole (a temporary name, then a rename)
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(tmp_suffix());
    let tmp = PathBuf::from(tmp);
    let r = (|| {
        let mut f = File::create(&tmp)?;
        f.write_all(bytes)?;
        f.flush()
    })();
    if let Err(e) = r {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    fs::rename(&tmp, path).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })
}

/// The cache of one chain plus the build's stage folder
pub struct Store {
    /// `<cas>/cas-<chain>.dmsb`
    pub cache: PathBuf,
    /// the build's own folder of entries (hard links to cache entries, or entries that were not cacheable)
    pub stage: PathBuf,
    /// an entry the cache could not take (a full drive): only the shaders cached before that are reused by the next build
    pub cache_full: std::sync::atomic::AtomicBool,
    /// the cache is kept after the build (module doc, "A cache that is kept"): entries are written packed, a hit touches its entry. Set by the caller after `open`; off, nothing is packed
    pub keep: bool,
    /// Optional single-file append-only CAS (`cas-<chain>.pack` + `.idx`) instead of 40k tiny files.
    pack_cas: Option<Arc<crate::packcas::PackCas>>,
    /// the first write error of the single-file cache
    pack_error: std::sync::Mutex<Option<String>>,
    /// digests of plain entries a kept cache packs at the end of the build (`pack_pending`)
    pending: std::sync::Mutex<Vec<String>>,
    /// the previous library of this chain (`<out_dir>/prev`), when one is there and its digests table matches it
    prev: Option<crate::library::Previous>,
    /// `<out_dir>/prev` when a previous library was there (used or not): where the counts go when the store goes
    prev_dir: Option<PathBuf>,
    /// "used", or why the previous library was not
    prev_state: String,
    lookups: AtomicUsize,
    prev_hits: AtomicUsize,
}

/// The folder of the build's out folder that holds the previous library (`<out_dir>/prev/b-<chain>.img` and its digests table)
pub const PREV_DIR: &str = "prev";
/// What a store that found a previous library leaves in `<out_dir>/prev` when it goes: `state`, `entries`, `looked`, `hits` rows (`<name> TAB <value>`)
pub const REUSE_FILE: &str = "reuse.tsv";

impl Drop for Store {
    /// a previous library was there: what it served is left beside it for the pipeline's log (the build's report does not reach the pipeline)
    fn drop(&mut self) {
        let Some(dir) = &self.prev_dir else { return };
        let text = format!(
            "state\t{}\nentries\t{}\nlooked\t{}\nhits\t{}\n",
            self.prev_state,
            self.prev.as_ref().map_or(0, |p| p.len()),
            self.lookups.load(Ordering::Relaxed),
            self.prev_hits.load(Ordering::Relaxed)
        );
        let _ = write_atomic(&dir.join(REUSE_FILE), text.as_bytes());
    }
}

/// Whether an I/O error is a full drive (ENOSPC; EDQUOT, a quota, says the same to the player)
pub fn is_disk_full(e: &std::io::Error) -> bool {
    e.kind() == std::io::ErrorKind::StorageFull
        || e.kind() == std::io::ErrorKind::QuotaExceeded
        || matches!(e.raw_os_error(), Some(28) | Some(69))
}

impl Store {
    pub fn open(cas: &Path, chain: &str, stage: &Path) -> std::io::Result<Store> {
        let cache = cas.join(format!("cas-{chain}.dmsb"));
        fs::create_dir_all(&cache)?;
        let _ = fs::remove_dir_all(stage);
        fs::create_dir_all(stage)?;
        // by convention the stage is `<out_dir>/_work/stage`, and the previous library `<out_dir>/prev/b-<chain>.img`
        let prev_dir = stage
            .parent()
            .and_then(Path::parent)
            .map(|o| o.join(PREV_DIR));
        let prev_img = prev_dir
            .as_ref()
            .map(|d| d.join(format!("b-{chain}.img")))
            .filter(|p| p.is_file());
        let (prev, prev_state) = match &prev_img {
            None => (None, String::new()),
            Some(img) => match crate::library::Previous::open(img) {
                Ok(p) => (Some(p), "used".to_string()),
                Err(why) => (None, format!("not used: {why}")),
            },
        };
        Ok(Store {
            cache,
            stage: stage.to_path_buf(),
            cache_full: std::sync::atomic::AtomicBool::new(false),
            keep: false,
            pack_cas: None,
            pack_error: std::sync::Mutex::new(None),
            pending: std::sync::Mutex::new(Vec::new()),
            prev,
            prev_dir: prev_img.and(prev_dir),
            prev_state,
            lookups: AtomicUsize::new(0),
            prev_hits: AtomicUsize::new(0),
        })
    }

    /// The single-file cache (`cas-<chain>.pack`), bounded to `limit_bytes` (0: unbounded). Returns why it could not be opened (the build goes on with the folder cache)
    pub fn enable_single_file(
        &mut self,
        cas: &Path,
        chain: &str,
        limit_bytes: u64,
    ) -> std::io::Result<()> {
        let p = crate::packcas::PackCas::open(cas, chain)?;
        p.set_limit(limit_bytes);
        p.set_compress(self.keep);
        self.pack_cas = Some(Arc::new(p));
        Ok(())
    }

    /// Whether this is a single-file cache whose records may be written compressed or raw (`compress_pack`): not a kept one, which packs them anyway
    pub fn writes_raw_records(&self) -> bool {
        !self.keep && self.pack_cas.is_some()
    }

    /// The records this build appends are compressed: a build that would not fit with raw ones (`build`'s space check). Those already in the pack stay as they are
    pub fn compress_pack(&self) {
        if let Some(pack) = &self.pack_cas {
            pack.set_compress(true);
        }
    }

    fn note_pack_error(&self, e: &crate::packcas::PackError) {
        if e.is_disk_full() {
            self.cache_full.store(true, Ordering::Relaxed);
        }
        let mut slot = self.pack_error.lock().unwrap();
        if slot.is_none() {
            *slot = Some(e.to_string());
        }
    }

    /// The first error the single-file cache returned on a write (the entry went to the folder cache instead), for the build's log
    pub fn pack_error(&self) -> Option<String> {
        self.pack_error.lock().unwrap().clone()
    }

    /// `(entries, bytes of the pack)` of the single-file cache, when it is on
    pub fn pack_counts(&self) -> Option<(usize, u64)> {
        self.pack_cas.as_ref().map(|p| (p.len(), p.bytes_on_disk()))
    }

    /// Releases all `PackCas` pins held for the current build.
    pub fn clear_pack_pins(&self) {
        if let Some(pack) = &self.pack_cas {
            pack.clear_pins();
        }
    }

    /// Compacts `PackCas` to its configured limit if currently over it.
    pub fn compact_pack_if_over_limit(&self) {
        if let Some(pack) = &self.pack_cas {
            let _ = pack.compact_if_over_limit();
        }
    }

    fn cache_path(&self, digest: &str) -> PathBuf {
        self.cache.join(&digest[..2]).join(digest)
    }

    pub fn stage_path(&self, digest: &str) -> PathBuf {
        self.stage.join(digest)
    }

    /// A hit: the entry's header is read (a damaged or short entry is a miss) and the entry is linked into the stage folder, from which the build reads it
    /// (speed-up B6) then, on a miss, the previous library: the entry is the old image's ranges of the shader's files
    pub fn lookup(&self, digest: &str) -> Option<Stored> {
        self.lookups.fetch_add(1, Ordering::Relaxed);
        if let Some(pack) = &self.pack_cas
            && let Ok(Some((meta, files_table))) = pack.get_header_and_pin(digest)
        {
            return Some(Stored {
                path: PathBuf::new(),
                meta,
                files: files_table,
                packed: false,
                pack_cas: Some((Arc::clone(pack), digest.to_string())),
                cacheable: true,
            });
        }
        let cp = self.cache_path(digest);
        let Some((mut st, id)) = read_header_id(&cp) else {
            // a packed entry of a kept cache
            if let Some(st) = self.packed_hit(&cp, digest) {
                return Some(st);
            }
            let hit = self.prev.as_ref()?.lookup(digest)?;
            self.prev_hits.fetch_add(1, Ordering::Relaxed);
            return Some(hit);
        };
        if self.keep {
            touch(&cp);
            // a plain entry of a cache that is kept (an earlier build's that did not pack it, or one from before the cache was kept): packed at the end of this build
            self.pending.lock().unwrap().push(digest.to_string());
        }
        let sp = self.stage_path(digest);
        // the stage link when there is one (an `AlreadyExists` is an earlier lookup's link), else the cache entry itself
        let path = match fs::hard_link(&cp, &sp) {
            Ok(()) => sp,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => sp,
            Err(_) => cp.clone(),
        };
        // R4-2 / R7-8: the header read above must be the file the build will read. Another process may have packed `cp` (renamed a `DMSBCAS2` over it) between
        // the read and the link, or the stage link may be an older file: one `stat` checks it, and a different file is read again (plain or packed)
        if same_file(&path, id) {
            st.path = path;
            return Some(st);
        }
        if let Some(hit) = self.hit_at(&path) {
            return Some(hit);
        }
        // the stage link is unreadable: the cache entry itself, when it is still the file whose header was read
        if path != cp && same_file(&cp, id) {
            st.path = cp;
            return Some(st);
        }
        None
    }

    /// The entry at `p` read again (plain or packed), without linking: `None` when it is neither
    fn hit_at(&self, p: &Path) -> Option<Stored> {
        if let Some(mut st) = read_header(p) {
            st.path = p.to_path_buf();
            return Some(st);
        }
        let bytes = fs::read(p).ok()?;
        let (meta, files) = packed_entry(&bytes)?;
        Some(Stored {
            path: p.to_path_buf(),
            meta,
            files,
            packed: true,
            pack_cas: None,
            cacheable: true,
        })
    }

    /// Packs the plain entries of the cache that this build wrote or hit (a cache that is kept): each is read, packed (`DMSBCAS2`) beside its name and renamed over it, which gives the
    /// drive the plain bytes back. Called once the library is composed and the stage folder is gone, so the drive's peak during the build is a plain cache's (the entries were links to the
    /// stage), not a packed one on top of it. An entry that cannot be read or written is left as it is (a plain entry is as good a hit). `threads` workers; returns `(entries packed,
    /// bytes of the plain entries, bytes of the packed ones)`.
    pub fn pack_pending(&self, threads: usize) -> (usize, u64, u64) {
        use std::sync::atomic::AtomicU64;
        let digests = std::mem::take(&mut *self.pending.lock().unwrap());
        let (n, before, after) = (AtomicUsize::new(0), AtomicU64::new(0), AtomicU64::new(0));
        let next = AtomicUsize::new(0);
        std::thread::scope(|sc| {
            for _ in 0..threads.max(1) {
                sc.spawn(|| {
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some(d) = digests.get(i) else { break };
                        let cp = self.cache_path(d);
                        let Some(st) = read_header(&cp) else { continue };
                        let Ok(files) = st.read_all() else { continue };
                        let Ok(bytes) = encode_packed(&st.meta, &files) else {
                            continue;
                        };
                        let plain = fs::metadata(&cp).map_or(0, |m| m.len());
                        let mut tmp = cp.as_os_str().to_owned();
                        tmp.push(tmp_suffix());
                        let tmp = PathBuf::from(tmp);
                        if fs::write(&tmp, &bytes).is_ok() && fs::rename(&tmp, &cp).is_ok() {
                            n.fetch_add(1, Ordering::Relaxed);
                            before.fetch_add(plain, Ordering::Relaxed);
                            after.fetch_add(bytes.len() as u64, Ordering::Relaxed);
                        } else {
                            let _ = fs::remove_file(&tmp);
                        }
                    }
                });
            }
        });
        (
            n.load(Ordering::Relaxed),
            before.load(Ordering::Relaxed),
            after.load(Ordering::Relaxed),
        )
    }

    /// A hit on a packed entry (`None`: no such entry): it is unpacked once here, which checks its frame, and a damaged one is removed (a miss, rebuilt and written again: `commit` never
    /// replaces an entry that is there). The hit is a link to the entry in the stage folder, as a plain entry's is (prune-safe), and the library's writer unpacks the files it takes from it
    fn packed_hit(&self, cp: &Path, digest: &str) -> Option<Stored> {
        // the bytes checked and the file linked are the same one: read through one descriptor, whose (dev, ino) the link is compared with (R7-8)
        let (bytes, id) = {
            use std::os::unix::fs::MetadataExt;
            let mut f = File::open(cp).ok()?;
            let md = f.metadata().ok()?;
            let mut b = Vec::with_capacity(md.len() as usize);
            f.read_to_end(&mut b).ok()?;
            (b, (md.dev(), md.ino()))
        };
        if bytes.len() < 8 || &bytes[..8] != MAGIC_PACKED {
            return None;
        }
        let Some((meta, files)) = packed_entry(&bytes) else {
            if same_file(cp, id) {
                let _ = fs::remove_file(cp);
            }
            return None;
        };
        if self.keep {
            touch(cp);
        }
        let sp = self.stage_path(digest);
        let path = match fs::hard_link(cp, &sp) {
            Ok(()) => sp,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => sp,
            Err(_) => cp.to_path_buf(),
        };
        if !same_file(&path, id) {
            // the link is another file (an older stage link, or `cp` was replaced meanwhile): what it holds is read again
            return self.hit_at(&path);
        }
        Some(Stored {
            path,
            meta,
            files,
            packed: true,
            pack_cas: None,
            cacheable: true,
        })
    }

    /// The stage entry of a shader the cache must not take (`commit` with `cacheable` false): a name that is not a digest, so the library's digests table leaves it out too
    /// (the next build makes it again, as it does when the cache never had it)
    pub fn uncached_stage_path(&self, digest: &str) -> PathBuf {
        self.stage.join(format!("{digest}.nc"))
    }

    /// A finished shader: its entry is written whole into the stage folder and, when `cacheable`, linked into the cache
    /// (an existing entry is kept unless the new entry carries tables/mac `.metal` source that the existing entry lacks).
    pub fn commit(
        &self,
        digest: &str,
        meta: &Meta,
        files: &[(String, Vec<u8>)],
        cacheable: bool,
    ) -> std::io::Result<Stored> {
        if cacheable && let Some(pack) = &self.pack_cas {
            match pack.put_pinned(digest, meta, files) {
                Ok(()) => {
                    let mut off = 0u64;
                    let files_table = files
                        .iter()
                        .map(|(n, d)| {
                            let l = d.len() as u64;
                            let row = (n.clone(), off, l);
                            off += l;
                            row
                        })
                        .collect();
                    return Ok(Stored {
                        path: PathBuf::new(),
                        meta: meta.clone(),
                        files: files_table,
                        packed: false,
                        pack_cas: Some((Arc::clone(pack), digest.to_string())),
                        cacheable: true,
                    });
                }
                Err(e) => {
                    // the pack did not take the entry (a full drive, another write error, an entry too large): say so (`pack_error`), and let the plain cache below take it
                    self.note_pack_error(&e);
                }
            }
        }
        let bytes = encode(meta, files);
        let sp = if cacheable {
            self.stage_path(digest)
        } else {
            self.uncached_stage_path(digest)
        };
        write_atomic(&sp, &bytes)?;
        if cacheable {
            let cp = self.cache_path(digest);
            if let Some(dir) = cp.parent() {
                let _ = fs::create_dir_all(dir);
            }
            let upgrade = entry_can_supply_tables(meta, files.iter().map(|(n, _)| n.as_str()));
            if !cp.exists() || (upgrade && !cached_file_can_supply_tables(&cp)) {
                let mut tmp = cp.as_os_str().to_owned();
                tmp.push(tmp_suffix());
                let tmp = PathBuf::from(tmp);
                let linked = fs::hard_link(&sp, &tmp).is_ok() || fs::copy(&sp, &tmp).is_ok();
                if !linked || fs::rename(&tmp, &cp).is_err() {
                    let _ = fs::remove_file(&tmp);
                    // the cache could not take it (a full drive): the build goes on from its stage folder
                    self.cache_full
                        .store(true, std::sync::atomic::Ordering::Relaxed);
                } else if self.keep {
                    // a plain entry now (a link to the stage entry, which costs the drive nothing while the build runs): `pack_pending` packs it when the library is composed
                    self.pending.lock().unwrap().push(digest.to_string());
                }
            }
        }
        let mut st = read_header(&sp).ok_or_else(|| {
            std::io::Error::other("a stage entry just written does not read back")
        })?;
        st.cacheable = cacheable;
        Ok(st)
    }

    pub fn remove_stage(&self) {
        let _ = fs::remove_dir_all(&self.stage);
    }

    /// Entries of other chains cannot hit (the chain is in the digest): their folders go. Returns the names removed. Stray temporary files (older than an hour) of killed builds go too.
    /// Skips deleting other chains when the directory is marked as a shared/NAS multi-builder cache (`.shared-cas`, `ibuilder-shared-cache.json`, or `IBUILDER_KEEP_OTHER_CHAINS=1`).
    pub fn sweep_other_chains(cas: &Path, chain: &str) -> Vec<String> {
        if cas.join(".shared-cas").exists()
            || cas.join("ibuilder-shared-cache.json").exists()
            || std::env::var_os("IBUILDER_KEEP_OTHER_CHAINS")
                .is_some_and(|v| v == "1" || v == "true")
        {
            return Vec::new();
        }
        let keep = format!("cas-{chain}.dmsb");
        let mut gone = Vec::new();
        if let Ok(rd) = fs::read_dir(cas) {
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                if name.starts_with("cas-")
                    && name.ends_with(".dmsb")
                    && name != keep
                    && fs::remove_dir_all(e.path()).is_ok()
                {
                    gone.push(name);
                }
            }
        }
        // the single-file cache of another chain (`cas-<other>.pack` / `.idx`) cannot hit either
        let (keep_pack, keep_idx) = (format!("cas-{chain}.pack"), format!("cas-{chain}.idx"));
        if let Ok(rd) = fs::read_dir(cas) {
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                let single = name.starts_with("cas-")
                    && (name.ends_with(".pack")
                        || name.ends_with(".idx")
                        || name.ends_with(".pack.tmp"));
                if single
                    && name != keep_pack
                    && name != keep_idx
                    && !name.starts_with(&format!("cas-{chain}."))
                    && fs::remove_file(e.path()).is_ok()
                {
                    gone.push(name);
                }
            }
        }
        let cache = cas.join(&keep);
        if let Ok(rd) = fs::read_dir(&cache) {
            for d in rd.flatten() {
                if let Ok(files) = fs::read_dir(d.path()) {
                    for f in files.flatten() {
                        // a stray temporary file of a killed build; check the name before calling stat()
                        if !f.file_name().to_string_lossy().contains(".tmp-") {
                            continue;
                        }
                        let old = f
                            .metadata()
                            .and_then(|m| m.modified())
                            .ok()
                            .and_then(|t| t.elapsed().ok())
                            .map(|a| a.as_secs() >= 3600)
                            .unwrap_or(false);
                        if old {
                            let _ = fs::remove_file(f.path());
                        }
                    }
                }
            }
        }
        gone
    }
}

/// True if an entry carries precomputed table rows (`meta.tables`) or mac-side `.metal` source
/// from which `rows_of` can reconstruct `c1_full.tsv` / `cb_extent.tsv`.
pub(crate) fn entry_can_supply_tables<I, S>(meta: &Meta, file_names: I) -> bool
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    meta.tables
        || file_names.into_iter().any(|name| {
            let name = name.as_ref();
            name.ends_with(".metal")
                && !name.ends_with("_bx.metal")
                && !name.ends_with("_bf.metal")
                && !name.ends_with("_bv.metal")
                && !name.ends_with("_bp.metal")
                && !name.ends_with("_bd.metal")
        })
}

fn cached_file_can_supply_tables(cp: &Path) -> bool {
    if let Some(st) = read_header(cp) {
        return entry_can_supply_tables(&st.meta, st.files.iter().map(|(n, _, _)| n.as_str()));
    }
    let Ok(bytes) = fs::read(cp) else {
        return false;
    };
    if bytes.len() < 8 || &bytes[..8] != MAGIC_PACKED {
        return false;
    }
    let Some((meta, table, _)) = unpack_raw(&bytes) else {
        return false;
    };
    entry_can_supply_tables(&meta, table.iter().map(|(n, _)| n.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ibsb-cache-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn side_library_sources_do_not_supply_tables() {
        // R9-M12: `_bd.metal` (the bias-clamp depth library) is a side library, as `_bx` / `_bf` / `_bv` / `_bp` are
        let meta = Meta::default();
        for side in [
            "k_bx.metal",
            "k_bf.metal",
            "k_bv.metal",
            "k_bp.metal",
            "k_bd.metal",
        ] {
            assert!(
                !entry_can_supply_tables(&meta, [side, "k_b.metallib"]),
                "{side}"
            );
        }
        assert!(entry_can_supply_tables(&meta, ["k_bd.metal", "k_b.metal"]));
    }

    #[test]
    fn read_header_refuses_file_lengths_that_wrap_to_the_size() {
        let d = tmp("wrap");
        let meta = Meta {
            c1: vec![],
            cb: None,
            tables: false,
            locs: vec![],
        };
        let files = vec![("a".to_string(), vec![]), ("b".to_string(), vec![])];
        let mut b = encode(&meta, &files);
        let hdr = b.len() as u64;
        assert!(
            !b.is_empty() && {
                let p = d.join("ok");
                fs::write(&p, &b).unwrap();
                read_header(&p).is_some()
            }
        );
        let n = b.len();
        b[n - 8..].copy_from_slice(&hdr.to_le_bytes());
        b[n - 8 - 11..n - 11].copy_from_slice(&0u64.wrapping_sub(hdr).to_le_bytes());
        let p = d.join("wrapped");
        fs::write(&p, &b).unwrap();
        assert!(
            read_header(&p).is_none(),
            "wrapped lengths must not pass the size check"
        );
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn commit_lookup_and_prune() {
        let d = tmp("a");
        let digest = "ab".to_string() + &"0".repeat(62);
        let files = vec![
            ("k_b.json".to_string(), b"{}".to_vec()),
            ("k_b.metal".to_string(), vec![7u8; 1000]),
        ];
        let meta = Meta {
            c1: vec!["k_b.metal".into()],
            cb: Some(("k".into(), "0:48".into())),
            tables: true,
            locs: vec![0, 3],
        };
        let s1 = Store::open(&d.join("cas"), "c1", &d.join("stage1")).unwrap();
        assert!(s1.lookup(&digest).is_none());
        let st = s1.commit(&digest, &meta, &files, true).unwrap();
        assert_eq!(st.meta, meta);
        assert_eq!(st.read("k_b.metal").unwrap().unwrap(), vec![7u8; 1000]);
        assert!(st.read("nope").is_none());
        // a second build sees the entry, links it into its own stage folder, and keeps the bytes after the cache entry is deleted (prune-safe)
        let s2 = Store::open(&d.join("cas"), "c1", &d.join("stage2")).unwrap();
        let hit = s2.lookup(&digest).expect("hit");
        assert_eq!(hit.files.len(), 2);
        assert!(hit.path.starts_with(d.join("stage2")));
        fs::remove_file(s2.cache_path(&digest)).unwrap();
        assert_eq!(hit.read_all().unwrap(), files);
        assert!(s2.lookup(&digest).is_none());
        // a truncated entry is a miss
        let tr = s2.cache_path(&digest);
        fs::create_dir_all(tr.parent().unwrap()).unwrap();
        let bytes = encode(&meta, &files);
        fs::write(&tr, &bytes[..bytes.len() - 5]).unwrap();
        assert!(s2.lookup(&digest).is_none());
        // other chains are swept
        fs::create_dir_all(d.join("cas").join("cas-old.dmsb")).unwrap();
        assert_eq!(
            Store::sweep_other_chains(&d.join("cas"), "c1"),
            vec!["cas-old.dmsb".to_string()]
        );
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_kept_cache_holds_packed_entries_that_unpack_to_the_same_stage_entry() {
        let d = tmp("packed");
        let digest = "cd".to_string() + &"1".repeat(62);
        let msl: Vec<u8> = (0..4000)
            .flat_map(|i| format!("float _{i} = in.m_{}.x;\n", i % 9).into_bytes())
            .collect();
        let files = vec![
            ("k_b.json".to_string(), b"{\"a\": 1}".to_vec()),
            ("k_b.metal".to_string(), msl),
            ("k_bx.metal".to_string(), Vec::new()),
        ];
        let meta = Meta {
            c1: vec!["k_b.metal".into()],
            cb: None,
            tables: true,
            locs: vec![2],
        };
        // the packed form reads back, and is smaller than the plain one
        let packed = encode_packed(&meta, &files).unwrap();
        assert!(packed.len() * 4 < encode(&meta, &files).len());
        assert_eq!(decode_packed(&packed), Some((meta.clone(), files.clone())));
        assert!(
            decode_packed(&packed[..packed.len() - 3]).is_none(),
            "a cut frame is no entry"
        );
        assert!(
            decode_packed(&encode(&meta, &files)).is_none(),
            "a plain entry is not a packed one"
        );
        let mut bad = packed.clone();
        let n = bad.len();
        bad[n - 5] ^= 0x55;
        assert!(
            decode_packed(&bad).is_none(),
            "the frame's checksum refuses a damaged entry"
        );
        // a build that keeps its cache writes the packed form (not a link to the stage entry)
        let mut s1 = Store::open(&d.join("cas"), "c1", &d.join("stage1")).unwrap();
        s1.keep = true;
        let st = s1.commit(&digest, &meta, &files, true).unwrap();
        assert_eq!(st.read_all().unwrap(), files);
        // during the build the entry is the stage entry's link: plain, and not a byte more on the drive
        assert_eq!(&fs::read(s1.cache_path(&digest)).unwrap()[..8], MAGIC);
        s1.remove_stage();
        assert_eq!(s1.pack_pending(2).0, 1);
        assert_eq!(s1.pack_pending(2).0, 0, "once");
        let cached = fs::read(s1.cache_path(&digest)).unwrap();
        assert_eq!(&cached[..8], MAGIC_PACKED);
        assert!(cached.len() * 4 < encode(&meta, &files).len());
        assert!(
            read_header(&s1.cache_path(&digest)).is_none(),
            "a packed entry is not a plain one"
        );
        // the next build hits it: a link to the packed entry in its stage folder, whose files read back, and whose header says what the unpacked bytes hold
        let mut s2 = Store::open(&d.join("cas"), "c1", &d.join("stage2")).unwrap();
        s2.keep = true;
        let hit = s2.lookup(&digest).expect("a packed entry hits");
        assert!(hit.packed && hit.path.starts_with(d.join("stage2")));
        assert_eq!(fs::read(&hit.path).unwrap(), cached, "a link, not a copy");
        assert_eq!(hit.meta, meta);
        assert_eq!(hit.read_all().unwrap(), files);
        assert_eq!(hit.read("k_b.metal").unwrap().unwrap(), files[1].1);
        let h = read_packed_header(&s2.cache_path(&digest)).unwrap();
        assert_eq!((h.meta, h.files), (hit.meta.clone(), hit.files.clone()));
        assert!(read_packed_header(&hit.path).is_some());
        // a build that does not keep reads it as well, and never rewrites it
        let s3 = Store::open(&d.join("cas"), "c1", &d.join("stage3")).unwrap();
        assert_eq!(s3.lookup(&digest).unwrap().read_all().unwrap(), files);
        assert_eq!(fs::read(s3.cache_path(&digest)).unwrap(), cached);
        // a damaged packed entry is a miss, and goes (a cut one, a flipped byte in the frame)
        let mut bad = cached.clone();
        let n = bad.len();
        bad[n - 9] ^= 0x55;
        fs::write(s3.cache_path(&digest), &bad).unwrap();
        assert!(s3.lookup(&digest).is_none());
        assert!(
            !s3.cache_path(&digest).exists(),
            "a damaged packed entry is removed so that it is written again"
        );
        fs::write(s3.cache_path(&digest), &cached[..cached.len() - 4]).unwrap();
        assert!(s3.lookup(&digest).is_none());
        fs::remove_dir_all(&d).unwrap();
    }

    /// R4-2 F1: the plain header read from the cache must describe the file the stage link points at. When the link is another file (another process packed the
    /// entry between the read and the link), the hit is read from the link: the packed one's offsets, never the plain one's over packed bytes.
    #[test]
    fn a_hit_reads_the_header_of_the_linked_file() {
        let d = tmp("pinned");
        let digest = "ab".to_string() + &"3".repeat(62);
        let files = vec![
            ("k_c.json".to_string(), b"{\"b\": 2}".to_vec()),
            ("k_c.metal".to_string(), b"kernel void k() {}\n".repeat(200)),
        ];
        let meta = Meta {
            c1: vec!["k_c.metal".into()],
            cb: None,
            tables: false,
            locs: vec![],
        };
        let s = Store::open(&d.join("cas"), "c1", &d.join("stage")).unwrap();
        let cp = s.cache_path(&digest);
        fs::create_dir_all(cp.parent().unwrap()).unwrap();
        fs::write(&cp, encode(&meta, &files)).unwrap();
        let sp = s.stage_path(&digest);
        fs::create_dir_all(sp.parent().unwrap()).unwrap();
        fs::write(&sp, encode_packed(&meta, &files).unwrap()).unwrap();
        let hit = s.lookup(&digest).expect("a hit");
        assert!(hit.packed, "the linked file is the packed entry");
        assert_eq!(hit.path, sp);
        assert_eq!(hit.read_all().unwrap(), files);
        // the usual case: the link is the cache's own file, read once
        fs::remove_file(&sp).unwrap();
        let hit = s.lookup(&digest).expect("a hit");
        assert!(!hit.packed);
        assert_eq!(hit.read_all().unwrap(), files);
        // R7-8: a stage leftover that is no entry at all (a cut write) is not a miss while the cache entry is good: the entry itself is read
        fs::remove_file(&sp).unwrap();
        fs::write(&sp, b"not an entry").unwrap();
        let hit = s.lookup(&digest).expect("the cache entry, not a miss");
        assert!(!hit.packed);
        assert_eq!(hit.path, cp);
        assert_eq!(hit.read_all().unwrap(), files);
        // R7-8: a packed cache entry whose stage link is another file (a plain one here) is read from the link, with the link's own offsets
        fs::remove_file(&sp).unwrap();
        fs::write(&cp, encode_packed(&meta, &files).unwrap()).unwrap();
        fs::write(&sp, encode(&meta, &files)).unwrap();
        let hit = s.lookup(&digest).expect("a hit");
        assert!(!hit.packed, "the linked file is the plain entry");
        assert_eq!(hit.path, sp);
        assert_eq!(hit.read_all().unwrap(), files);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_hit_of_a_kept_cache_touches_its_entry() {
        let d = tmp("touch");
        let digest = "ef".to_string() + &"2".repeat(62);
        let meta = Meta::default();
        let files = vec![("a".to_string(), vec![1u8; 100])];
        let mut s1 = Store::open(&d.join("cas"), "c1", &d.join("stage1")).unwrap();
        s1.keep = true;
        s1.commit(&digest, &meta, &files, true).unwrap();
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(86400);
        fs::OpenOptions::new()
            .write(true)
            .open(s1.cache_path(&digest))
            .unwrap()
            .set_modified(old)
            .unwrap();
        let mut s2 = Store::open(&d.join("cas"), "c1", &d.join("stage2")).unwrap();
        s2.keep = true;
        assert!(s2.lookup(&digest).is_some());
        let after = fs::metadata(s2.cache_path(&digest))
            .unwrap()
            .modified()
            .unwrap();
        assert!(
            after > old + std::time::Duration::from_secs(3600),
            "the hit made the entry the newest"
        );
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn the_single_file_cache_serves_hits_and_a_failed_write_falls_back_to_the_folder() {
        let d = tmp("single");
        let digest = "aa".to_string() + &"3".repeat(62);
        let meta = Meta::default();
        let files = vec![("a".to_string(), vec![5u8; 100])];
        let mut s1 = Store::open(&d.join("cas"), "c1", &d.join("stage1")).unwrap();
        s1.keep = true;
        s1.enable_single_file(&d.join("cas"), "c1", 0).unwrap();
        s1.commit(&digest, &meta, &files, true).unwrap();
        assert!(
            !s1.cache_path(&digest).exists(),
            "the pack took it, not the folder"
        );
        assert!(s1.pack_error().is_none());
        // an entry the pack cannot take (larger than a record may be): not lost, not skipped by `keep`: the folder cache takes it and the end of the build packs it
        let big = "bb".to_string() + &"4".repeat(62);
        let huge = vec![("h".to_string(), vec![0u8; (64 << 20) + 1])];
        let st = s1.commit(&big, &meta, &huge, true).unwrap();
        assert_eq!(st.total_bytes(), (64 << 20) + 1);
        assert!(s1.pack_error().unwrap().contains("too large"));
        assert!(
            s1.cache_path(&big).exists(),
            "fell back to the folder cache"
        );
        assert_eq!(
            s1.pending.lock().unwrap().as_slice(),
            std::slice::from_ref(&big)
        );
        assert!(!s1.cache_full.load(Ordering::Relaxed), "not a full drive");
        drop(s1);
        // the next build hits the pack entry
        let mut s2 = Store::open(&d.join("cas"), "c1", &d.join("stage2")).unwrap();
        s2.enable_single_file(&d.join("cas"), "c1", 0).unwrap();
        assert_eq!(s2.lookup(&digest).unwrap().read_all().unwrap(), files);
        // other chains' single-file caches are swept, this chain's is not
        fs::write(d.join("cas").join("cas-old.pack"), b"x").unwrap();
        fs::write(d.join("cas").join("cas-old.idx"), b"x").unwrap();
        let gone = Store::sweep_other_chains(&d.join("cas"), "c1");
        assert!(
            gone.contains(&"cas-old.pack".to_string()) && gone.contains(&"cas-old.idx".to_string())
        );
        assert!(
            d.join("cas").join("cas-c1.pack").exists() && d.join("cas").join("cas-c1.idx").exists()
        );
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_resumed_build_finds_every_shader_of_the_pack_it_left_past_the_limit() {
        let d = tmp("resume-limit");
        let digest = |i: usize| format!("{i:064x}");
        // incompressible, so that the pack is past the limit with a few entries
        let body = |i: usize| -> Vec<u8> {
            let mut x = (i as u32).wrapping_mul(2654435761).wrapping_add(1);
            (0..2000)
                .map(|_| {
                    x ^= x << 13;
                    x ^= x >> 17;
                    x ^= x << 5;
                    x as u8
                })
                .collect()
        };
        let store = |stage: &str| {
            let mut s = Store::open(&d.join("cas"), "c1", &d.join(stage)).unwrap();
            s.keep = true;
            s.enable_single_file(&d.join("cas"), "c1", 6_000).unwrap();
            s
        };
        let s1 = store("stage1");
        for i in 0..20 {
            s1.commit(&digest(i), &Meta::default(), &[("f".into(), body(i))], true)
                .unwrap();
        }
        drop(s1); // paused: nothing is composed, the pins go with the process
        let s2 = store("stage2");
        for i in 0..20 {
            let hit = s2.lookup(&digest(i)).expect("a finished shader is there");
            assert_eq!(hit.read_all().unwrap(), vec![("f".to_string(), body(i))]);
        }
        // the shaders left are written beside them, and the limit holds once the library is composed
        s2.commit(
            &digest(20),
            &Meta::default(),
            &[("f".into(), body(20))],
            true,
        )
        .unwrap();
        assert!((0..=20).all(|i| s2.lookup(&digest(i)).is_some()));
        s2.clear_pack_pins();
        s2.compact_pack_if_over_limit();
        assert!(s2.pack_counts().unwrap().1 <= 6_000);
        drop(s2);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_full_drive_is_told_apart() {
        assert!(super::is_disk_full(&std::io::Error::from_raw_os_error(28)));
        assert!(super::is_disk_full(&std::io::Error::from(
            std::io::ErrorKind::StorageFull
        )));
        assert!(!super::is_disk_full(&std::io::Error::from_raw_os_error(13)));
        assert!(!super::is_disk_full(&std::io::Error::other("no")));
    }

    #[test]
    fn commit_upgrades_tableless_metallib_only_entry_in_both_plain_and_pack_caches() {
        for use_pack in [false, true] {
            let d = tmp(if use_pack {
                "upgrade_pack"
            } else {
                "upgrade_plain"
            });
            let digest = "cc".to_string() + &"7".repeat(62);
            let meta_no_tables = Meta {
                tables: false,
                ..Meta::default()
            };
            let metallib_only = vec![("s.metallib".to_string(), vec![1u8; 32])];
            let meta_with_tables = Meta {
                tables: true,
                c1: vec!["row1".into()],
                ..Meta::default()
            };
            let with_tables_files = vec![
                ("s.metallib".to_string(), vec![1u8; 32]),
                ("s.metal".to_string(), b"// mac metal".to_vec()),
            ];

            // Build 1 (e.g. live-shaders / --no-tables AIR): writes tableless metallib-only entry
            let mut s1 = Store::open(&d.join("cas"), "c1", &d.join("stage1")).unwrap();
            if use_pack {
                s1.enable_single_file(&d.join("cas"), "c1", 0).unwrap();
            }
            s1.commit(&digest, &meta_no_tables, &metallib_only, true)
                .unwrap();
            drop(s1);

            // Build 2 (tables wanted): upgrades the same digest with tables
            let mut s2 = Store::open(&d.join("cas"), "c1", &d.join("stage2")).unwrap();
            if use_pack {
                s2.enable_single_file(&d.join("cas"), "c1", 0).unwrap();
            }
            let st2 = s2
                .commit(&digest, &meta_with_tables, &with_tables_files, true)
                .unwrap();
            assert!(st2.meta.tables);
            assert_eq!(st2.read_all().unwrap(), with_tables_files);
            drop(s2);

            // Build 3: lookup hits with tables (no permanent miss loop), and a tableless commit does not downgrade it
            let mut s3 = Store::open(&d.join("cas"), "c1", &d.join("stage3")).unwrap();
            if use_pack {
                s3.enable_single_file(&d.join("cas"), "c1", 0).unwrap();
            }
            let hit = s3.lookup(&digest).expect("cache hit after upgrade");
            assert!(hit.meta.tables, "use_pack={use_pack}");
            assert_eq!(hit.meta.c1, vec!["row1".to_string()]);
            assert_eq!(hit.read_all().unwrap(), with_tables_files);

            // A later tableless commit must not downgrade the richer entry
            s3.commit(&digest, &meta_no_tables, &metallib_only, true)
                .unwrap();
            drop(s3);
            let mut s4 = Store::open(&d.join("cas"), "c1", &d.join("stage4")).unwrap();
            if use_pack {
                s4.enable_single_file(&d.join("cas"), "c1", 0).unwrap();
            }
            let kept = s4.lookup(&digest).expect("still present");
            assert!(kept.meta.tables, "must not downgrade tables=true entry");
            assert_eq!(kept.meta.c1, vec!["row1".to_string()]);
            fs::remove_dir_all(&d).unwrap();
        }
    }
}
