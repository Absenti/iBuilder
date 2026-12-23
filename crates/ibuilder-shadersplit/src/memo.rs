//! `JobMemo`: the split's finished jobs kept on disk, so a split the OS ended half way (iOS ends the app for memory: SIGKILL, nothing logged) does not start over.
//!
//! The Python pickles each job's result under a digest of the job (the function's name and the repr of its arguments); a later run of the same split takes it from there. A file is
//! written whole (tmp, then rename), so a kill leaves a job done or not done, never half. The caller owns what the folder is valid for (same game files, DLC, split version).
//! The format here is this crate's own (`SSMEMO02`): the same results, not Python pickles; a folder left by the Python app is not read (`pipeline`: the signature includes the split version).

use crate::ctl::St;
use crate::scan_types::{Extra, FileResult, Pair, PairKind, Shader};
use crate::unity::{Node, Trees};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

const MAGIC: &[u8; 8] = b"SSMEMO02"; // 02: pair kinds (geo, mesh, cover) and deferred trees (nxnative 34a7b06)

/// Exact byte offsets of one shader's control section and code area inside a committed `SSMEMO02` `.job` file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemoSpan {
    pub ctl_off: u64,
    pub nctl: u32,
    pub code_off: u64,
    pub ncode: u32,
}

pub struct JobMemo {
    folder: PathBuf,
    pub hits: AtomicUsize,
    pub runs: AtomicUsize,
}

impl JobMemo {
    /// Opens (creating) the folder; what a kill left half written is removed
    pub fn open(folder: &Path) -> std::io::Result<JobMemo> {
        fs::create_dir_all(folder)?;
        for e in fs::read_dir(folder)? {
            let e = e?;
            if e.file_name().to_string_lossy().contains(".tmp") {
                let _ = fs::remove_file(e.path());
            }
        }
        Ok(JobMemo {
            folder: folder.to_path_buf(),
            hits: AtomicUsize::new(0),
            runs: AtomicUsize::new(0),
        })
    }

    pub fn key(parts: &[&str]) -> String {
        let mut h = Sha256::new();
        for p in parts {
            h.update((p.len() as u64).to_le_bytes());
            h.update(p.as_bytes());
        }
        crate::bytes::hex(&h.finalize()[..16])
    }

    fn path(&self, key: &str) -> PathBuf {
        self.folder.join(format!("{key}.job"))
    }

    /// The result of a finished job, or None (absent or damaged: the job runs again). The file is decoded as it is read: a job's result is never held twice (raw bytes and decoded).
    pub fn get(&self, key: &str) -> Option<Vec<FileResult>> {
        self.get_with_spans(key).map(|(v, _, _)| v)
    }

    /// Like [`Self::get`], also returning the committed `.job` file path and per-shader byte spans
    /// inside that file so the split can read shader bytes directly instead of duplicating them into `Spill`.
    pub fn get_with_spans(
        &self,
        key: &str,
    ) -> Option<(Vec<FileResult>, PathBuf, Vec<Vec<MemoSpan>>)> {
        let p = self.path(key);
        let f = fs::File::open(&p).ok()?;
        let len = f.metadata().ok()?.len();
        match decode_from_with_spans(std::io::BufReader::with_capacity(64 << 10, f), len) {
            Some((v, spans)) => {
                self.hits.fetch_add(1, Ordering::Relaxed);
                Some((v, p, spans))
            }
            None => {
                let _ = fs::remove_file(&p);
                None
            }
        }
    }

    /// Keeps a finished job's result. The file is encoded as it is written: the result is not copied into one more buffer first.
    /// Returns `true` if the `.job` file was atomically committed on disk, `false` if writing or renaming failed (e.g. disk full).
    pub fn put(&self, key: &str, value: &[FileResult]) -> bool {
        self.put_with_spans(key, value).is_some()
    }

