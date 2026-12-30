//! Format readers that are data (`ibuilder-readers`, docs/OTA-READERS.md): the split's side of them. No Python counterpart.
//!
//! A reader installed over the air is offered the files **no built-in reader recognises** ([`crate::record::classify_source`]), after every built-in reader had its turn: what the blind search
//! of such a file found stays, and stays first; the reader adds what is compressed or cut up in it.
//! It finds members, which go through the same generic scan as an archive's ([`scan_blob`], whole GLSLC outputs, then code with its control section right after it), and shaders, checked as
//! the built-in readers check theirs.
//! A split without such readers, or of a game none of them may read, does nothing here: same jobs, same keys, same record.
//!
//! What a library remembers of them is one row, `ota` (`split-ota` in `pack.txt`), a word a reader: `name@digest` for one that ran (on a file, or on a member another one gave),
//! `name@digest!` for one that recognised a file it was not given (a planner of the split, or a reader before it, had taken it), `name@digest-` for one that was asked and recognises
//! nothing. `+members` says that members were offered to the readers: every reader of members installed then has its word. No row for a game no reader ran on, recognises a file of or
//! may read a kind of file of: its record is the one it had without them. A game is read again when a reader that ran has another digest, when it offered members and a reader of members
//! is installed at a digest its row does not have, or when a reader that did not run recognises one of its files ([`judge`]).

use crate::bytes::contains;
use crate::ctl::{GLSLC_MAGIC, St, check, compute_facts, glslc_stage, record};
use crate::error::Failure;
use crate::glslc::glslc_shaders;
use crate::inflate::{self, Wrap};
use crate::nvn::phyre_shaders;
use crate::record::{Record, classify_source};
use crate::scan::{FileRef, finish, is_non_shader_media_ext, scan_blob, var_pairs_by};
use crate::scan_types::{Ctx, Extra, FileResult, Pair, Shader};
use crate::source::Source;
use crate::split::FileIndex;
use crate::unity::Trees;
use ibuilder_readers::{Codec, Host, Input, Limits, Reader, Scanned, Size, Unpacked, Why};
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::sync::Arc;

/// What a label carries before the reader's own part of it: `/<file>#OTA:<reader>...`
pub const TAG: &str = "#OTA:";
/// a shader given alone (`split::SINGLE_STAGE`): the pixel shader it is drawn with is not known
pub const SINGLE: &str = "#STAGE@";
/// a member in a member in a member ...
const NEST: usize = 4;
/// the file bytes one share of a `parallel` loop is for, and the most shares
const SHARE: u64 = 8 << 20;
const SHARES: u64 = 64;
/// the start of a file, read once for every reader
const HEAD: usize = 512;
/// the word of the row (and of [`scan`]'s answer) for « members were offered to the readers »
const MEMBERS: &str = "+members";

/// The readers installed, by name
#[derive(Clone, Debug, Default)]
pub struct Readers(Vec<Arc<Reader>>);

impl Readers {
    pub fn new(readers: impl IntoIterator<Item = Reader>) -> Readers {
        let mut v: Vec<Arc<Reader>> = readers.into_iter().map(Arc::new).collect();
        v.sort_by(|a, b| a.name().cmp(b.name()));
        v.dedup_by(|a, b| a.name() == b.name());
        Readers(v)
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    pub fn iter(&self) -> impl Iterator<Item = &Reader> {
        self.0.iter().map(|r| &**r)
    }
}

/// a file as the interpreter reads it
struct In<'a>(&'a dyn Source);
impl Input for In<'_> {
    fn len(&self) -> u64 {
        self.0.len()
    }
    fn read_at(&self, off: u64, buf: &mut [u8]) -> Result<usize, String> {
        self.0
            .read_at(off, buf)
            .map_err(|e| format!("OSError: {e}"))
    }
}

/// a file whose first bytes are in memory: what a reader recognises it by is nearly always there
struct Start<'a> {
    src: &'a dyn Source,
    head: RefCell<Option<Vec<u8>>>,
}
impl Input for Start<'_> {
    fn len(&self) -> u64 {
        self.src.len()
    }
    fn read_at(&self, off: u64, buf: &mut [u8]) -> Result<usize, String> {
        if off as usize + buf.len() <= HEAD {
            let mut h = self.head.borrow_mut();
            let h = h.get_or_insert_with(|| self.src.read(0, HEAD).unwrap_or_default());
            let part = h.get(off as usize..).unwrap_or(&[]);
            let n = part.len().min(buf.len());
            buf[..n].copy_from_slice(&part[..n]);
            return Ok(n);
        }
        In(self.src).read_at(off, buf)
    }
}

