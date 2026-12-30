//! Metalhead's PhyreEngine archives (`metaltech_mt_index`, `metaltech_mt_jobs`, `metaltech_mt_shaders`, `phyre_cluster_shaders`, nxnative b51de5c6: Super Mega Baseball 3).
//!
//! A `<name>.mt.index` lists `.mt` files of its folder (a length byte, then the name, one after another). Joined, they are one raw deflate stream; a `.mt` no index lists is one alone, or
//! holds the data as it is, or nothing. The data is PhyreEngine clusters one after another ('RYHP', platform ' NVN'): a header, a namespace (its classes and their names), the table of the
//! instance lists, then each list's bytes. A list of `PShader<Stage>Program` holds its objects, then for each its control section and its code area, both padded to 16 bytes: the other
//! way round than in the older Phyre effects (`nvn::phyre_shaders`).
//!
//! The clusters hold the models and the textures too, so the stream is inflated as it is read, and only a cluster's header and one list of shaders at a time are held.

use crate::bytes::{find, sl, starts, u32le};
use crate::ctl::{CTL_MAGIC, St, check};
use crate::error::{Failure, Res, SplitError};
use crate::jobs::Taken;
use crate::red;
use crate::scan::{FileRef, finish};
use crate::scan_types::{Ctx, FileResult, Shader};
use crate::source::{FileSource, Source};
use crate::unity::Trees;
use flate2::{Decompress, FlushDecompress, Status};
use std::collections::HashMap;
use std::io::{self, Read};

const RYHP: &[u8; 4] = b"RYHP";
/// ' NVN', as the u32 it is in the header
const NVN: u32 = 0x4e56_4e20;
const NAMESPACE: u32 = 0x0102_0304;
/// An index of names longer than this is another kind of file
const INDEX_MAX: usize = 1 << 20;
/// The most a cluster's header, namespace and list table take together, or one list of shaders: a header that says more is damaged, or no header
const HELD_MAX: u64 = 64 << 20;
const CHUNK: usize = 256 << 10;

const CLASSES: [(&[u8], St); 6] = [
    (b"PShaderVertexProgram\0", St::Vs),
    (b"PShaderFragmentProgram\0", St::Ps),
    (b"PShaderGeometryProgram\0", St::Gs),
    (b"PShaderHullProgram\0", St::Hs),
    (b"PShaderDomainProgram\0", St::Ds),
    (b"PShaderComputeProgram\0", St::Cs),
];

/// An archive: its index, or the lone `.mt` file, and the files its stream is cut in
#[derive(Clone)]
pub struct MtJob {
    pub file: FileRef,
    pub parts: Vec<FileRef>,
}

impl MtJob {
    pub fn identity(&self) -> Vec<String> {
        std::iter::once(&self.file)
            .chain(&self.parts)
            .map(|f| format!("metaltech:{}:{}:{}", f.root, f.rel, f.loc.len()))
            .collect()
    }
}

/// A read that failed: the file's, or the stream's ([`Inflate`])
fn read_err(label: &str, e: io::Error) -> Failure {
    Failure::Red(match e.kind() {
        io::ErrorKind::InvalidData => format!("{label}: raw deflate failed: {e}"),
        _ => format!("OSError: {e}"),
    })
}

/// `metaltech_mt_index(data)`: the names an index lists; None when the file is no such index
pub fn index_names(d: &[u8]) -> Option<Vec<String>> {
    let (mut rest, mut names) = (d, Vec::new());
    while let Some((&n, tail)) = rest.split_first() {
        let name = tail.get(..n as usize)?;
        if !name.is_ascii() || name.contains(&b'/') || name.contains(&b'\\') {
            return None;
        }
        names.push(
            name.strip_suffix(b".mt")
                .map(|_| String::from_utf8_lossy(name).into_owned())?,
        );
        rest = &tail[n as usize..];
    }
    (!names.is_empty()).then_some(names)
}

/// Is this `<name>.mt.index` an index of `.mt` files?
pub fn index_of(src: &dyn Source) -> Option<Vec<String>> {
    if src.len() > INDEX_MAX as u64 {
        return None;
    }
    index_names(&src.read_all().ok()?)
}