    /// Like [`Self::put`], returning `Some((path, spans))` iff the `.job` file was flushed and
    /// atomically renamed into place. Returns `None` on I/O failure so callers can fall back to `Spill`.
    pub fn put_with_spans(
        &self,
        key: &str,
        value: &[FileResult],
    ) -> Option<(PathBuf, Vec<Vec<MemoSpan>>)> {
        let path = self.path(key);
        let tmp = self.folder.join(format!(
            "{key}.job.tmp-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let r = (|| -> std::io::Result<Vec<Vec<MemoSpan>>> {
            let mut w = std::io::BufWriter::with_capacity(64 << 10, fs::File::create(&tmp)?);
            let spans = encode_to_with_spans(&mut w, value)?;
            w.flush()?;
            drop(w);
            fs::rename(&tmp, &path)?;
            Ok(spans)
        })();
        self.runs.fetch_add(1, Ordering::Relaxed);
        match r {
            Ok(spans) => Some((path, spans)),
            Err(_) => {
                let _ = fs::remove_file(&tmp); // a full drive: the job just is not kept
                None
            }
        }
    }

    /// Computes a deterministic fingerprint over the split's input identity (version, game id, and
    /// `(label, byte_len, mtime_secs)` for every RomFS/update/DLC/main input).
    pub fn fingerprint(split_ver: &str, game_id: &str, inputs: &[(&str, u64, u64)]) -> String {
        let mut h = Sha256::new();
        h.update(b"SSFP01\0");
        h.update((split_ver.len() as u64).to_le_bytes());
        h.update(split_ver.as_bytes());
        h.update((game_id.len() as u64).to_le_bytes());
        h.update(game_id.as_bytes());
        let mut sorted: Vec<(&str, u64, u64)> = inputs.to_vec();
        sorted.sort_unstable();
        h.update((sorted.len() as u64).to_le_bytes());
        for (label, len, mtime) in sorted {
            h.update((label.len() as u64).to_le_bytes());
            h.update(label.as_bytes());
            h.update(len.to_le_bytes());
            h.update(mtime.to_le_bytes());
        }
        crate::bytes::hex(&h.finalize()[..16])
    }

    /// Validates that `self.folder` matches `expected_fp`. If a different fingerprint is recorded
    /// (game update, DLC added/removed, or reader version bump), stale `.job` files are purged so
    /// the folder can be safely kept across rebuilds without returning stale scan results.
    /// Returns `true` if the existing cache matched, `false` if it was invalidated/initialized.
    pub fn validate_or_invalidate(&self, expected_fp: &str) -> std::io::Result<bool> {
        let fp_path = self.folder.join("scan-fingerprint.txt");
        if let Ok(existing) = fs::read_to_string(&fp_path)
            && existing.trim() == expected_fp
        {
            return Ok(true);
        }
        if let Ok(entries) = fs::read_dir(&self.folder) {
            for e in entries.flatten() {
                let name = e.file_name();
                let s = name.to_string_lossy();
                if s.ends_with(".job") || s.contains(".tmp") {
                    let _ = fs::remove_file(e.path());
                }
            }
        }
        write_atomic(&fp_path, |w| {
            w.write_all(expected_fp.as_bytes())?;
            w.write_all(b"\n")
        })?;
        Ok(false)
    }
}

/// Writes `path` whole or not at all (review r2, N7): what `fill` writes goes to `<path>.part` in the same folder, and that is renamed over `path` once it is complete and flushed. On any failure the
/// `.part` is removed and the old `path` is as it was, so a file a later step reads is never half written (a kill leaves a `.part`, which the next write replaces). A `.part` that cannot be created or
/// a `path` that cannot be replaced (a directory in the way) is the `Err`.
pub(crate) fn write_atomic(
    path: &Path,
    fill: impl FnOnce(&mut std::io::BufWriter<fs::File>) -> std::io::Result<()>,
) -> std::io::Result<()> {
    let mut name = path.as_os_str().to_owned();
    name.push(".part");
    let part = PathBuf::from(name);
    let r = (|| {
        let mut w = std::io::BufWriter::new(fs::File::create(&part)?);
        fill(&mut w)?;
        w.flush()?;
        drop(w);
        fs::rename(&part, path)
    })();
    if r.is_err() {
        let _ = fs::remove_file(&part);
    }
    r
}

// ---- encoding ---------------------------------------------------------------------------------------------------------------