/// One file and the readers that recognise it: a share of the first one's loop, or a whole run
#[derive(Clone)]
pub struct Job {
    pub file: FileRef,
    /// positions in [`Readers`]
    readers: Vec<usize>,
    part: (u32, u32),
}

impl Job {
    /// the last share of its file: what the shares hand on is paired then
    pub fn closes_file(&self) -> bool {
        self.part.0 + 1 == self.part.1
    }

    /// what the job is, for its memo: the file, the readers and what they do, the share, and the readers its members may be offered to ([`Finder::member`])
    pub fn identity(&self, set: &Readers) -> Vec<String> {
        let f = &self.file;
        let mut v = vec![
            // 2: the memo holds what was tried beside the shaders. 3: a share of a loop hands on, with it, the stages it does not pair itself
            "ota3".to_string(),
            format!("{}:{}:{}", f.root, f.rel, f.loc.len()),
            format!("{}/{}", self.part.0, self.part.1),
        ];
        v.extend(self.readers.iter().map(|&i| set.0[i].id()));
        if self.readers.iter().any(|&i| set.0[i].scans()) {
            v.push("members".to_string());
            v.extend(set.iter().filter(|r| reads_members(r)).map(Reader::id));
        }
        v
    }
}

/// a member has no file beside it: only a reader that wants none may read it
fn reads_members(r: &Reader) -> bool {
    r.beside("x").is_empty()
}

/// the readers that recognise a file, and have the files they want beside it
fn takers(set: &Readers, f: &FileRef, has: &dyn Fn(usize, &str) -> bool) -> Vec<usize> {
    let ext = f.rel.rfind('.').map_or("", |i| &f.rel[i..]);
    if is_non_shader_media_ext(ext) {
        return Vec::new();
    }
    let Ok(src) = f.loc.open() else {
        return Vec::new();
    };
    let start = Start {
        src: &src,
        head: RefCell::new(None),
    };
    let v: Vec<usize> = (0..set.0.len())
        .filter(|&i| {
            let r = &set.0[i];
            r.matches(&f.rel, &start) && r.beside(&f.rel).iter().all(|b| has(f.root, b))
        })
        .collect();
    // asked last: it reads more than the first bytes, and nearly no file comes this far
    if v.is_empty() || classify_source(&f.rel, &src).is_ok() {
        return Vec::new();
    }
    v
}

/// The jobs of a split: `loose` are its files no planner took, in their order
pub fn plan(set: &Readers, loose: &[FileRef], files: &FileIndex) -> Vec<Job> {
    let mut out = Vec::new();
    for f in loose {
        let readers = takers(set, f, &|root, rel| files.exists(root, rel));
        let Some(&first) = readers.first() else {
            continue;
        };
        let shares = if set.0[first].parallel() {
            f.loc.len().div_ceil(SHARE).clamp(1, SHARES) as u32
        } else {
            1
        };
        out.extend((0..shares).map(|p| Job {
            file: f.clone(),
            readers: readers.clone(),
            part: (p, shares),
        }));
    }
    out
}

struct Finder<'a, 'c> {
    cx: &'a Ctx<'c>,
    set: &'a Readers,
    reader: usize,
    /// `/<file>#OTA:<reader>` and, for a member, its name
    base: String,
    depth: usize,
    stop: &'a dyn Fn() -> bool,
    /// the readers that ran, by name, and [`MEMBERS`]
    tried: &'a mut BTreeSet<String>,
    /// what is found, in order
    out: &'a mut Vec<Shader>,
    /// where in `out` the stages are that this reader itself named as one program (`shader ... pair`)
    own: &'a mut Vec<usize>,
}

fn number(st: St) -> u8 {
    match st {
        St::Vs => 1,
        St::Ps => 2,
        St::Gs => 3,
        St::Hs => 4,
        St::Ds => 5,
        St::Cs => 6,
        St::Ts => 7,
        St::Ms => 8,
        St::Rt => 9,
    }
}

impl Finder<'_, '_> {
    fn label(&self, single: bool, name: &str) -> String {
        let slash = if name.starts_with(['/', '#']) {
            ""
        } else {
            "/"
        };
        let mark = if single { SINGLE } else { "" };
        format!("{}{mark}{slash}{name}", self.base)
    }

