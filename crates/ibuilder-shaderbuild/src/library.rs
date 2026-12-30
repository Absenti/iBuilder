//! The library image (`DMROMFS1`: `dm/tools/shader_lib.write`, `romfs_image.py`) written as a stream: each file's bytes are copied from where they are (a cache entry, a stage entry, a
//! small in-memory table) into the output in name order, so the 1.7 GB image of Grizzy is never in memory (the first port's `romfs::write_image_file` takes every file's bytes in a
//! `Vec` first: 1.9 GB of footprint). The layout is the Python's byte for byte: a 32-byte header written last, every file's data at a 16-byte aligned offset in bytes-sorted name
//! order, the 24-byte entries (a root first), the name pool.
//!
//! **The digests table** (speed-up B6): beside the image, `<image>.digests` says which files of the image each finished shader's cache entry gave, under its digest, with the facts of
//! the entry (`cache::Meta`): a rebuild keeps the old image aside and serves an unchanged shader from it ([`Previous`], `cache::Store::lookup`) instead of translating it again. It is text,
//! one line per shader, `<digest> TAB <meta json> TAB (<name> TAB <offset> TAB <length>)...`, under a first line `DMSBLIB1 TAB <image size> TAB <image mtime, ns> TAB <sha256 of the
//! image's index and name pool>` that ties it to its image: a table whose image was replaced or rewritten is not believed (the index alone would not tell an image of the same names and
//! sizes; the time does: a rename or a hard link, which is all the pipeline does to a library, keeps it, a write changes it). It is written after the image is in place and never inside it (the image is the
//! same bytes with or without it). Only a source whose file is a cache entry named by its digest (or an old image's file its table names) gets a line: a shader the cache must not take
//! (`Store::uncached_stage_path`) gets none, so the next build makes it again.
use crate::cache::{Meta, read_header, write_atomic};
use ibuilder_shader::romfs;
use rayon::prelude::*;
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io::{Seek, SeekFrom, Write};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The first field of a digests table
pub const DIGESTS_MAGIC: &str = "DMSBLIB1";

/// `<image>.digests`
pub fn digests_path(image: &Path) -> PathBuf {
    let mut p = image.as_os_str().to_owned();
    p.push(".digests");
    PathBuf::from(p)
}

fn mtime_ns(m: &std::fs::Metadata) -> u128 {
    m.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos())
}

/// `(image size, its modification time in ns, offset of the index)`, and the sha256 of the index and name pool (the image's tail): what a digests table is tied to
fn image_identity(path: &Path) -> std::io::Result<(u64, u128, u64, String)> {
    let f = File::open(path)?;
    let meta = f.metadata()?;
    let size = meta.len();
    let mut head = [0u8; HEAD as usize];
    f.read_exact_at(&mut head, 0)?;
    if &head[..8] != romfs::MAGIC {
        return Err(std::io::Error::other("not a DMROMFS1 image"));
    }
    let ioff = u64::from_le_bytes(head[8..16].try_into().unwrap());
    let isz = u64::from_le_bytes(head[16..24].try_into().unwrap());
    if ioff < HEAD || ioff.checked_add(isz) != Some(size) || isz > 1 << 30 {
        return Err(std::io::Error::other("the image's index is not its tail"));
    }
    let mut tail = vec![0u8; isz as usize];
    f.read_exact_at(&mut tail, ioff)?;
    Ok((
        size,
        mtime_ns(&meta),
        ioff,
        crate::key::hex_of(&Sha256::digest(&tail)),
    ))
}