/// The file's writer: the first write error is kept and the rest of the encoding is skipped (the encoder itself never fails)
struct W<'a, T: Write> {
    out: &'a mut T,
    err: Option<std::io::Error>,
    pos: u64,
}
impl<T: Write> W<'_, T> {
    fn raw(&mut self, b: &[u8]) {
        if self.err.is_none() {
            if let Err(e) = self.out.write_all(b) {
                self.err = Some(e);
            } else {
                self.pos += b.len() as u64;
            }
        }
    }
    fn u8(&mut self, v: u8) {
        self.raw(&[v])
    }
    fn u32(&mut self, v: u32) {
        self.raw(&v.to_le_bytes())
    }
    fn bytes(&mut self, b: &[u8]) -> u64 {
        self.u32(b.len() as u32);
        let off = self.pos;
        self.raw(b);
        off
    }
    fn str(&mut self, s: &str) {
        let _ = self.bytes(s.as_bytes());
    }
}

fn trees<T: Write>(w: &mut W<'_, T>, t: &Trees) {
    w.u32(t.len() as u32);
    let mut ks: Vec<_> = t.iter().collect();
    ks.sort_by_key(|(k, _)| **k);
    for ((cid, h), root) in ks {
        w.u32(*cid as u32);
        w.raw(h);
        match root {
            Some(n) => {
                w.u8(1);
                node(w, n);
            }
            None => w.u8(0),
        }
    }
}

fn node<T: Write>(w: &mut W<'_, T>, n: &Node) {
    w.str(&n.ty);
    w.str(&n.name);
    w.u32(n.flags as u32);
    w.u32(n.kids.len() as u32);
    for k in &n.kids {
        node(w, k);
    }
}

/// The memo file of a job's results, written to `out`
pub fn encode_to<T: Write>(out: &mut T, rs: &[FileResult]) -> std::io::Result<()> {
    encode_to_with_spans(out, rs).map(|_| ())
}

/// Like [`encode_to`], also returning the exact byte offsets of every shader's `(ctl, code)` payload in `out`.
pub fn encode_to_with_spans<T: Write>(
    out: &mut T,
    rs: &[FileResult],
) -> std::io::Result<Vec<Vec<MemoSpan>>> {
    let mut w = W {
        out,
        err: None,
        pos: 0,
    };
    let mut spans = Vec::with_capacity(rs.len());
    w.raw(MAGIC);
    w.u32(rs.len() as u32);
    for r in rs {
        w.str(&r.rel);
        w.u32(r.uniq.len() as u32);
        let mut file_spans = Vec::with_capacity(r.uniq.len());
        for (k, s) in &r.uniq {
            w.str(k);
            w.str(&s.label);
            w.u8(s.st as u8);
            let ctl_off = w.bytes(&s.ctl);
            let code_off = w.bytes(&s.code);
            file_spans.push(MemoSpan {
                ctl_off,
                nctl: s.ctl.len() as u32,
                code_off,
                ncode: s.code.len() as u32,
            });
        }
        spans.push(file_spans);
        w.u32(r.pairs.len() as u32);
        for p in &r.pairs {
            w.str(&p.a);
            w.str(&p.b);
            w.u8(p.kind as u8);
            if p.kind == PairKind::Mesh {
                w.str(&p.c);
            }
        }
        match &r.extra {
            Extra::Trees(t) => {
                w.u8(0);
                trees(&mut w, t);
            }
            Extra::Defer(t, entries) => {
                w.u8(1);
                trees(&mut w, t);
                match entries {
                    Some(es) => {
                        w.u8(1);
                        w.u32(es.len() as u32);
                        for &e in es {
                            w.u32(e as u32);
                        }
                    }
                    None => w.u8(0),
                }
            }
            Extra::Unreadable { why, count } => {
                w.u8(2);
                w.str(why);
                w.u32(*count as u32);
            }
        }
    }
    match w.err {
        Some(e) => Err(e),
        None => Ok(spans),
    }
}

pub fn encode(rs: &[FileResult]) -> Vec<u8> {
    let mut v = Vec::new();
    let _ = encode_to(&mut v, rs); // a Vec does not fail
    v
}