    /// a member the generic scan found nothing in: another container of an installed reader?
    fn member(
        &mut self,
        label: &str,
        name: &str,
        data: &[u8],
        left: &Limits,
    ) -> Result<Scanned, Why> {
        let mut got = Scanned::default();
        if self.depth + 1 >= NEST {
            return Ok(got);
        }
        let before = self.out.len();
        self.tried.insert(MEMBERS.into());
        for (i, r) in self.set.0.iter().enumerate() {
            if !reads_members(r) || !r.matches(name, &data) {
                continue;
            }
            self.tried.insert(r.name().into());
            // a member is read whole in one share: its readers' programs are paired with the rest of what the share found
            let mut within = Vec::new();
            let mut inner = Finder {
                cx: self.cx,
                set: self.set,
                reader: i,
                base: format!("{label}{TAG}{}", r.name()),
                depth: self.depth + 1,
                stop: self.stop,
                tried: &mut *self.tried,
                out: &mut *self.out,
                own: &mut within,
            };
            let l = Limits {
                work: left.work.saturating_sub(got.work),
                unpacked: left.unpacked.saturating_sub(got.unpacked),
                found: left.found.saturating_sub(got.found),
                ..left.clone()
            };
            // what is spent is spent for the whole file, by a reader that refuses the member too
            match r.run(&[&data], &mut inner, &l, (0, 1)) {
                Ok(d) => {
                    got.work = got.work.saturating_add(d.work);
                    got.unpacked = got.unpacked.saturating_add(d.unpacked);
                    got.found = got.found.saturating_add(d.found);
                    if d.mine {
                        break;
                    }
                }
                Err(e) if !matches!(e.why, Why::Reader(_)) => return Err(e.why),
                Err(e) => {
                    got.work = got.work.saturating_add(e.work);
                    got.unpacked = got.unpacked.saturating_add(e.unpacked);
                    got.found = got.found.saturating_add(e.found);
                    got.refused = Some(format!("{name}: reader {}: {e}", r.name()));
                    break;
                }
            }
        }
        got.shaders = (self.out.len() - before) as u64;
        Ok(got)
    }
}

impl Host for Finder<'_, '_> {
    fn unpack(&mut self, codec: Codec, d: &[u8], n: usize, how: Size) -> Result<Unpacked, String> {
        unpack(self.cx, codec, d, n, how)
    }

    fn aes(&mut self, data: &[u8], key: &[u8], iv: Option<&Vec<u8>>) -> Result<Vec<u8>, String> {
        aes(data, key, iv.map(Vec::as_slice))
    }

    fn stage(&mut self, ctl: &[u8], code: &[u8]) -> u8 {
        match glslc_stage(ctl, code) {
            Ok(Some(st)) if matches!(check(st, ctl, code), Ok(None)) => number(st),
            _ => 0,
        }
    }

    fn shader(&mut self, name: &str, pair: bool, ctl: &[u8], code: &[u8]) -> Result<(), String> {
        let text = |e: Failure| format!("{name}: {e}");
        let Some(st) = glslc_stage(ctl, code).map_err(text)? else {
            return Err(format!("{name}: unknown shader stage"));
        };
        if let Some(why) = check(st, ctl, code).map_err(text)? {
            return Err(format!("{name}: {why}"));
        }
        // what the package cannot hold would end the whole split when it is written
        record("0000000000000000", ctl, code).map_err(|_| {
            format!("{name}: the code or the control section holds the start of another shader")
        })?;
        if st == St::Cs {
            compute_facts(ctl).map_err(|e| format!("{name}: control {e}"))?;
        }
        let mut label = self.label(!pair, name);
        if pair {
            label.push_str("#var");
            self.own.push(self.out.len());
        }
        self.out.push(Shader::new(label, st, ctl, code));
        Ok(())
    }

    fn scan(&mut self, name: &str, data: &[u8], left: &Limits) -> Result<Scanned, Why> {
        let label = self.label(false, name);
        let mut found = Vec::new();
        let red = |e: Failure| Why::Reader(e.to_string());
        scan_blob(self.cx, data, &label, &mut found, 0, None).map_err(red)?;
        if found.is_empty() && contains(data, &GLSLC_MAGIC) {
            found = glslc_shaders(data, &label, false, &[]).map_err(red)?;
        }
        let mut got = Scanned::default();
        if found.is_empty() {
            got = self.member(&label, name, data, left)?;
            if got.shaders > 0 || got.refused.is_some() {
                return Ok(got);
            }
            // no container at all, but NVN code with its control section right after it: what many engines' own shader files are
            match phyre_shaders(data, &label) {
                Ok(v) => found = v,
                // said as the answer, not as an error: what the readers spent on the member goes with it
                Err(e) => got.refused = Some(e.to_string()),
            }
        }
        got.shaders = found.len() as u64;
        got.found = got.found.saturating_add(got.shaders);
        self.out.extend(found);
        Ok(got)
    }