/// `metaltech_mt_jobs(files)`: a job for each index and, in a game that has one, for each `.mt` file no index lists
pub fn plan(files: &[FileRef]) -> Result<(Vec<MtJob>, Taken), SplitError> {
    let (mut jobs, mut taken) = (Vec::new(), Taken::new());
    let mut by_rel: HashMap<(usize, &str), &FileRef> = HashMap::new();
    for f in files.iter().filter(|f| f.rel.ends_with(".mt.index")) {
        let Some(names) = f.loc.open().ok().and_then(|s| index_of(&s)) else {
            continue;
        };
        if by_rel.is_empty() {
            let mt = files.iter().filter(|f| f.rel.ends_with(".mt"));
            by_rel = mt.map(|f| ((f.root, f.rel.as_str()), f)).collect();
        }
        let folder = f.rel.rfind('/').map_or("", |i| &f.rel[..=i]);
        let mut parts = Vec::with_capacity(names.len());
        for name in names {
            let rel = format!("{folder}{name}");
            let Some(&p) = by_rel.get(&(f.root, rel.as_str())) else {
                return Err(SplitError::Red(format!(
                    "{}: index lists missing chunk {name}",
                    f.rel
                )));
            };
            taken.insert((f.root, rel));
            parts.push(p.clone());
        }
        taken.insert((f.root, f.rel.clone()));
        jobs.push(MtJob {
            file: f.clone(),
            parts,
        });
    }
    if !jobs.is_empty() {
        for f in files.iter().filter(|f| f.rel.ends_with(".mt")) {
            if taken.insert((f.root, f.rel.clone())) && !f.loc.is_empty() {
                jobs.push(MtJob {
                    file: f.clone(),
                    parts: vec![f.clone()],
                });
            }
        }
    }
    Ok((jobs, taken))
}

/// Files read one after another
struct Parts<'a> {
    files: std::slice::Iter<'a, FileRef>,
    now: Option<FileSource>,
    off: u64,
}

impl<'a> Parts<'a> {
    fn new(files: &'a [FileRef]) -> Parts<'a> {
        Parts {
            files: files.iter(),
            now: None,
            off: 0,
        }
    }
}

impl Read for Parts<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            if let Some(f) = &self.now {
                let n = f.read_at(self.off, buf)?;
                if n > 0 || buf.is_empty() {
                    self.off += n as u64;
                    return Ok(n);
                }
            }
            let Some(next) = self.files.next() else {
                return Ok(0);
            };
            (self.now, self.off) = (Some(next.loc.open()?), 0);
        }
    }
}

/// A raw deflate stream, inflated as it is read. The data after its end is ignored (`zlib.decompress(raw, -15)`); one that does not end is an error
struct Inflate<R> {
    from: R,
    z: Decompress,
    held: Vec<u8>,
    at: usize,
    done: bool,
}

impl<R: Read> Inflate<R> {
    fn new(from: R) -> Inflate<R> {
        Inflate {
            from,
            z: Decompress::new(false),
            held: Vec::new(),
            at: 0,
            done: false,
        }
    }
}

impl<R: Read> Read for Inflate<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let bad = |m: String| io::Error::new(io::ErrorKind::InvalidData, m);
        while !self.done && !buf.is_empty() {
            let mut ended = false;
            if self.at == self.held.len() {
                self.held.resize(CHUNK, 0);
                let n = self.from.read(&mut self.held)?;
                self.held.truncate(n);
                self.at = 0;
                ended = n == 0;
            }
            let (was_in, was_out) = (self.z.total_in(), self.z.total_out());
            let r = self
                .z
                .decompress(&self.held[self.at..], buf, FlushDecompress::None)
                .map_err(|e| bad(format!("Error -3 while decompressing data: {e}")))?;
            self.at += (self.z.total_in() - was_in) as usize;
            let n = (self.z.total_out() - was_out) as usize;
            self.done = r == Status::StreamEnd;
            if n > 0 {
                return Ok(n);
            }
            if ended && !self.done {
                return Err(bad(
                    "Error -5 while decompressing data: incomplete or truncated stream".into(),
                ));
            }
        }
        Ok(0)
    }
}

/// The data, seen through a window: what was passed is dropped
struct Window<R> {
    from: R,
    buf: Vec<u8>,
    /// where `buf` starts in the data
    at: u64,
    ended: bool,
}

impl<R: Read> Window<R> {
    fn new(from: R) -> Window<R> {
        Window {
            from,
            buf: Vec::new(),
            at: 0,
            ended: false,
        }
    }

    /// Reads up to `to`; false when the data ends before
    fn have(&mut self, to: u64) -> io::Result<bool> {
        while !self.ended && self.at + (self.buf.len() as u64) < to {
            let was = self.buf.len();
            self.buf.resize(was + CHUNK, 0);
            let r = self.from.read(&mut self.buf[was..]);
            self.buf.truncate(was + *r.as_ref().unwrap_or(&0));
            self.ended = r? == 0;
        }
        Ok(self.at + self.buf.len() as u64 >= to)
    }