/// What a damaged file must not be able to make this reader do: allocate what it claims
struct R<T: Read> {
    inp: T,
    /// bytes of the file not yet read: a length field larger than this is damage, whatever it says
    left: u64,
    pos: u64,
}
impl<T: Read> R<T> {
    fn take(&mut self, n: usize) -> Option<Vec<u8>> {
        if n as u64 > self.left {
            return None;
        }
        let mut v = vec![0u8; n];
        self.inp.read_exact(&mut v).ok()?;
        self.left -= n as u64;
        self.pos += n as u64;
        Some(v)
    }
    fn fixed<const N: usize>(&mut self) -> Option<[u8; N]> {
        if N as u64 > self.left {
            return None;
        }
        let mut b = [0u8; N];
        self.inp.read_exact(&mut b).ok()?;
        self.left -= N as u64;
        self.pos += N as u64;
        Some(b)
    }
    fn u8(&mut self) -> Option<u8> {
        Some(self.fixed::<1>()?[0])
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.fixed::<4>()?))
    }
    fn bytes_with_off(&mut self) -> Option<(u64, Vec<u8>)> {
        let n = self.u32()? as usize;
        let off = self.pos;
        let v = self.take(n)?;
        Some((off, v))
    }
    fn bytes(&mut self) -> Option<Vec<u8>> {
        Some(self.bytes_with_off()?.1)
    }
    fn str(&mut self) -> Option<String> {
        String::from_utf8(self.bytes()?).ok()
    }
}

fn read_node<T: Read>(r: &mut R<T>, depth: usize) -> Option<Node> {
    if depth > 64 {
        return None;
    }
    let (ty, name, flags, n) = (r.str()?, r.str()?, r.u32()? as i32, r.u32()? as usize);
    let mut kids = Vec::new();
    for _ in 0..n {
        kids.push(read_node(r, depth + 1)?);
    }
    Some(Node {
        ty,
        name,
        flags,
        kids,
    })
}

fn read_trees<T: Read>(r: &mut R<T>) -> Option<Trees> {
    let nt = r.u32()? as usize;
    let mut t = Trees::new();
    for _ in 0..nt {
        let cid = r.u32()? as i32;
        let h: [u8; 16] = r.fixed::<16>()?;
        let root = if r.u8()? == 1 {
            Some(Arc::new(read_node(r, 0)?))
        } else {
            None
        };
        t.insert((cid, h), root);
    }
    Some(t)
}

/// A job's results from a memo file of `len` bytes, read as it is decoded; None when the file is damaged (any way)
pub fn decode_from<T: Read>(inp: T, len: u64) -> Option<Vec<FileResult>> {
    decode_from_with_spans(inp, len).map(|(rs, _)| rs)
}

/// Like [`decode_from`], also returning the exact byte offsets of every shader's `(ctl, code)` inside the `SSMEMO02` stream.
pub fn decode_from_with_spans<T: Read>(
    inp: T,
    len: u64,
) -> Option<(Vec<FileResult>, Vec<Vec<MemoSpan>>)> {
    let mut r = R {
        inp,
        left: len,
        pos: 0,
    };
    if &r.fixed::<8>()? != MAGIC {
        return None;
    }
    let n = r.u32()? as usize;
    let mut out = Vec::new();
    let mut spans = Vec::new();
    for _ in 0..n {
        let rel = r.str()?;
        let nu = r.u32()? as usize;
        let mut uniq = Vec::new();
        let mut file_spans = Vec::new();
        for _ in 0..nu {
            let key = r.str()?;
            let label = r.str()?;
            let st = match r.u8()? {
                0 => St::Vs,
                1 => St::Hs,
                2 => St::Ds,
                3 => St::Gs,
                4 => St::Ps,
                5 => St::Cs,
                6 => St::Ts,
                7 => St::Ms,
                8 => St::Rt,
                _ => return None,
            };
            let (ctl_off, ctl) = r.bytes_with_off()?;
            let (code_off, code) = r.bytes_with_off()?;
            file_spans.push(MemoSpan {
                ctl_off,
                nctl: ctl.len() as u32,
                code_off,
                ncode: code.len() as u32,
            });
            uniq.push((
                key,
                Shader {
                    label,
                    st,
                    ctl,
                    code,
                },
            ));
        }
        spans.push(file_spans);
        let np = r.u32()? as usize;
        let mut pairs = Vec::new();
        for _ in 0..np {
            let (a, b) = (r.str()?, r.str()?);
            let kind = match r.u8()? {
                0 => PairKind::Var,
                1 => PairKind::Prog,
                2 => PairKind::Cover,
                3 => PairKind::Geo,
                4 => PairKind::Mesh,
                _ => return None,
            };
            let c = if kind == PairKind::Mesh {
                r.str()?
            } else {
                String::new()
            };
            pairs.push(Pair { a, b, kind, c });
        }
        let extra = match r.u8()? {
            0 => Extra::Trees(read_trees(&mut r)?),
            1 => {
                let t = read_trees(&mut r)?;
                let entries = match r.u8()? {
                    0 => None,
                    1 => {
                        let n = r.u32()? as usize;
                        if n as u64 > r.left / 4 {
                            return None;
                        }
                        let mut v = Vec::with_capacity(n);
                        for _ in 0..n {
                            v.push(r.u32()? as usize);
                        }
                        Some(v)
                    }
                    _ => return None,
                };
                Extra::Defer(t, entries)
            }
            2 => Extra::Unreadable {
                why: r.str()?,
                count: r.u32()? as usize,
            },
            _ => return None,
        };
        out.push(FileResult {
            rel,
            uniq,
            pairs,
            extra,
        });
    }
    // the file ends here: no byte left over
    if r.left != 0 {
        return None;
    }
    Some((out, spans))
}