    fn log(&mut self, line: &str) {
        let r = &self.set.0[self.reader];
        self.cx
            .print(&format!("reader {}: {}: {line}", r.name(), self.base));
    }

    fn stop(&self) -> bool {
        (self.stop)()
    }
}

/// `codec` over `d`, at most `n` bytes out; the decoders are the ones the built-in readers use
fn unpack(cx: &Ctx<'_>, codec: Codec, d: &[u8], n: usize, how: Size) -> Result<Unpacked, String> {
    let head = how == Size::Head;
    // one byte more than asked tells « fits » from « goes on »
    let room = if head { n } else { n + 1 };
    let all = |data: Vec<u8>| Unpacked {
        data,
        used: d.len(),
    };
    let ended = |z: inflate::Inflated| {
        if z.out.len() > n {
            return Err(format!("the stream gives more than {n} bytes"));
        }
        if !head && !z.eof {
            return Err("the stream is cut".into());
        }
        Ok(Unpacked {
            data: z.out,
            used: z.used,
        })
    };
    let refused = |e: crate::codecs::Refused| match e {
        crate::codecs::Refused::Bad => "not such a stream, or damaged".to_string(),
        crate::codecs::Refused::Cap => format!("the stream gives more than {n} bytes"),
    };
    let whole = |c: &str| format!("{c} cannot stop after its first bytes");
    match codec {
        Codec::Deflate => ended(inflate::run(d, Wrap::Raw, Some(room))?),
        Codec::Zlib => ended(inflate::run(d, Wrap::Zlib, Some(room))?),
        Codec::Gzip => ended(inflate::gzip_member(d, room)?),
        Codec::Zstd => {
            let dict = match crate::zstd::dict_id(d) {
                0 => None,
                id => match cx.zdicts.get(&id) {
                    Some(v) => Some(v.as_slice()),
                    None => return Err(format!("the frame needs zstd dictionary {id}")),
                },
            };
            let data = cx.zstd.decompress(d, dict, Some(room))?;
            if data.len() > n {
                return Err(format!("the stream gives more than {n} bytes"));
            }
            Ok(Unpacked {
                data,
                used: crate::zstd::frame_len(d, 0).unwrap_or(d.len()),
            })
        }
        Codec::Lz4Frame => {
            if head {
                use std::io::Read;
                let mut data = Vec::new();
                lz4_flex::frame::FrameDecoder::new(d)
                    .take(n as u64)
                    .read_to_end(&mut data)
                    .map_err(|e| e.to_string())?;
                return Ok(all(data));
            }
            crate::archive::lz4_frame_capped(d, n).map(all)
        }
        Codec::Lzma => {
            let Some((props, body)) = d.split_at_checked(5) else {
                return Err("LZMA properties are cut".into());
            };
            crate::lzma1::decompress_props(props, body, room).map(|r| all(r.out))
        }
        _ if head => Err(whole(codec.name())),
        Codec::Lz4 => {
            // a small answer first: a header that lies about its size does not make a big buffer
            let mut data = vec![0; n.min((d.len() * 4).max(64 << 10))];
            let r = match lz4_flex::block::decompress_into(d, &mut data) {
                Err(lz4_flex::block::DecompressError::OutputTooSmall { .. }) if data.len() < n => {
                    data.resize(n, 0);
                    lz4_flex::block::decompress_into(d, &mut data)
                }
                r => r,
            };
            match r {
                Ok(k) => {
                    data.truncate(k);
                    Ok(all(data))
                }
                Err(e) => Err(e.to_string()),
            }
        }
        Codec::Lzo => {
            let mut data = vec![0; n];
            let (rc, k) = crate::forge::lzo1x_decompress_safe(d, &mut data);
            if rc != 0 {
                return Err(format!("LZO1X error {rc}"));
            }
            data.truncate(k);
            Ok(all(data))
        }
        // `probe`: a block a reader asks for by mistake, or a damaged one, must not send the whole split back for the game's own decoder
        Codec::Oodle => cx
            .oodle
            .and_then(|o| o.probe(d, n))
            .map(all)
            .ok_or_else(|| "the block does not decode".into()),
        Codec::Lz5 => ibuilder_lz5::decompress(d, n).map(all),
        Codec::Xz => crate::codecs::xz(d, n)
            .map(|o| Unpacked {
                data: o.out,
                used: o.used,
            })
            .map_err(refused),
        Codec::Brotli => crate::codecs::brotli(d, n).map(all).map_err(refused),
        Codec::Snappy => crate::codecs::snappy_raw(d, n).map(all).map_err(refused),
        Codec::Lz2k => crate::codecs::lz2k(d, n, n).map(all).map_err(refused),
        Codec::Lzss => crate::cpck::cry_lzss(d, n, "lzss")
            .map(all)
            .map_err(|e| e.to_string()),
        Codec::Yaz0 => {
            if !d.starts_with(b"Yaz0") || crate::archive::yaz0_size(d) > n {
                return Err(format!("not a Yaz0 stream of at most {n} bytes"));
            }
            crate::archive::yaz0(d, "yaz0")
                .map(all)
                .map_err(|e| e.to_string())
        }
    }
}