    /// `n` bytes at `at`, which [`Window::have`] read
    fn get(&self, at: u64, n: usize) -> &[u8] {
        let a = (at - self.at) as usize;
        sl(&self.buf, a, a.saturating_add(n))
    }

    /// Drops what is before `to`, read or not
    fn pass(&mut self, to: u64) -> io::Result<Passed> {
        let mut seen = false;
        loop {
            let end = self.at + self.buf.len() as u64;
            if to <= end {
                self.buf.drain(..(to - self.at) as usize);
                self.at = to;
                return Ok(Passed::There);
            }
            seen |= find(&self.buf, RYHP, 0).is_some();
            // (the last bytes stay: a magic may be cut there)
            let keep = self.buf.len().min(RYHP.len() - 1);
            self.buf.drain(..self.buf.len() - keep);
            self.at = end - keep as u64;
            if !self.have(end + 1)? {
                return Ok(if seen { Passed::Over } else { Passed::End });
            }
        }
    }

    /// The next `RYHP` from `from` on
    fn next_cluster(&mut self, from: u64) -> io::Result<Option<u64>> {
        self.pass(from)?;
        loop {
            if let Some(p) = find(&self.buf, RYHP, 0) {
                let at = self.at + p as u64;
                self.pass(at)?;
                return Ok(Some(at));
            }
            let end = self.at + self.buf.len() as u64;
            let keep = self.buf.len().min(RYHP.len() - 1);
            self.buf.drain(..self.buf.len() - keep);
            self.at = end - keep as u64;
            if !self.have(end + 1)? {
                return Ok(None);
            }
        }
    }
}

#[derive(PartialEq, Eq, Debug)]
enum Passed {
    There,
    /// the data ends first
    End,
    /// the data ends first, and other clusters were in what was dropped
    Over,
}

/// What the header of a cluster says: the size of all that comes before its instance lists, and its tables
struct Head {
    d: Vec<u8>,
    classes: usize,
    class_at: usize,
    names: (usize, usize),
    lists: usize,
    list_at: usize,
}

impl Head {
    /// None: the four bytes at `base` start no NVN cluster
    fn read<R: Read>(w: &mut Window<R>, base: u64, label: &str) -> Res<Option<Head>> {
        let io = |e| read_err(label, e);
        if !w.have(base + 0x5c).map_err(io)? {
            return Ok(None);
        }
        let h = w.get(base, 0x5c);
        let u = |i: usize| Ok::<u64, Failure>(u32le(h, 4 * i)? as u64);
        let (header, namespace, platform, lists) = (u(1)?, u(2)?, u32le(h, 12)?, u(4)?);
        let size = header + namespace + 36 * lists;
        if platform != NVN || header < 0x5c || namespace < 32 || size > HELD_MAX {
            return Ok(None);
        }
        if !w.have(base + size).map_err(io)? {
            return Ok(None);
        }
        let d = w.get(base, size as usize).to_vec();
        let ns = header as usize;
        let u = |i: usize| Ok::<usize, Failure>(u32le(&d, ns + 4 * i)? as usize);
        let (magic, types, classes, members, text) = (u(0)?, u(2)?, u(3)?, u(4)?, u(5)?);
        let class_at = ns + 32 + 4 * types;
        let names = class_at + 36 * classes + 24 * members;
        let list_at = ns + namespace as usize;
        if magic != NAMESPACE as usize || names + text > list_at {
            return Ok(None);
        }
        Ok(Some(Head {
            classes,
            class_at,
            names: (names, names + text),
            lists: lists as usize,
            list_at,
            d,
        }))
    }

    /// The stage of a class (from 1) of shader programs, with its name and the size of its objects
    fn stage(&self, class: usize) -> Res<Option<(St, &'static str, usize)>> {
        if class == 0 || class > self.classes {
            return Ok(None);
        }
        let c = self.class_at + 36 * (class - 1);
        let (size, name) = (u32le(&self.d, c + 4)?, u32le(&self.d, c + 8)? as usize);
        let name = sl(&self.d, self.names.0 + name, self.names.1);
        Ok(CLASSES
            .iter()
            .find(|(n, _)| starts(name, n))
            .map(|(n, st)| {
                let n = std::str::from_utf8(&n[..n.len() - 1]).unwrap_or("");
                (*st, n, (size & 0x0fff_ffff) as usize)
            }))
    }
}