pub fn decode(raw: &[u8]) -> Option<Vec<FileResult>> {
    decode_from(raw, raw.len() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = ibuilder_testkit::temp_dir().join(format!(
            "ibuilder-shadersplit-atomic-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn no_part(d: &Path) -> bool {
        fs::read_dir(d)
            .unwrap()
            .all(|e| !e.unwrap().file_name().to_string_lossy().ends_with(".part"))
    }

    #[test]
    fn a_file_is_replaced_whole_or_not_at_all() {
        let d = dir("whole");
        let f = d.join("t.tsv");
        write_atomic(&f, |w| w.write_all(b"first\n")).unwrap();
        assert_eq!(fs::read(&f).unwrap(), b"first\n");
        assert!(no_part(&d));
        // a fill that fails half way (a full drive): the old bytes stay, the `.part` is gone
        let e = write_atomic(&f, |w| {
            w.write_all(&[7u8; 100_000])?; // more than the BufWriter holds: some of it reached the `.part` file
            Err(std::io::Error::other("disk full"))
        });
        assert_eq!(e.unwrap_err().to_string(), "disk full");
        assert_eq!(fs::read(&f).unwrap(), b"first\n");
        assert!(no_part(&d));
        // a success replaces it
        write_atomic(&f, |w| w.write_all(b"second\n")).unwrap();
        assert_eq!(fs::read(&f).unwrap(), b"second\n");
        assert!(no_part(&d));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_directory_in_the_way_is_an_error_and_leaves_nothing() {
        let d = dir("dir");
        // the final name is a directory: the rename cannot replace it, and the `.part` written to is removed
        fs::create_dir(d.join("t.tsv")).unwrap();
        assert!(write_atomic(&d.join("t.tsv"), |w| w.write_all(b"x")).is_err());
        assert!(d.join("t.tsv").is_dir() && no_part(&d));
        // the `.part` name is a directory: nothing can be written, the old file stays, the directory is not touched
        fs::write(d.join("u.tsv"), b"old").unwrap();
        fs::create_dir(d.join("u.tsv.part")).unwrap();
        assert!(write_atomic(&d.join("u.tsv"), |w| w.write_all(b"new")).is_err());
        assert_eq!(fs::read(d.join("u.tsv")).unwrap(), b"old");
        assert!(d.join("u.tsv.part").is_dir());
        let _ = fs::remove_dir_all(&d);
    }

    #[cfg(unix)]
    #[test]
    fn a_read_only_folder_keeps_the_old_file() {
        use std::os::unix::fs::PermissionsExt;
        let d = dir("ro");
        fs::write(d.join("t.tsv"), b"old").unwrap();
        fs::set_permissions(&d, fs::Permissions::from_mode(0o555)).unwrap();
        let r = write_atomic(&d.join("t.tsv"), |w| w.write_all(b"new"));
        fs::set_permissions(&d, fs::Permissions::from_mode(0o755)).unwrap();
        // a root can write there whatever the mode: then it is a plain success and there is nothing to check
        if r.is_err() {
            assert_eq!(fs::read(d.join("t.tsv")).unwrap(), b"old");
        }
        assert!(no_part(&d));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn scan_fingerprint_reuses_matching_cache_and_invalidates_on_change() {
        let d = dir("fp");
        let memo = JobMemo::open(&d).unwrap();
        let fp1 = JobMemo::fingerprint("v1", "0100ABCD", &[("base", 1000, 42)]);
        assert!(!memo.validate_or_invalidate(&fp1).unwrap());
        memo.put("k1", &[FileResult::empty("a.bin")]);
        assert!(memo.get("k1").is_some());

        // Same fingerprint: cache stays warm.
        assert!(memo.validate_or_invalidate(&fp1).unwrap());
        assert!(memo.get("k1").is_some());

        // Update / DLC change: fingerprint changes, stale .job entries are purged.
        let fp2 = JobMemo::fingerprint("v1", "0100ABCD", &[("base", 1000, 42), ("dlc1", 500, 99)]);
        assert_ne!(fp1, fp2);
        assert!(!memo.validate_or_invalidate(&fp2).unwrap());
        assert!(memo.get("k1").is_none());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn memo_spans_match_file_bytes_and_failed_put_returns_none() {
        let d = dir("spans");
        let memo = JobMemo::open(&d).unwrap();
        let results = vec![
            FileResult {
                rel: "Data/a.bnsh".into(),
                uniq: vec![
                    (
                        "0123456789abcdef".into(),
                        Shader::new("/Data/a.bnsh#0", St::Vs, &[1, 2, 3, 4, 5], &[10, 20, 30]),
                    ),
                    (
                        "fedcba9876543210".into(),
                        Shader::new(
                            "/Data/a.bnsh#1",
                            St::Ps,
                            &[0xaa; 0x50],
                            &(0u8..0x70).collect::<Vec<_>>(),
                        ),
                    ),
                ],
                pairs: vec![Pair::new(
                    "0123456789abcdef",
                    "fedcba9876543210",
                    PairKind::Var,
                )],
                extra: Extra::Trees(Trees::new()),
            },
            FileResult::empty("Data/empty.bin"),
            FileResult {
                rel: "Data/b.bnsh".into(),
                uniq: vec![(
                    "1111222233334444".into(),
                    Shader::new("/Data/b.bnsh#0", St::Cs, &[9; 17], &[7; 33]),
                )],
                pairs: vec![],
                extra: Extra::Trees(Trees::new()),
            },
        ];

        let (put_path, put_spans) = memo.put_with_spans("job1", &results).unwrap();
        let (decoded, get_path, get_spans) = memo.get_with_spans("job1").unwrap();
        assert_eq!(put_path, get_path);
        assert_eq!(put_spans, get_spans);
        assert_eq!(decoded.len(), results.len());

        let raw = fs::read(&put_path).unwrap();
        assert_eq!(&raw[..8], MAGIC);
        for (fr, fspans) in results.iter().zip(&put_spans) {
            assert_eq!(fr.uniq.len(), fspans.len());
            for ((_, sh), sp) in fr.uniq.iter().zip(fspans) {
                assert_eq!(sp.nctl as usize, sh.ctl.len());
                assert_eq!(sp.ncode as usize, sh.code.len());
                assert_eq!(sp.code_off, sp.ctl_off + sp.nctl as u64 + 4);
                let ctl = &raw[sp.ctl_off as usize..sp.ctl_off as usize + sp.nctl as usize];
                let code = &raw[sp.code_off as usize..sp.code_off as usize + sp.ncode as usize];
                assert_eq!(ctl, sh.ctl.as_slice());
                assert_eq!(code, sh.code.as_slice());
            }
        }

        // If the target `.job` path is blocked by a directory, `put_with_spans` fails cleanly
        // (returning `None`, cleaning up `.tmp`, still counting the run).
        fs::create_dir(d.join("blocked.job")).unwrap();
        let runs_before = memo.runs.load(Ordering::Relaxed);
        assert!(memo.put_with_spans("blocked", &results).is_none());
        assert!(!memo.put("blocked", &results));
        assert_eq!(memo.runs.load(Ordering::Relaxed), runs_before + 2);
        assert!(
            fs::read_dir(&d).unwrap().all(|e| !e
                .unwrap()
                .file_name()
                .to_string_lossy()
                .contains(".tmp"))
        );

        let _ = fs::remove_dir_all(&d);
    }
}