fn aes(data: &[u8], key: &[u8], iv: Option<&[u8]>) -> Result<Vec<u8>, String> {
    use crate::aes::{Aes128, Aes256};
    if !data.len().is_multiple_of(16) {
        return Err(format!("{} bytes are not whole blocks", data.len()));
    }
    let mut blocks: Vec<[u8; 16]> = data.as_chunks::<16>().0.to_vec();
    if let Ok(k) = <&[u8; 16]>::try_from(key) {
        Aes128::new(k).decrypt_blocks(&mut blocks);
    } else if let Ok(k) = <&[u8; 32]>::try_from(key) {
        Aes256::new(k).decrypt_blocks(&mut blocks);
    } else {
        return Err(format!("a key of {} bytes (16 or 32)", key.len()));
    }
    if let Some(iv) = iv {
        let Ok(iv) = <&[u8; 16]>::try_from(iv) else {
            return Err("an initialisation vector is 16 bytes".into());
        };
        let mut before: &[u8] = iv;
        for (b, c) in blocks.iter_mut().zip(data.chunks(16)) {
            b.iter_mut().zip(before).for_each(|(x, y)| *x ^= y);
            before = c;
        }
    }
    Ok(blocks.concat())
}

/// The stages a share of a loop hands on, by key: their label, stage and control section (no code area)
pub type Open = Vec<(String, Shader)>;

/// Runs a job: what its readers found, as any file's result, which readers ran, for [`row`] (their names and [`MEMBERS`], a space between), and, when the job is a share of a loop,
/// the stages the reader named as programs: two of one program may be in two shares, so [`pairs_of_shares`] pairs them once all are there. A reader that refuses the file leaves it
/// out with a red line, as a built-in one does.
pub fn scan(
    cx: &Ctx<'_>,
    set: &Readers,
    job: &Job,
    stop: &dyn Fn() -> bool,
) -> (FileResult, String, Open) {
    let rel = &job.file.rel;
    let run = |i: usize,
               part: (u32, u32),
               tried: &mut BTreeSet<String>|
     -> Result<Option<(FileResult, Open)>, String> {
        let r = &set.0[i];
        let open = |path: &str| {
            cx.files
                .get(job.file.root, path)
                .ok_or_else(|| format!("{path} is missing"))
                .and_then(|l| l.open().map_err(|e| format!("OSError: {e}")))
        };
        let file = job.file.loc.open().map_err(|e| format!("OSError: {e}"))?;
        let beside = r
            .beside(rel)
            .iter()
            .map(|b| open(b))
            .collect::<Result<Vec<_>, String>>()?;
        let ins: Vec<In<'_>> = std::iter::once(&file)
            .chain(&beside)
            .map(|s| In(s as &dyn Source))
            .collect();
        let ins: Vec<&dyn Input> = ins.iter().map(|i| i as &dyn Input).collect();
        let mut out = Vec::new();
        let mut own = Vec::new();
        let mut host = Finder {
            cx,
            set,
            reader: i,
            base: format!("/{rel}{TAG}{}", r.name()),
            depth: 0,
            stop,
            tried,
            out: &mut out,
            own: &mut own,
        };
        let limits = Limits::for_file(ins.iter().map(|i| i.len()).sum());
        let done = r
            .run(&ins, &mut host, &limits, part)
            .map_err(|e| e.to_string())?;
        if !done.mine {
            return Ok(None);
        }
        if part.1 == 1 || own.is_empty() {
            return finish(cx, rel, out, [], Trees::new())
                .map(|r| Some((r, Vec::new())))
                .map_err(|e| e.to_string());
        }
        let keys = out
            .iter()
            .map(|s| cx.skey(&s.ctl, &s.code))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        let open = own
            .iter()
            .map(|&n| {
                let s = &out[n];
                let kept = Shader::new(s.label.clone(), s.st, &s.ctl, &[]);
                (keys[n].clone(), kept)
            })
            .collect();
        // `own` is in order: the others are paired here, as everywhere
        let rest = out
            .iter()
            .zip(&keys)
            .enumerate()
            .filter(|(n, _)| own.binary_search(n).is_err())
            .map(|(_, (s, k))| (s, k.as_str()));
        let pairs = var_pairs_by(rest, |label| cx.bahs_var.borrow().get(label).cloned());
        let mut r = finish(cx, rel, out, [], Trees::new()).map_err(|e| e.to_string())?;
        r.pairs = pairs;
        Ok(Some((r, open)))
    };
    let mut tried = BTreeSet::new();
    let mut found = FileResult::empty(rel);
    let mut open = Vec::new();
    for (k, &i) in job.readers.iter().enumerate() {
        // only the first reader's loop was shared: another one that takes the file over reads it whole, once
        let part = if k == 0 {
            job.part
        } else if job.part.0 == 0 {
            (0, 1)
        } else {
            break;
        };
        let name = set.0[i].name();
        tried.insert(name.to_string());
        match run(i, part, &mut tried) {
            Ok(Some((r, o))) => {
                (found, open) = (r, o);
                break;
            }
            Ok(None) => {}
            Err(e) => {
                let why = format!("{rel}: reader {name}: {e}");
                cx.print(&format!("[RED] {why} (its shaders are left out)"));
                found.extra = Extra::Unreadable { why, count: 1 };
                break;
            }
        }
    }
    (found, tried.into_iter().collect::<Vec<_>>().join(" "), open)
}