fn is_digest(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// One line of a digests table: the meta json and the files (name, offset, length)
type Line<'a> = (&'a str, Vec<(&'a str, u64, u64)>);
/// A file name of an old image -> its shader's digest, meta json and file names
type ByName<'a> = HashMap<&'a str, (&'a str, &'a str, Vec<&'a str>)>;
/// digest -> (meta json, the file names its entry has, the files placed in the new image: name, offset, length)
type Placed = BTreeMap<String, (String, Vec<String>, Vec<(String, u64, u64)>)>;

fn parse_line(line: &str) -> Option<(&str, Line<'_>)> {
    let mut f = line.split('\t');
    let digest = f.next().filter(|d| is_digest(d))?;
    let meta = f.next()?;
    let rest: Vec<&str> = f.collect();
    if rest.is_empty() || !rest.len().is_multiple_of(3) {
        return None;
    }
    let mut files = Vec::with_capacity(rest.len() / 3);
    for c in rest.chunks(3) {
        files.push((c[0], c[1].parse().ok()?, c[2].parse().ok()?));
    }
    Some((digest, (meta, files)))
}

/// A previous library and its digests table, checked against each other: every shader of the table can be served from the image (`lookup`).
pub struct Previous {
    pub image: PathBuf,
    file: File,
    text: String,
    /// digest -> its line's range in `text` (the lines are parsed again when a shader is looked up: 22,000 parsed entries would be ~15 MB held for the whole build)
    lines: HashMap<String, std::ops::Range<usize>>,
}

impl Previous {
    /// The image at `image` and its table `<image>.digests`; `Err` says why they cannot be used (no table, another image, a damaged line)
    pub fn open(image: &Path) -> Result<Previous, String> {
        let text = std::fs::read_to_string(digests_path(image))
            .map_err(|e| format!("no digests table ({e})"))?;
        let (size, mtime, ioff, tail) =
            image_identity(image).map_err(|e| format!("{}: {e}", image.display()))?;
        let mut it = text.split_inclusive('\n');
        let first = it.next().unwrap_or("");
        let head = first.trim_end();
        if head != format!("{DIGESTS_MAGIC}\t{size}\t{mtime}\t{tail}") {
            return Err("the digests table is of another image".into());
        }
        let mut lines = HashMap::new();
        let mut at = first.len();
        for raw in it {
            let line = raw.trim_end_matches('\n');
            let (digest, (meta, files)) =
                parse_line(line).ok_or_else(|| format!("a damaged line at byte {at}"))?;
            if Meta::from_json(meta.as_bytes()).is_none()
                || files
                    .iter()
                    .any(|(_, o, l)| *o < HEAD || o.saturating_add(*l) > ioff)
            {
                return Err(format!("a damaged line at byte {at}"));
            }
            lines.insert(digest.to_string(), at..at + line.len());
            at += raw.len();
        }
        Ok(Previous {
            image: image.to_path_buf(),
            file: File::open(image).map_err(|e| format!("{}: {e}", image.display()))?,
            text,
            lines,
        })
    }

    /// the shaders the table holds
    pub fn len(&self) -> usize {
        self.lines.len()
    }
    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// A shader of the old image as a cache entry: its files are the old image's ranges. None too when one of them is a damaged record: the shader is made again
    pub fn lookup(&self, digest: &str) -> Option<crate::cache::Stored> {
        let r = self.lines.get(digest)?;
        let (_, (meta, files)) = parse_line(&self.text[r.clone()])?;
        if !files.iter().all(|&(n, off, len)| self.sound(n, off, len)) {
            return None;
        }
        Some(crate::cache::Stored {
            path: self.image.clone(),
            meta: Meta::from_json(meta.as_bytes())?,
            files: files
                .into_iter()
                .map(|(n, o, l)| (n.to_string(), o, l))
                .collect(),
            packed: false,
            pack_cas: None,
            cacheable: true,
        })
    }

    /// Whether a file of the image is what it was when it is stored compressed (a plain one says nothing of itself)
    fn sound(&self, name: &str, off: u64, len: u64) -> bool {
        let mut head = [0u8; ibuilder_libpack::HEAD];
        if !ibuilder_libpack::is_text(name) || len < head.len() as u64 {
            return true;
        }
        if self.file.read_exact_at(&mut head, off).is_err() {
            return false;
        }
        if !ibuilder_libpack::is_record(&head) {
            return true;
        }
        let mut record = vec![0u8; len as usize];
        self.file.read_exact_at(&mut record, off).is_ok()
            && ibuilder_libpack::unpack(&record).is_ok()
    }

    /// `name` -> (digest, meta json, the shader's file names): what `write_image` needs to give a file of this image its line in the new table
    fn by_name(&self) -> ByName<'_> {
        let mut m = HashMap::new();
        for r in self.lines.values() {
            if let Some((d, (meta, files))) = parse_line(&self.text[r.clone()]) {
                let names: Vec<&str> = files.iter().map(|f| f.0).collect();
                for n in &names {
                    m.insert(*n, (d, meta, names.clone()));
                }
            }
        }
        m
    }
}

/// Where a source file of the image came from, for the digests table
enum Origin {
    /// a cache entry (in the stage folder or the cache) named by its digest
    Entry {
        digest: String,
        meta: String,
        names: Vec<String>,
    },
    /// an earlier image with a table that matches it
    Library(Previous),
    None,
}

fn origin_of(path: &Path) -> Origin {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    if is_digest(&name) {
        // a plain entry, or a packed one of a kept cache (its header alone: the frame is unpacked when its files are copied)
        if let Some(st) = read_header(path).or_else(|| crate::cache::read_packed_header(path)) {
            return Origin::Entry {
                digest: name,
                meta: String::from_utf8_lossy(&st.meta.to_json()).into_owned(),
                names: st.files.into_iter().map(|f| f.0).collect(),
            };
        }
        return Origin::None;
    }
    if digests_path(path).is_file()
        && let Ok(p) = Previous::open(path)
    {
        return Origin::Library(p);
    }
    Origin::None
}

/// Where a library file's bytes come from
#[derive(Clone, Debug)]
pub enum Source {
    Range {
        path: PathBuf,
        off: u64,
        len: u64,
    },
    /// a range of the UNPACKED bytes of a packed cache entry (`cache::Stored::packed`): the writer unpacks the entry (once for the files of one entry that follow each other)
    Packed {
        path: PathBuf,
        off: u64,
        len: u64,
    },
    PackCas {
        pack: Arc<crate::packcas::PackCas>,
        digest: String,
        name: String,
        len: u64,
    },
    Bytes(Vec<u8>),
}

/// Precomputed per-file origin (`file_name -> (digest, meta_json, entry_names)`) built in RAM by `build.rs`
/// so `write_image*` avoids re-opening 40k+ stage/cache files on 1 thread.
pub type PrecomputedOrigins = HashMap<String, Arc<(String, String, Vec<String>)>>;

impl Source {
    pub fn len(&self) -> u64 {
        match self {
            Source::Range { len, .. }
            | Source::Packed { len, .. }
            | Source::PackCas { len, .. } => *len,
            Source::Bytes(b) => b.len() as u64,
        }
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Where a file of the image lies: its offset, the size it is stored in, its index entry's flags
type Placement = (u64, u64, u8);

const HEAD: u64 = 32;
const COPY: usize = 8 << 20;

/// Which cache entry (or old image) each source file lies in, read before anything is written (an old image at the output path itself is read as it was)
fn origins_of_files(files: &[(String, Source)]) -> HashMap<PathBuf, Origin> {
    let mut origins: HashMap<PathBuf, Origin> = HashMap::new();
    for (_, src) in files {
        if let Source::Range { path, .. } | Source::Packed { path, .. } = src
            && !origins.contains_key(path)
        {
            origins.insert(path.clone(), origin_of(path));
        }
    }
    origins
}

fn by_name_of(origins: &HashMap<PathBuf, Origin>) -> HashMap<PathBuf, ByName<'_>> {
    origins
        .iter()
        .filter_map(|(p, o)| match o {
            Origin::Library(prev) => Some((p.clone(), prev.by_name())),
            _ => None,
        })
        .collect()
}

/// The shader (digest, meta json, file names) a source file belongs to, when it lies in a cache entry or an old image that says so
fn shader_of(
    origins: &HashMap<PathBuf, Origin>,
    by_name: &HashMap<PathBuf, ByName<'_>>,
    precomputed: Option<&PrecomputedOrigins>,
    src: &Source,
    name: &str,
) -> Option<(String, String, Vec<String>)> {
    if let Some(pre) = precomputed
        && let Some(hit) = pre.get(name)
    {
        return Some((**hit).clone());
    }
    let (Source::Range { path, .. } | Source::Packed { path, .. }) = src else {
        return None;
    };
    match origins.get(path) {
        Some(Origin::Entry {
            digest,
            meta,
            names,
        }) => Some((digest.clone(), meta.clone(), names.clone())),
        Some(Origin::Library(_)) => {
            by_name
                .get(path)
                .and_then(|m| m.get(name))
                .map(|(d, meta, names)| {
                    (
                        d.to_string(),
                        meta.to_string(),
                        names.iter().map(|n| n.to_string()).collect(),
                    )
                })
        }
        _ => None,
    }
}

/// The sha256 of an image's index and name pool (what its digests table is tied to)
fn tail_sha_of(idx: &[u8], pool: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(idx);
    h.update(pool);
    crate::key::hex_of(&h.finalize())
}

/// Writes the image (`<dst>.part`, then a rename: an image is whole or absent). Returns `(size, file count)`. A failed write, or a failed rename, removes its `.part`, so a
/// full drive gets its space back (nxnative e3f2d21f, `shader_lib.write`); only a killed one leaves the `.part`.
pub fn write_image(files: Vec<(String, Source)>, dst: &Path) -> std::io::Result<(u64, usize)> {
    write_image_with_origins(files, dst, None, false)
}

/// `pack`: the library's text files are written compressed (`ibuilder_libpack`), else as they are (those an earlier library holds compressed included)
pub fn write_image_with_origins(
    mut files: Vec<(String, Source)>,
    dst: &Path,
    precomputed: Option<&PrecomputedOrigins>,
    pack: bool,
) -> std::io::Result<(u64, usize)> {
    files.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
    if let Some(w) = files.windows(2).find(|w| w[0].0 == w[1].0) {
        return Err(std::io::Error::other(format!(
            "two library files are named {}",
            w[0].0
        )));
    }
    // which shader each file belongs to (read before anything is written: an old image at `dst` itself is read as it was)
    let origins = if precomputed.is_some() {
        HashMap::new()
    } else {
        origins_of_files(&files)
    };
    let by_name = by_name_of(&origins);
    let table = digests_path(dst);
    let _ = std::fs::remove_file(&table); // a table never outlives the image it was made for
    let mut placed: Placed = BTreeMap::new();
    let mut tail_sha = String::new();
    let part = dst.with_extension("img.part");
    let res = (|| -> std::io::Result<(u64, usize)> {
        let f = File::create(&part)?;
        let mut w = std::io::BufWriter::with_capacity(COPY, f);
        let mut off = HEAD;
        w.write_all(&[0u8; HEAD as usize])?;
        let mut ents: Vec<Placement> = Vec::with_capacity(files.len());
        let mut buf = vec![0u8; COPY];
        let mut open: Option<(PathBuf, File)> = None;
        // the unpacked bytes of the packed entry the last file came from (an entry's files follow each other in name order)
        let mut unpacked: Option<(PathBuf, Vec<u8>)> = None;
        const ZERO_PAD: [u8; 16] = [0u8; 16];
        for chunk in files.chunks(128) {
            let mut pack_keys: Vec<(&Arc<crate::packcas::PackCas>, &str)> = Vec::new();
            let mut seen_pack: HashMap<(usize, &str), usize> = HashMap::new();
            for (_, src) in chunk {
                if let Source::PackCas { pack, digest, .. } = src {
                    let pk = (Arc::as_ptr(pack) as usize, digest.as_str());
                    seen_pack.entry(pk).or_insert_with(|| {
                        let idx = pack_keys.len();
                        pack_keys.push((pack, digest.as_str()));
                        idx
                    });
                }
            }
            let unpacked_pack: Vec<HashMap<String, Vec<u8>>> = pack_keys
                .par_iter()
                .map(|(pack, digest)| {
                    let (_, entry_files) = pack
                        .get(digest)
                        .map_err(std::io::Error::from)?
                        .ok_or_else(|| {
                            std::io::Error::new(
                                std::io::ErrorKind::NotFound,
                                format!("pack entry missing for {digest}"),
                            )
                        })?;
                    Ok(entry_files.into_iter().collect())
                })
                .collect::<std::io::Result<Vec<_>>>()?;

            for (name, src) in chunk {
                let pad = (romfs::ALIGN - off % romfs::ALIGN) % romfs::ALIGN;
                if pad > 0 {
                    w.write_all(&ZERO_PAD[..pad as usize])?;
                    off += pad;
                }
                // what this file is stored as: its size, and its entry's flags
                let mut kept = (src.len(), 0u8);
                let mut put = |w: &mut std::io::BufWriter<File>, b: &[u8]| {
                    let b = ibuilder_libpack::stored(name, b, pack)?;
                    kept = (b.len() as u64, ibuilder_libpack::entry_flags(&b));
                    w.write_all(&b)
                };
                match src {
                    Source::Bytes(b) => put(&mut w, b)?,
                    Source::PackCas {
                        pack,
                        digest,
                        name: entry_name,
                        ..
                    } => {
                        let idx = seen_pack[&(Arc::as_ptr(pack) as usize, digest.as_str())];
                        let bytes = unpacked_pack[idx]
                            .get(entry_name)
                            .map(|b| b.as_slice())
                            .ok_or_else(|| {
                                std::io::Error::new(
                                    std::io::ErrorKind::NotFound,
                                    format!("file missing in pack entry for {name}"),
                                )
                            })?;
                        put(&mut w, bytes)?;
                    }
                    Source::Packed { path, off: at, len } => {
                        if unpacked.as_ref().map(|u| &u.0 != path).unwrap_or(true) {
                            let raw = crate::cache::read_unpacked(path).map_err(|e| {
                                std::io::Error::new(e.kind(), format!("{e} (the file of {name})"))
                            })?;
                            unpacked = Some((path.clone(), raw));
                        }
                        let raw = &unpacked.as_ref().unwrap().1;
                        let (a, b) = (*at as usize, (*at + *len) as usize);
                        let bytes = raw.get(a..b).ok_or_else(|| {
                            std::io::Error::other(format!(
                                "{} is shorter than its table says (the file of {name})",
                                path.display()
                            ))
                        })?;
                        put(&mut w, bytes)?;
                    }
                    Source::Range { path, off: at, len } => {
                        if open.as_ref().map(|o| &o.0 != path).unwrap_or(true) {
                            open = Some((
                                path.clone(),
                                File::open(path).map_err(|e| {
                                    std::io::Error::new(
                                        e.kind(),
                                        format!("{}: {e} (the file of {name})", path.display()),
                                    )
                                })?,
                            ));
                        }
                        let fh = &open.as_ref().unwrap().1;
                        if ibuilder_libpack::is_text(name) {
                            let mut text = vec![0u8; *len as usize];
                            fh.read_exact_at(&mut text, *at).map_err(|e| {
                                std::io::Error::new(
                                    e.kind(),
                                    format!("{}: {e} (the file of {name})", path.display()),
                                )
                            })?;
                            put(&mut w, &text)?;
                        }
                        let mut done = if ibuilder_libpack::is_text(name) {
                            *len
                        } else {
                            0
                        };
                        while done < *len {
                            let n = ((*len - done) as usize).min(COPY);
                            fh.read_exact_at(&mut buf[..n], at + done).map_err(|e| {
                                std::io::Error::new(
                                    e.kind(),
                                    format!("{}: {e} (the file of {name})", path.display()),
                                )
                            })?;
                            w.write_all(&buf[..n])?;
                            done += n as u64;
                        }
                    }
                }
                if let Some((d, meta, names)) =
                    shader_of(&origins, &by_name, precomputed, src, name)
                {
                    placed
                        .entry(d)
                        .or_insert_with(|| (meta, names, Vec::new()))
                        .2
                        .push((name.clone(), off, kept.0));
                }
                ents.push((off, kept.0, kept.1));
                off += kept.0;
            }
        }
        let mut pool: Vec<u8> = Vec::new();
        let mut idx: Vec<u8> = Vec::with_capacity((files.len() + 1) * 24);
        idx.extend_from_slice(&1u64.to_le_bytes());
        idx.extend_from_slice(&(files.len() as u64).to_le_bytes());
        idx.extend_from_slice(&[0u8; 8]);
        for ((name, _), (a, b, flags)) in files.iter().zip(&ents) {
            idx.extend_from_slice(&a.to_le_bytes());
            idx.extend_from_slice(&b.to_le_bytes());
            idx.extend_from_slice(&(pool.len() as u32).to_le_bytes());
            idx.extend_from_slice(&(name.len() as u16).to_le_bytes());
            idx.push(1);
            idx.push(*flags);
            pool.extend_from_slice(name.as_bytes());
        }
        w.write_all(&idx)?;
        w.write_all(&pool)?;
        tail_sha = tail_sha_of(&idx, &pool);
        let mut f = w.into_inner().map_err(|e| e.into_error())?;
        f.seek(SeekFrom::Start(0))?;
        f.write_all(&romfs::header(
            off,
            (idx.len() + pool.len()) as u64,
            files.len() as u64 + 1,
        ))?;
        f.flush()?;
        Ok((off + (idx.len() + pool.len()) as u64, files.len()))
    })();
    match res {
        Ok(r) => {
            std::fs::rename(&part, dst).inspect_err(|_| {
                let _ = std::fs::remove_file(&part);
            })?;
            write_digests(&table, dst, &tail_sha, placed);
            Ok(r)
        }
        Err(e) => {
            let _ = std::fs::remove_file(&part);
            Err(e)
        }
    }
}

/// [`write_image_dedup_with_origins`] with no precomputed origins and no packing
#[cfg(test)]
fn write_image_dedup(
    files: Vec<(String, Source)>,
    dst: &Path,
) -> std::io::Result<(u64, usize, u64)> {
    write_image_dedup_with_origins(files, dst, None, false)
}

/// Streams a `DMROMFS1` library image while deduplicating identical file payloads by SHA-256.
/// Returns `(image_bytes, file_count, saved_bytes)`.
/// `pack` as for [`write_image_with_origins`]
pub fn write_image_dedup_with_origins(
    mut files: Vec<(String, Source)>,
    dst: &Path,
    precomputed: Option<&PrecomputedOrigins>,
    pack: bool,
) -> std::io::Result<(u64, usize, u64)> {
    files.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
    if let Some(w) = files.windows(2).find(|w| w[0].0 == w[1].0) {
        return Err(std::io::Error::other(format!(
            "duplicate library entry {:?}",
            w[0].0
        )));
    }
    // as `write_image`: which shader each file belongs to is read before anything is written, a stale table never outlives its image, and the new image gets the table that lets the next
    // build reuse its unchanged shaders (a shared extent is one range for several files: the table's ranges are into the image, wherever they lie)
    let origins = if precomputed.is_some() {
        HashMap::new()
    } else {
        origins_of_files(&files)
    };
    let by_name = by_name_of(&origins);
    let table = digests_path(dst);
    let _ = std::fs::remove_file(&table);
    let mut placed: Placed = BTreeMap::new();
    let mut tail_sha = String::new();
    let part = dst.with_extension("img.part");
    let res = (|| -> std::io::Result<(u64, usize, u64)> {
        let f = File::create(&part)?;
        let mut w = std::io::BufWriter::with_capacity(COPY, f);
        let mut off = HEAD;
        w.write_all(&[0u8; HEAD as usize])?;
        let mut ents: Vec<Placement> = Vec::with_capacity(files.len());
        let mut seen_hashes: HashMap<[u8; 32], Placement> = HashMap::new();
        let mut saved_bytes = 0u64;
        const ZERO_PAD: [u8; 16] = [0u8; 16];

        // as `write_image_with_origins`: a chunk holds its files' bytes and, for plain entries, an open file each (iOS gives a process 256)
        for chunk in files.chunks(128) {
            // Pre-decompress each distinct PackCas digest and Packed file in this chunk ONCE in parallel
            // instead of 3-4x per shader (one per _b.json / _b.* / _bx / _bf file).
            let mut pack_keys: Vec<(&Arc<crate::packcas::PackCas>, &str)> = Vec::new();
            let mut seen_pack: HashMap<(usize, &str), usize> = HashMap::new();
            let mut packed_paths: Vec<&PathBuf> = Vec::new();
            let mut seen_packed: HashMap<&PathBuf, usize> = HashMap::new();
            let mut range_paths: Vec<&PathBuf> = Vec::new();
            let mut seen_range: HashMap<&PathBuf, usize> = HashMap::new();
            for (_, src) in chunk {
                match src {
                    Source::PackCas { pack, digest, .. } => {
                        let pk = (Arc::as_ptr(pack) as usize, digest.as_str());
                        seen_pack.entry(pk).or_insert_with(|| {
                            let idx = pack_keys.len();
                            pack_keys.push((pack, digest.as_str()));
                            idx
                        });
                    }
                    Source::Packed { path, .. } => {
                        seen_packed.entry(path).or_insert_with(|| {
                            let idx = packed_paths.len();
                            packed_paths.push(path);
                            idx
                        });
                    }
                    Source::Range { path, .. } => {
                        seen_range.entry(path).or_insert_with(|| {
                            let idx = range_paths.len();
                            range_paths.push(path);
                            idx
                        });
                    }
                    _ => {}
                }
            }
            let range_files: Vec<File> = range_paths
                .iter()
                .map(File::open)
                .collect::<std::io::Result<Vec<_>>>()?;
            let unpacked_pack: Vec<std::io::Result<HashMap<String, Vec<u8>>>> = pack_keys
                .par_iter()
                .map(|(pack, digest)| {
                    let (_, entry_files) = pack
                        .get(digest)
                        .map_err(std::io::Error::from)?
                        .ok_or_else(|| {
                            std::io::Error::new(
                                std::io::ErrorKind::NotFound,
                                format!("pack entry missing for {digest}"),
                            )
                        })?;
                    Ok(entry_files.into_iter().collect())
                })
                .collect();
            let unpacked_packed: Vec<std::io::Result<Vec<u8>>> = packed_paths
                .par_iter()
                .map(|p| crate::cache::read_unpacked(p))
                .collect();
            let unpacked_pack: Vec<HashMap<String, Vec<u8>>> = unpacked_pack
                .into_iter()
                .collect::<std::io::Result<Vec<_>>>(
            )?;
            let unpacked_packed: Vec<Vec<u8>> = unpacked_packed
                .into_iter()
                .collect::<std::io::Result<Vec<_>>>()?;

            type Prepared = (Option<Vec<u8>>, [u8; 32]);
            // the bytes a file is stored as when they are not its source's, and the sha256 of what is stored
            let prepare = |name: &str, b: &[u8]| -> std::io::Result<Prepared> {
                let b = ibuilder_libpack::stored(name, b, pack)?;
                let hash = Sha256::digest(&b).into();
                Ok(match b {
                    Cow::Borrowed(_) => (None, hash),
                    Cow::Owned(b) => (Some(b), hash),
                })
            };
            let prepared: Vec<std::io::Result<Prepared>> = chunk
                .par_iter()
                .map(|(name, src)| match src {
                    Source::PackCas {
                        pack,
                        digest,
                        name: entry_name,
                        ..
                    } => {
                        let idx = seen_pack[&(Arc::as_ptr(pack) as usize, digest.as_str())];
                        let slice = unpacked_pack[idx]
                            .get(entry_name)
                            .map(|b| b.as_slice())
                            .ok_or_else(|| {
                                std::io::Error::new(
                                    std::io::ErrorKind::NotFound,
                                    format!("file missing in pack entry for {name}"),
                                )
                            })?;
                        prepare(name, slice)
                    }
                    Source::Packed { path, off: at, len } => {
                        let idx = seen_packed[path];
                        let raw = &unpacked_packed[idx];
                        let slice = raw
                            .get(*at as usize..(*at + *len) as usize)
                            .ok_or_else(|| std::io::Error::other(format!("short packed {name}")))?;
                        prepare(name, slice)
                    }
                    Source::Bytes(b) => prepare(name, b),
                    Source::Range { path, off: at, len } => {
                        let f = &range_files[seen_range[path]];
                        let mut buf = vec![0u8; *len as usize];
                        #[cfg(unix)]
                        {
                            use std::os::unix::fs::FileExt;
                            f.read_exact_at(&mut buf, *at)?;
                        }
                        #[cfg(not(unix))]
                        {
                            let mut f2 = File::open(path)?;
                            f2.seek(SeekFrom::Start(*at))?;
                            f2.read_exact(&mut buf)?;
                        }
                        let (packed, hash) = prepare(name, &buf)?;
                        Ok((Some(packed.unwrap_or(buf)), hash))
                    }
                })
                .collect();
            for ((name, src), item) in chunk.iter().zip(prepared) {
                let (owned_data, hash) = item?;
                if let Some(&(prev_off, prev_len, flags)) = seen_hashes.get(&hash) {
                    saved_bytes += prev_len;
                    ents.push((prev_off, prev_len, flags));
                    if let Some((d, meta, names)) =
                        shader_of(&origins, &by_name, precomputed, src, name)
                    {
                        placed
                            .entry(d)
                            .or_insert_with(|| (meta, names, Vec::new()))
                            .2
                            .push((name.clone(), prev_off, prev_len));
                    }
                    continue;
                }
                let slice: &[u8] = match (&owned_data, src) {
                    (Some(d), _) => d.as_slice(),
                    (None, Source::Bytes(b)) => b.as_slice(),
                    (
                        None,
                        Source::PackCas {
                            pack,
                            digest,
                            name: entry_name,
                            ..
                        },
                    ) => {
                        let idx = seen_pack[&(Arc::as_ptr(pack) as usize, digest.as_str())];
                        unpacked_pack[idx][entry_name].as_slice()
                    }
                    (None, Source::Packed { path, off: at, len }) => {
                        let idx = seen_packed[path];
                        &unpacked_packed[idx][*at as usize..(*at + *len) as usize]
                    }
                    (None, _) => unreachable!(),
                };
                let pad = (romfs::ALIGN - off % romfs::ALIGN) % romfs::ALIGN;
                if pad > 0 {
                    w.write_all(&ZERO_PAD[..pad as usize])?;
                    off += pad;
                }
                w.write_all(slice)?;
                let len = slice.len() as u64;
                let flags = ibuilder_libpack::entry_flags(slice);
                seen_hashes.insert(hash, (off, len, flags));
                if let Some((d, meta, names)) =
                    shader_of(&origins, &by_name, precomputed, src, name)
                {
                    placed
                        .entry(d)
                        .or_insert_with(|| (meta, names, Vec::new()))
                        .2
                        .push((name.clone(), off, len));
                }
                ents.push((off, len, flags));
                off += len;
            }
        }
        let pad = (romfs::ALIGN - off % romfs::ALIGN) % romfs::ALIGN;
        if pad > 0 {
            w.write_all(&ZERO_PAD[..pad as usize])?;
            off += pad;
        }
        let mut pool: Vec<u8> = Vec::new();
        let mut idx: Vec<u8> = Vec::with_capacity((files.len() + 1) * 24);
        idx.extend_from_slice(&1u64.to_le_bytes());
        idx.extend_from_slice(&(files.len() as u64).to_le_bytes());
        idx.extend_from_slice(&[0u8; 8]);
        for ((name, _), (a, b, flags)) in files.iter().zip(&ents) {
            idx.extend_from_slice(&a.to_le_bytes());
            idx.extend_from_slice(&b.to_le_bytes());
            idx.extend_from_slice(&(pool.len() as u32).to_le_bytes());
            idx.extend_from_slice(&(name.len() as u16).to_le_bytes());
            idx.push(1);
            idx.push(*flags);
            pool.extend_from_slice(name.as_bytes());
        }
        w.write_all(&idx)?;
        w.write_all(&pool)?;
        tail_sha = tail_sha_of(&idx, &pool);
        let mut f = w.into_inner().map_err(|e| e.into_error())?;
        f.seek(SeekFrom::Start(0))?;
        f.write_all(&romfs::header(
            off,
            (idx.len() + pool.len()) as u64,
            files.len() as u64 + 1,
        ))?;
        f.flush()?;
        Ok((
            off + (idx.len() + pool.len()) as u64,
            files.len(),
            saved_bytes,
        ))
    })();
    match res {
        Ok(r) => {
            std::fs::rename(&part, dst).inspect_err(|_| {
                let _ = std::fs::remove_file(&part);
            })?;
            write_digests(&table, dst, &tail_sha, placed);
            Ok(r)
        }
        Err(e) => {
            let _ = std::fs::remove_file(&part);
            Err(e)
        }
    }
}

/// The digests table of an image just written: a line for every shader whose files are ALL in the image (a name with a tab or a line break in it cannot be written, and its shader
/// gets no line). A table that cannot be written is left out (the next build translates those shaders, as before the table existed).
fn write_digests(table: &Path, image: &Path, tail_sha: &str, placed: Placed) {
    let Ok(m) = std::fs::metadata(image) else {
        return;
    };
    let mut text = format!(
        "{DIGESTS_MAGIC}\t{}\t{}\t{tail_sha}\n",
        m.len(),
        mtime_ns(&m)
    );
    let mut n = 0usize;
    for (digest, (meta, names, mut got)) in placed {
        let mut want = names.clone();
        want.sort();
        got.sort();
        let have: Vec<&String> = got.iter().map(|g| &g.0).collect();
        if have != want.iter().collect::<Vec<_>>()
            || got.iter().any(|g| g.0.contains(['\t', '\n', '\r']))
            || meta.contains(['\t', '\n', '\r'])
        {
            continue;
        }
        text.push_str(&digest);
        text.push('\t');
        text.push_str(&meta);
        for (name, off, len) in &got {
            text.push_str(&format!("\t{name}\t{off}\t{len}"));
        }
        text.push('\n');
        n += 1;
    }
    if n > 0 && write_atomic(table, text.as_bytes()).is_err() {
        let _ = std::fs::remove_file(table);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_image_from_packed_entries_is_the_image_from_plain_ones_and_has_the_same_table() {
        use crate::cache::{Meta, encode, encode_packed};
        let dir = std::env::temp_dir().join(format!("ibsb-libpk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for sub in ["plain", "packed"] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
        }
        let msl = |n: usize| -> Vec<u8> {
            (0..n)
                .flat_map(|i| format!("float _{i} = in.m_{}.x;\n", i % 7).into_bytes())
                .collect()
        };
        let meta = Meta {
            c1: vec![],
            cb: None,
            tables: true,
            locs: vec![1],
        };
        let mut srcs: [Vec<(String, Source)>; 2] = [Vec::new(), Vec::new()];
        for (i, digest) in ["a".repeat(64), "b".repeat(64), "c".repeat(64)]
            .iter()
            .enumerate()
        {
            let k = format!("{i}00000000000000{i}");
            let files = vec![
                (
                    format!("{k}_b.json"),
                    format!("{{\"k\": {i}}}").into_bytes(),
                ),
                (format!("{k}_b.metal"), msl(300 + 100 * i)),
                (format!("{k}_bx.metal"), msl(50)),
            ];
            let plain = dir.join("plain").join(digest);
            let packed = dir.join("packed").join(digest);
            std::fs::write(&plain, encode(&meta, &files)).unwrap();
            std::fs::write(&packed, encode_packed(&meta, &files).unwrap()).unwrap();
            let st = crate::cache::read_header(&plain).unwrap();
            let pk = crate::cache::read_packed_header(&packed).unwrap();
            assert_eq!(st.files.len(), pk.files.len());
            for (a, b) in st.files.iter().zip(&pk.files) {
                srcs[0].push((
                    a.0.clone(),
                    Source::Range {
                        path: plain.clone(),
                        off: a.1,
                        len: a.2,
                    },
                ));
                srcs[1].push((
                    b.0.clone(),
                    Source::Packed {
                        path: packed.clone(),
                        off: b.1,
                        len: b.2,
                    },
                ));
            }
        }
        let [a, b] = srcs;
        let (ia, ib) = (dir.join("a.img"), dir.join("b.img"));
        write_image(a, &ia).unwrap();
        write_image(b, &ib).unwrap();
        assert_eq!(std::fs::read(&ia).unwrap(), std::fs::read(&ib).unwrap());
        // the digests tables name the same shaders, files and places (the image is the same size and the time stamps differ: the first line is its own)
        let (ta, tb) = (
            std::fs::read_to_string(digests_path(&ia)).unwrap(),
            std::fs::read_to_string(digests_path(&ib)).unwrap(),
        );
        assert_eq!(
            ta.lines().skip(1).collect::<Vec<_>>(),
            tb.lines().skip(1).collect::<Vec<_>>()
        );
        assert_eq!(ta.lines().count(), 4, "a line per shader");
        // an entry that is not whole stops the write with the file's name (the build then fails as it does for a vanished plain entry)
        let bad = dir.join("packed").join("c".repeat(64));
        let cut = std::fs::read(&bad).unwrap();
        std::fs::write(&bad, &cut[..cut.len() - 8]).unwrap();
        let err = write_image(
            vec![(
                "x".into(),
                Source::Packed {
                    path: bad,
                    off: 0,
                    len: 3,
                },
            )],
            &dir.join("c.img"),
        )
        .unwrap_err();
        assert!(err.to_string().contains("the file of x"), "{err}");
        assert!(!dir.join("c.img.part").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn streamed_image_equals_the_in_memory_writer_and_reads_back() {
        let dir = std::env::temp_dir().join(format!("ibsb-lib-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let blob = dir.join("blob");
        let data: Vec<u8> = (0..5000u32).map(|i| (i * 7) as u8).collect();
        std::fs::write(&blob, &data).unwrap();
        let names = [
            "b.json",
            "a_b.metal",
            "c1_full.tsv",
            "0123456789abcdef_b.metal",
            "z",
        ];
        let sources: Vec<(String, Source)> = names
            .iter()
            .enumerate()
            .map(|(i, n)| {
                (
                    n.to_string(),
                    if i % 2 == 0 {
                        Source::Range {
                            path: blob.clone(),
                            off: i as u64 * 100,
                            len: 1000 + i as u64,
                        }
                    } else {
                        Source::Bytes(vec![i as u8; 33 + i])
                    },
                )
            })
            .collect();
        let want: Vec<(String, Vec<u8>)> = sources
            .iter()
            .map(|(n, s)| {
                (
                    n.clone(),
                    match s {
                        Source::Bytes(b) => b.clone(),
                        Source::Range { off, len, .. } | Source::Packed { off, len, .. } => {
                            data[*off as usize..(*off + *len) as usize].to_vec()
                        }
                        Source::PackCas { .. } => unreachable!(),
                    },
                )
            })
            .collect();
        let a = dir.join("a.img");
        let b = dir.join("b.img");
        let (size, n) = write_image(sources, &a).unwrap();
        romfs::write_image_file(want.clone(), &b).unwrap();
        let (ba, bb) = (std::fs::read(&a).unwrap(), std::fs::read(&b).unwrap());
        assert_eq!(ba, bb);
        assert_eq!((size, n), (ba.len() as u64, 5));
        let img = romfs::Image::open(&ba).unwrap();
        for (name, bytes) in &want {
            assert_eq!(img.bytes(img.find(name).unwrap()), &bytes[..]);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_failed_write_or_rename_leaves_no_part() {
        // nxnative e3f2d21f: a write that fails (a full drive) gives its space back. A rename onto a non-empty folder fails after the whole .part was written
        let dir = std::env::temp_dir().join(format!("ibsb-part-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let dst = dir.join("b-x.img");
        std::fs::create_dir_all(dst.join("occupied")).unwrap();
        let e = write_image(vec![("a".into(), Source::Bytes(vec![1; 100]))], &dst).unwrap_err();
        assert!(
            !dir.join("b-x.img.part").exists(),
            "the .part of a failed rename stays: {e}"
        );
        // a source that cannot be read: the copy stops halfway
        let gone = Source::Range {
            path: dir.join("missing"),
            off: 0,
            len: 10,
        };
        let dst2 = dir.join("c.img");
        write_image(
            vec![
                ("a".into(), Source::Bytes(vec![2; 4096])),
                ("b".into(), gone),
            ],
            &dst2,
        )
        .unwrap_err();
        assert!(!dir.join("c.img.part").exists() && !dst2.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn dedup_image_shares_identical_extents() {
        let dir = std::env::temp_dir().join(format!("ibsb-dedup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let body = b"fragment float4 main0() { return float4(0.5); }\n".repeat(40);
        let img_path = dir.join("b-dedup.img");
        let (size, count, saved) = write_image_dedup(
            vec![
                ("aaaa_b.metal".into(), Source::Bytes(body.clone())),
                ("aaaa_bx.metal".into(), Source::Bytes(body.clone())),
                ("aaaa_bf.metal".into(), Source::Bytes(body.clone())),
            ],
            &img_path,
        )
        .unwrap();
        assert_eq!(count, 3);
        assert_eq!(saved, body.len() as u64 * 2);
        assert!(size < body.len() as u64 * 2);
        let img_bytes = std::fs::read(&img_path).unwrap();
        let img = romfs::Image::open(&img_bytes).unwrap();
        assert_eq!(img.bytes(img.find("aaaa_b.metal").unwrap()), &body[..]);
        assert_eq!(img.bytes(img.find("aaaa_bx.metal").unwrap()), &body[..]);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_dedup_image_has_a_digests_table_and_never_keeps_a_stale_one() {
        use crate::cache::{Meta, encode};
        let dir = std::env::temp_dir().join(format!("ibsb-dedup-table-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let body = b"fragment float4 main0() { return float4(0.25); }\n".repeat(30);
        let meta = Meta {
            tables: true,
            locs: vec![1],
            ..Default::default()
        };
        // two shaders whose `_b.metal` are the same bytes (so their extents are shared) and whose json differ
        let mut srcs = Vec::new();
        type Entry = (String, Vec<(String, Vec<u8>)>);
        let mut want: Vec<Entry> = Vec::new();
        for (i, digest) in ["a".repeat(64), "b".repeat(64)].iter().enumerate() {
            let k = format!("{i}0000000000000{i}");
            let files = vec![
                (
                    format!("{k}_b.json"),
                    format!("{{\"k\": {i}}}").into_bytes(),
                ),
                (format!("{k}_b.metal"), body.clone()),
            ];
            let path = dir.join(digest);
            std::fs::write(&path, encode(&meta, &files)).unwrap();
            let st = crate::cache::read_header(&path).unwrap();
            for (n, off, len) in &st.files {
                srcs.push((
                    n.clone(),
                    Source::Range {
                        path: path.clone(),
                        off: *off,
                        len: *len,
                    },
                ));
            }
            want.push((digest.clone(), files));
        }
        let img = dir.join("b-chain.img");
        // a table from an earlier build is at the destination: it is of the old image, and must not outlive it
        std::fs::write(digests_path(&img), b"stale").unwrap();
        let (_, _, saved) = write_image_dedup(srcs.clone(), &img).unwrap();
        assert_eq!(
            saved,
            body.len() as u64,
            "the identical extent is stored once"
        );
        let table = std::fs::read_to_string(digests_path(&img)).unwrap();
        assert!(
            table.starts_with(DIGESTS_MAGIC),
            "a table is written for the dedup image: {table}"
        );
        assert_eq!(table.lines().count(), 3, "a line per shader");
        // the table is believed (it is tied to this image) and serves both shaders' bytes, the shared extent included
        let prev = Previous::open(&img).unwrap();
        assert_eq!(prev.len(), 2);
        for (digest, files) in &want {
            let st = prev.lookup(digest).expect("served from the old image");
            assert_eq!(&st.read_all().unwrap(), files);
        }
        // the plain writer's table lists the same shaders
        let plain = dir.join("plain.img");
        write_image(srcs, &plain).unwrap();
        let tp = std::fs::read_to_string(digests_path(&plain)).unwrap();
        assert_eq!(tp.lines().count(), table.lines().count());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A compressed library (`ibuilder_libpack`) is the plain one to every reader: the same files, the same table, a rebuild that takes its unchanged shaders from it, compressed or not. Turning the
    /// compression off gives back the plain image byte for byte.
    #[test]
    fn a_compressed_library_is_the_plain_one_to_its_readers() {
        use crate::cache::{Meta, encode};
        use std::io::Read;
        let dir = ibuilder_testkit::temp_dir().join("lib-pack");
        std::fs::create_dir_all(&dir).unwrap();
        let mut srcs = Vec::new();
        let mut want = Vec::new();
        for i in 0..150usize {
            // more files than a chunk of the writer, a source shared by every third shader, a compiled library, a small file
            let k = format!("{:016x}", i * 0x1234_5678_9abc);
            let body = format!(
                "fragment float4 main{}() {{ return float4(0.25); }}\n",
                i % 3
            );
            let files = vec![
                (
                    format!("{k}_b.json"),
                    format!("{{\"k\": [{}{i}]}}", "1, 2, 3, 4, ".repeat(60)).into_bytes(),
                ),
                (
                    format!("{k}_b.metallib"),
                    [b"MTLB".to_vec(), vec![i as u8; 900]].concat(),
                ),
                (format!("{k}_bd.metal"), body.repeat(40).into_bytes()),
                (format!("{k}_bf.metal"), b"small".to_vec()),
            ];
            let path = dir.join(format!("{i:064x}"));
            std::fs::write(
                &path,
                encode(
                    &Meta {
                        tables: true,
                        ..Default::default()
                    },
                    &files,
                ),
            )
            .unwrap();
            for (n, off, len) in crate::cache::read_header(&path).unwrap().files {
                srcs.push((
                    n,
                    Source::Range {
                        path: path.clone(),
                        off,
                        len,
                    },
                ));
            }
            want.push((format!("{i:064x}"), files));
        }
        srcs.push(("cb_extent.tsv".into(), Source::Bytes(b"a\tb\n".repeat(400))));
        let write = |name: &str, srcs: Vec<(String, Source)>, dedup: bool, pack: bool| {
            let img = dir.join(name);
            if dedup {
                write_image_dedup_with_origins(srcs, &img, None, pack).unwrap();
            } else {
                write_image_with_origins(srcs, &img, None, pack).unwrap();
            }
            img
        };
        // what a rebuild takes from an earlier library
        let again = |img: &Path| {
            let prev = Previous::open(img).unwrap();
            assert_eq!(prev.len(), want.len());
            let mut srcs = Vec::new();
            for (digest, files) in &want {
                let st = prev.lookup(digest).unwrap();
                assert_eq!(&st.read_all().unwrap(), files);
                for (n, bytes) in files {
                    assert_eq!(&st.read(n).unwrap().unwrap(), bytes);
                }
                for (n, off, len) in st.files {
                    srcs.push((
                        n,
                        Source::Range {
                            path: img.to_path_buf(),
                            off,
                            len,
                        },
                    ));
                }
            }
            srcs.push(("cb_extent.tsv".into(), Source::Bytes(b"a\tb\n".repeat(400))));
            srcs
        };
        for dedup in [true, false] {
            let name = |n: &str| format!("{n}-{dedup}.img");
            let plain = write(&name("plain"), srcs.clone(), dedup, false);
            let packed = write(&name("packed"), srcs.clone(), dedup, true);
            let (p, q) = (
                std::fs::read(&plain).unwrap(),
                std::fs::read(&packed).unwrap(),
            );
            assert!(q.len() < p.len() * 2 / 3, "{} {}", q.len(), p.len());
            let (a, b) = (
                romfs::Image::open(&p).unwrap(),
                romfs::Image::open(&q).unwrap(),
            );
            for (x, y) in a.files.iter().zip(&b.files) {
                assert_eq!(x.name, y.name);
                let stored = b.bytes(y);
                assert_eq!(
                    ibuilder_libpack::plain(stored.to_vec()).unwrap(),
                    a.bytes(x)
                );
                let text = x.name.ends_with("_b.json") || x.name.ends_with("_bd.metal");
                assert_eq!(ibuilder_libpack::is_record(stored), text, "{}", x.name);
            }
            // compressed -> compressed, compressed -> plain, plain -> compressed
            assert_eq!(
                std::fs::read(write(&name("q2"), again(&packed), dedup, true)).unwrap(),
                q
            );
            assert_eq!(
                std::fs::read(write(&name("p2"), again(&packed), dedup, false)).unwrap(),
                p
            );
            assert_eq!(
                std::fs::read(write(&name("q3"), again(&plain), dedup, true)).unwrap(),
                q
            );
            // as an export reads it: the same plain image when identical files share their place, the same files when not
            let mut x = ibuilder_libpack::expanded(File::open(&packed).unwrap())
                .unwrap()
                .unwrap();
            let (size, mut out) = (x.size(), Vec::new());
            x.read_to_end(&mut out).unwrap();
            assert_eq!(size, out.len() as u64);
            if dedup {
                assert_eq!(out, p);
            }
            let x = romfs::Image::open(&out).unwrap();
            for (f, g) in a.files.iter().zip(&x.files) {
                assert_eq!((&f.name, a.bytes(f)), (&g.name, x.bytes(g)));
            }
            assert!(
                ibuilder_libpack::expanded(File::open(&plain).unwrap())
                    .unwrap()
                    .is_none()
            );
        }
        // a damaged record is not taken from the old library: its shader is made again
        let prev = dir.join("q2-true.img");
        let mut b = std::fs::read(&prev).unwrap();
        let hurt = &want[7];
        let name = &hurt.1[0].0;
        let at = {
            let img = romfs::Image::open(&b).unwrap();
            img.find(name).unwrap().off as usize
        };
        b[at + 8] ^= 1;
        let when = std::fs::metadata(&prev).unwrap().modified().unwrap();
        std::fs::write(&prev, b).unwrap();
        let f = File::options().write(true).open(&prev).unwrap();
        f.set_modified(when).unwrap(); // the damage of a storage cell, which no date tells
        let old = Previous::open(&prev).unwrap();
        for w in &want {
            assert_eq!(old.lookup(&w.0).is_some(), w.0 != hurt.0);
        }
        // and one read by nothing before stops the build that would copy it out, with its reason, and leaves nothing behind
        let bad = dir.join("packed-true.img");
        let mut b = std::fs::read(&bad).unwrap();
        let at = b
            .windows(8)
            .position(|w| w == ibuilder_libpack::MAGIC)
            .unwrap();
        b[at + 8] ^= 1;
        std::fs::write(&bad, b).unwrap();
        let files = vec![(
            "x_b.json".to_string(),
            Source::Range {
                path: bad,
                off: at as u64,
                len: 200,
            },
        )];
        let e =
            write_image_dedup_with_origins(files, &dir.join("no.img"), None, false).unwrap_err();
        assert!(
            e.to_string().starts_with("compressed library file: "),
            "{e}"
        );
        assert!(!dir.join("no.img").exists() && !dir.join("no.img.part").exists());
    }
}