/// `phyre_cluster_shaders(d, label)`: the shaders of the NVN clusters of `from`
pub fn cluster_shaders(from: impl Read, label: &str) -> Res<Vec<Shader>> {
    let io = |e| read_err(label, e);
    let mut w = Window::new(from);
    let (mut out, mut pos) = (Vec::new(), 0u64);
    while let Some(base) = w.next_cluster(pos).map_err(io)? {
        pos = base + 4;
        let Some(head) = Head::read(&mut w, base, label)? else {
            continue;
        };
        let mut cur = base + head.d.len() as u64;
        w.pass(cur).map_err(io)?;
        for i in 0..head.lists {
            let f = |k: usize| u32le(&head.d, head.list_at + 36 * i + 4 * k);
            let (class, count, total) = (f(0)? as usize, f(1)? as usize, f(2)? as u64);
            let (objects, rest) = (f(3)? as u64, f(4)?);
            if count > 0
                && objects <= total
                && rest >= 0x760
                && let Some((st, name, size)) = head.stage(class)?
            {
                if total > HELD_MAX {
                    red!("{label}: {name} instances of {total} bytes");
                }
                if !w.have(cur + objects + 4).map_err(io)? {
                    break;
                }
                if starts(w.get(cur + objects, 4), &CTL_MAGIC) {
                    if !w.have(cur + total).map_err(io)? {
                        break;
                    }
                    let d = w.get(cur, total as usize);
                    list_shaders(
                        d,
                        (st, name, size),
                        count,
                        objects as usize,
                        label,
                        cur,
                        &mut out,
                    )?;
                }
            }
            match w.pass(cur + total).map_err(io)? {
                Passed::There => cur += total,
                Passed::End => return Ok(out),
                Passed::Over => {
                    red!(
                        "{label}: an instance list of {total} bytes at {cur:#x} runs past the end of the data, over other clusters"
                    )
                }
            }
        }
        pos = pos.max(cur);
    }
    Ok(out)
}

/// The shaders of one instance list: `count` objects of `size` bytes in the first `objects` bytes of `d`, then their control sections and code areas
fn list_shaders(
    d: &[u8],
    (st, name, size): (St, &str, usize),
    count: usize,
    objects: usize,
    label: &str,
    base: u64,
    out: &mut Vec<Shader>,
) -> Res<()> {
    if size < 9 || count.checked_mul(size).is_none_or(|n| n > objects) {
        red!("{label}: {name} stride {size} does not fit {objects} bytes for {count} instances");
    }
    let mut at = objects;
    for j in 0..count {
        // the lengths of the control section's blob, then of the code (at an odd place)
        let (blob, ncode) = (
            u32le(d, j * size)? as usize,
            u32le(d, j * size + 5)? as usize,
        );
        let code_at = at + blob.next_multiple_of(16);
        if blob < 0x760 || ncode < 8 || code_at + ncode > d.len() {
            red!("{label} {name}[{j}]: shader spans ({blob:#x}, {ncode:#x}) exceed instance array");
        }
        let (ctl, code) = (&d[at..at + blob], &d[code_at..code_at + ncode]);
        if !starts(ctl, &CTL_MAGIC) {
            red!(
                "{label} {name}[{j}]: missing NVN control magic at {:#x}",
                base + at as u64
            );
        }
        let n = u32le(ctl, 0x20)? as usize;
        if !(0x760..=blob).contains(&n) {
            red!("{label} {name}[{j}]: control length {n:#x} exceeds blob {blob:#x}");
        }
        let ctl = &ctl[..n];
        if let Some(why) = check(st, ctl, code)? {
            red!("{label} {name}[{j}]: {why}");
        }
        let place = base + at as u64;
        out.push(Shader::new(
            format!("{label}#PHYRE@{place:#x}"),
            st,
            ctl,
            code,
        ));
        at = code_at + ncode.next_multiple_of(16);
    }
    Ok(())
}

fn run(cx: &Ctx<'_>, job: &MtJob) -> Res<FileResult> {
    let (rel, label) = (&job.file.rel, format!("/{}", job.file.rel));
    let mut magic = Vec::new();
    Parts::new(&job.parts)
        .take(4)
        .read_to_end(&mut magic)
        .map_err(|e| read_err(&label, e))?;
    let data = Parts::new(&job.parts);
    let found = if magic.is_empty() {
        Vec::new() // a guard file of 0 bytes
    } else if magic == RYHP {
        cluster_shaders(data, &label)?
    } else {
        cluster_shaders(Inflate::new(data), &label)?
    };
    finish(cx, rel, found, [], Trees::new())
}

pub fn scan(cx: &Ctx<'_>, job: &MtJob) -> Result<FileResult, String> {
    crate::falcom::left_out(cx, &job.file.rel, run(cx, job))
}