/// The pairs of the stages the shares of one file handed on, in the order of the shares: the ones one job of the whole loop would have made
pub fn pairs_of_shares(open: &Open) -> Vec<Pair> {
    var_pairs_by(open.iter().map(|(key, s)| (s, key.as_str())), |_| None)
}

// ---- what a library remembers -----------------------------------------------------------------------------------------------------------

/// The `ota` row of a split's record (the module's header has its words). `tried`: what [`scan`] said of every job. `files`: all of the game's, the ones the planners took too, because that is
/// what [`judge`] looks at.
pub fn row(
    set: &Readers,
    jobs: &[Job],
    tried: &BTreeSet<String>,
    rec: &Record,
    files: &[FileRef],
) -> String {
    let members = tried.contains(MEMBERS);
    let unknown = rec.unknown_text();
    let mut words = BTreeSet::new();
    // the readers no job names that may read one of the game's unknown kinds: its files tell
    let mut rest = Vec::new();
    for (i, r) in set.0.iter().enumerate() {
        if tried.contains(r.name()) {
            words.insert(r.id());
        } else if jobs.iter().any(|j| j.readers.contains(&i)) {
            words.insert(format!("{}!", r.id()));
        } else if may_read(r, &unknown) {
            rest.push(r.clone());
        } else if members && reads_members(r) {
            words.insert(format!("{}-", r.id()));
        }
    }
    if !rest.is_empty() {
        let rest = Readers(rest);
        let found = recognised(&rest, files, false);
        for r in rest.iter() {
            let taken = found.iter().any(|(f, _)| f.name() == r.name());
            words.insert(format!("{}{}", r.id(), if taken { '!' } else { '-' }));
        }
    }
    if members {
        words.insert(MEMBERS.into());
    }
    words.into_iter().collect::<Vec<_>>().join(" ")
}

/// The readers that recognise a file no built-in reader does, each with the first such file (only the first of them when `one` is enough)
fn recognised<'r>(set: &'r Readers, files: &[FileRef], one: bool) -> Vec<(&'r Reader, String)> {
    let names: std::collections::HashSet<(usize, &str)> =
        files.iter().map(|f| (f.root, f.rel.as_str())).collect();
    let mut seen: Vec<Option<String>> = vec![None; set.0.len()];
    for f in files {
        for i in takers(set, f, &|root, rel| names.contains(&(root, rel))) {
            seen[i].get_or_insert_with(|| f.rel.clone());
        }
        if (one && seen.iter().any(Option::is_some)) || seen.iter().all(Option::is_some) {
            break;
        }
    }
    set.iter()
        .zip(seen)
        .filter_map(|(r, f)| Some((r, f?)))
        .collect()
}

/// could the reader read a file of one of these kinds (`<ext>#<magic>` words, `Record::unknown_text`)?
fn may_read(r: &Reader, unknown: &str) -> bool {
    unknown.split_whitespace().any(|k| {
        let (ext, magic) = k.split_once('#').unwrap_or((k, ""));
        r.may_read(ext, magic)
    })
}

/// What the readers installed say of a library
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    Current,
    /// current, after a look at the game's files: this `ota` row replaces the library's, so the next check does not open them again
    Kept(String),
    /// split again: why, after « was ... »
    Stale(String),
}

/// Is a library (or a « no shader » marker) still what this app would make, with the readers installed now? `had`: its `ota` row. `unknown`: its `unknown` row, None when it has none.
/// `files`: the game's files, asked for only when a reader its split did not have may read one of these kinds.
pub fn judge_row(
    set: &Readers,
    had: &str,
    unknown: Option<&str>,
    files: impl FnOnce() -> Result<Vec<FileRef>, String>,
) -> Verdict {
    let members = had.split_whitespace().any(|w| w == MEMBERS);
    let word_of =
        |w: &str, r: &Reader| w.strip_prefix(r.name()).is_some_and(|x| x.starts_with('@'));
    let mut ask = Vec::new();
    for r in &set.0 {
        let had: Vec<&str> = had
            .split_whitespace()
            .filter(|w| word_of(w, r))
            .map(|w| &w[r.name().len() + 1..])
            .collect();
        if had
            .iter()
            .any(|d| d.trim_end_matches(['!', '-']) == r.digest())
        {
            continue;
        }
        if had.iter().any(|d| !d.ends_with(['!', '-'])) {
            return Verdict::Stale(format!(
                "split with another version of format reader {} (revision {} now)",
                r.name(),
                r.revision()
            ));
        }
        // the members are not kept: whether this one reads any of them is only known by reading the game again
        if members && reads_members(r) {
            return Verdict::Stale(format!(
                "split without format reader {} (revision {}), which may read members of its containers",
                r.name(),
                r.revision()
            ));
        }
        if unknown.is_none_or(|u| may_read(r, u)) {
            ask.push(r.clone());
        }
    }
    if ask.is_empty() {
        return Verdict::Current;
    }
    let Ok(files) = files() else {
        return Verdict::Current; // no game files here: asked again the next time
    };
    let ask = Readers(ask);
    if let Some((r, file)) = recognised(&ask, &files, true).first() {
        return Verdict::Stale(format!(
            "split without format reader {} (revision {}), which reads its file /{file}",
            r.name(),
            r.revision()
        ));
    }
    let mut words: BTreeSet<String> = had
        .split_whitespace()
        .filter(|w| !ask.iter().any(|r| word_of(w, r)))
        .map(String::from)
        .collect();
    words.extend(ask.iter().map(|r| format!("{}-", r.id())));
    Verdict::Kept(words.into_iter().collect::<Vec<_>>().join(" "))
}

/// [`judge_row`] for a caller that keeps no row: why the library is to be split again, if it is
pub fn judge(
    set: &Readers,
    had: &str,
    unknown: Option<&str>,
    files: impl FnOnce() -> Result<Vec<FileRef>, String>,
) -> Option<String> {
    match judge_row(set, had, unknown, files) {
        Verdict::Stale(why) => Some(why),
        _ => None,
    }
}

/// Every file of a game, its DLC with it, as the split names them (without the folder of each root)
pub fn game_files(
    romfs: &std::path::Path,
    dlc: &[&std::path::Path],
) -> Result<Vec<FileRef>, String> {
    let mut v = Vec::new();
    for (root, p) in std::iter::once(romfs)
        .chain(dlc.iter().copied())
        .enumerate()
    {
        v.extend(crate::image::walk_root(p)?.into_iter().map(|e| FileRef {
            root,
            rel: e.rel,
            loc: e.loc,
        }));
    }
    Ok(v)
}

/// The files no built-in reader recognises, for the log of a game no shader was found in: one line per kind (extension and first bytes), the biggest kinds first, with the biggest file of
/// each. It is what one needs to write the missing reader.
pub fn unknown_containers(files: &[FileRef], most: usize) -> Vec<String> {
    use std::collections::HashMap;
    struct K<'f> {
        files: usize,
        bytes: u64,
        big: &'f FileRef,
        head: Vec<u8>,
    }
    let mut kinds: HashMap<(String, Vec<u8>), K<'_>> = HashMap::new();
    for f in files {
        let ext = f.rel.rfind('.').map_or("", |i| &f.rel[i..]);
        let len = f.loc.len();
        if len < 16 || is_non_shader_media_ext(ext) {
            continue;
        }
        let Ok(src) = f.loc.open() else { continue };
        let head = src.read(0, 16).unwrap_or_default();
        if head.len() < 4 || crate::carve::is_media(&head) || classify_source(&f.rel, &src).is_ok()
        {
            continue;
        }
        let ext = if ext.contains('/') { "" } else { ext };
        let k = kinds
            .entry((ext.to_ascii_lowercase(), head[..4].to_vec()))
            .or_insert_with(|| K {
                files: 0,
                bytes: 0,
                big: f,
                head: head.clone(),
            });
        k.files += 1;
        k.bytes += len;
        if len > k.big.loc.len() {
            k.big = f;
            k.head = head;
        }
    }
    let mut v: Vec<K<'_>> = kinds.into_values().collect();
    v.sort_by(|a, b| {
        b.bytes
            .cmp(&a.bytes)
            .then_with(|| a.big.rel.cmp(&b.big.rel))
    });
    let more = v.len().saturating_sub(most);
    let mut out: Vec<String> = v
        .iter()
        .take(most)
        .map(|k| {
            let hex: Vec<String> = k.head.iter().map(|b| format!("{b:02x}")).collect();
            let text: String = k
                .head
                .iter()
                .map(|&b| {
                    if (0x20..0x7f).contains(&b) {
                        b as char
                    } else {
                        '.'
                    }
                })
                .collect();
            format!(
                "/{} ({} bytes) starts with {} |{text}|{}",
                k.big.rel,
                k.big.loc.len(),
                hex.join(" "),
                match k.files {
                    1 => String::new(),
                    n => format!(", {n} files of this kind, {} bytes in all", k.bytes),
                }
            )
        })
        .collect();
    if more > 0 {
        out.push(format!("... and {more} smaller kind(s)"));
    }
    out
}

/// Do a reader's `match` lines take this file? For the same tool.
pub fn recognises(reader: &Reader, rel: &str, file: &dyn Source) -> bool {
    reader.matches(rel, &In(file))
}

/// What a reader finds in one file, for the tool that writes readers (`ibuilder-reader try`) and the tests: its shaders in order, with their labels. `beside`: the files next to it, by path.
pub fn try_file(
    reader: &Reader,
    rel: &str,
    file: &dyn Source,
    beside: &[(String, &dyn Source)],
    log: &(dyn Fn(&str) + Sync),
) -> Result<Option<Vec<Shader>>, String> {
    let set = Readers(vec![Arc::new(reader.clone())]);
    let rules = crate::ctl::KeyRules {
        skip_off: 0,
        skip_len: 0,
    };
    let (trees, dicts, files) = (Trees::new(), Default::default(), FileIndex::empty());
    let oodle = crate::BuiltinOodle::new();
    let cx = Ctx {
        rules: &rules,
        zstd: &crate::Ruzstd,
        common: None,
        borrowed: &trees,
        zdicts: &dicts,
        log,
        files: &files,
        oodle: Some(&oodle),
        bahs_var: RefCell::new(Default::default()),
        target_nvn2: None,
    };
    let wanted = reader.beside(rel);
    let mut ins = vec![In(file)];
    for w in &wanted {
        match beside.iter().find(|(p, _)| p == w) {
            Some((_, d)) => ins.push(In(*d)),
            None => return Err(format!("{w} is missing")),
        }
    }
    let ins: Vec<&dyn Input> = ins.iter().map(|i| i as &dyn Input).collect();
    let mut out = Vec::new();
    let mut host = Finder {
        cx: &cx,
        set: &set,
        reader: 0,
        base: format!("/{rel}{TAG}{}", reader.name()),
        depth: 0,
        stop: &|| false,
        tried: &mut BTreeSet::new(),
        out: &mut out,
        own: &mut Vec::new(),
    };
    let limits = Limits::for_file(ins.iter().map(|i| i.len()).sum());
    let done = reader
        .run(&ins, &mut host, &limits, (0, 1))
        .map_err(|e| e.to_string())?;
    Ok(done.mine.then_some(out))
}
