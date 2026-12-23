//! The carving fallback: shaders found by their bytes in the files no reader got a shader from.
//!
//! The readers of this crate port the engine's `shader_split.py` and open a container by its layout. A container the engine has no reader for (yet) holds its shaders all the same: a BNSH,
//! a BAHS or a GLSLC output somewhere in the file, or inside a zlib / zstd / gzip / Yaz0 / LZ4 (or Yay0 / MIO0 / XZ / framed Snappy / LZ2K) stream somewhere in the file. [`carve_source`] looks for those:
//!
//! 1. the file's bytes are searched, a window at a time, for the signatures `BNSH\0\0\0\0`, `BAHS`, the GLSLC magic and the magics of the compressed streams (`28 B5 2F FD` zstd,
//!    `78 01` / `78 9C` / `78 DA` zlib with a valid FCHECK, `1F 8B 08` gzip, `Yaz0`, `04 22 4D 18` LZ4 frame, and the magics of `codecs.rs`);
//! 2. a signature of a shader format is handed to **the reader the engine runs in place** for that format (`nvn::bnsh_shaders`, `nvn::bahs_shaders`, `glslc::glslc_shaders_window`), with the
//!    same checks (`ctl::check` on every control section and code area): a candidate they refuse is dropped, never repaired;
//! 3. a compressed stream is decoded within a bound (output bytes per stream, per file, and a ratio to the input the stream took) and the result is searched the same way, down to `depth` levels;
//! 4. a buffer in memory that holds control sections no GLSLC output or BNSH covers goes through `glslc::raw_shaders`, as `main` does.
//!
//! It never looks at a file name, never panics on what it reads (every read is bounds-checked, every size is checked against the bytes there before anything is allocated), and every
//! allocation and every loop is bounded by [`CarveLimits`]. The caller (`split.rs`) runs it only for files the readers gave no shader, adds only shaders whose key is not in the split
//! already, and labels them `carve:/<file>@<offset>...`.

use crate::archive::{lz4_frame_capped, yaz0, yaz0_size};
use crate::bytes::*;
use crate::codecs;
use crate::ctl::{CTL_MAGIC, GLSLC_MAGIC};
use crate::glslc::{glslc_layout, glslc_shaders_window, glslc_window, raw_shaders};
use crate::inflate::{self, Wrap};
use crate::nvn::{bahs_shaders, bnsh_shaders};
use crate::scan_types::{Ctx, Shader};
use crate::source::{MemSource, Source};
use crate::zstd::{self, LZ4_FRAME_MAGIC, ZSTD_MAGIC};
use std::collections::HashSet;

/// What the fallback may spend. The defaults hold for a real game; the tests use small ones.
#[derive(Clone, Debug)]
pub struct CarveLimits {
    /// raw bytes of one file that are searched (the rest of a bigger file is left)
    pub per_file_scan: u64,
    /// raw bytes of the whole game that are searched: files are taken in order, a file whose (capped) size does not fit any more is left, with the files after it
    pub per_game_scan: u64,
    /// bytes all the streams of one file may expand to together
    pub per_file_out: u64,
    /// bytes one stream may expand to
    pub per_stream_out: usize,
    /// bytes of input one stream is given (a longer stream is truncated, which a decoder refuses)
    pub per_stream_in: usize,
    /// the longest BNSH / BAHS / GLSLC output taken
    pub max_object: usize,
    /// a stream may expand to at most this many times the bytes it took (zip bombs)
    pub ratio: usize,
    /// streams inside streams: a file's own streams are depth 0, what is in them 1, ...; none is decoded at `depth` or deeper
    pub depth: usize,
    /// stream starts tried per file (the bytes of a texture hold a few `78 9C`)
    pub max_attempts: u32,
}

impl Default for CarveLimits {
    fn default() -> CarveLimits {
        CarveLimits {
            per_file_scan: 512 << 20,
            per_game_scan: 2 << 30,
            per_file_out: 128 << 20,
            per_stream_out: 32 << 20,
            per_stream_in: 16 << 20,
            max_object: 64 << 20,
            ratio: 64,
            depth: 3,
            max_attempts: 50_000,
        }
    }
}

/// What one file (or, summed, one game) cost and gave
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CarveStats {
    /// files searched
    pub files: u64,
    /// bytes searched: the file's own and what its streams expanded to
    pub scanned: u64,
    /// bytes the streams expanded to
    pub expanded: u64,
    /// streams decoded and searched
    pub streams: u64,
    /// streams, candidates or files that hit a limit (output, ratio, scan, attempts)
    pub capped: u64,
    /// candidates a reader refused
    pub rejected: u64,
    /// shaders carved (before the split drops the ones it has)
    pub shaders: u64,
}

impl CarveStats {
    pub fn add(&mut self, o: &CarveStats) {
        self.files += o.files;
        self.scanned += o.scanned;
        self.expanded += o.expanded;
        self.streams += o.streams;
        self.capped += o.capped;
        self.rejected += o.rejected;
        self.shaders += o.shaders;
    }
}

/// What a file's carve gave
#[derive(Debug, Default)]
pub struct FileCarve {
    pub shaders: Vec<Shader>,
    pub stats: CarveStats,
}

/// The bytes a file's head says are media or other data that never holds a shader: a PNG, a DDS, a RIFF / Ogg / FLAC stream, a JPEG, a Wwise bank. Skipping them is only a saving (they hold nothing
/// the readers or this fallback could take; the bytes of a texture or of a sound are where a random `78 9C` is most likely to turn up)
pub fn is_media(head: &[u8]) -> bool {
    const MAGICS: [&[u8]; 12] = [
        b"\x89PNG",
        b"DDS ",
        b"OggS",
        b"RIFF",
        b"RIFX",
        b"fLaC",
        b"BKHD",
        b"BNTX",
        b"\xff\xd8\xff",
        b"ID3",
        b"\x00\x00\x01\xba",
        b"\x1aE\xdf\xa3",
    ];
    MAGICS.iter().any(|m| starts(head, m))
}

/// the window searched at a time
const WINDOW: usize = 4 << 20;
/// the longest signature minus one (a signature that straddles two windows is found in the first)
const OVERLAP: usize = 9;
/// the bytes of a stream tried before the whole of it is read: a start that is not one fails within them
const PROBE: usize = 2048;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Kind {
    Bnsh,
    Bahs,
    Glslc,
    Zstd,
    Zlib,
    Gzip,
    Yaz0,
    Lz4,
    /// a wrapper of `codecs.rs` that has a magic
    Signed,
    /// a control section: only noted (the raw scan runs when one is there)
    Ctl,
}

/// why a stream gave nothing
enum Why {
    /// not a stream, or damaged / cut: the reader refused it
    Bad,
    /// it passes a limit
    Cap,
}

/// a decoded stream, and the bytes of input it took when the decoder says
struct Decoded {
    out: Vec<u8>,
    used: Option<usize>,
}

struct Carver<'a, 'c> {
    cx: &'a Ctx<'c>,
    lim: &'a CarveLimits,
    finders: Vec<(Kind, memchr::memmem::Finder<'static>)>,
    out: Vec<Shader>,
    st: CarveStats,
    scan_left: u64,
    out_left: u64,
    attempts: u32,
}

fn quiet_log(_: &str) {}

fn le32(b: &[u8], o: usize) -> Option<u32> {
    b.get(o..o + 4)
        .map(|x| u32::from_le_bytes([x[0], x[1], x[2], x[3]]))
}

fn read(src: &dyn Source, off: u64, n: usize) -> Vec<u8> {
    src.read(off, n).unwrap_or_default()
}

impl<'a, 'c> Carver<'a, 'c> {
    fn new(cx: &'a Ctx<'c>, lim: &'a CarveLimits, scan_left: u64) -> Self {
        let f = |k: Kind, n: &'static [u8]| (k, memchr::memmem::Finder::new(n));
        Carver {
            cx,
            lim,
            finders: vec![
                f(Kind::Bnsh, b"BNSH\0\0\0\0"),
                f(Kind::Bahs, b"BAHS"),
                f(Kind::Glslc, &GLSLC_MAGIC),
                f(Kind::Zstd, &ZSTD_MAGIC),
                f(Kind::Zlib, b"\x78\x01"),
                f(Kind::Zlib, b"\x78\x9c"),
                f(Kind::Zlib, b"\x78\xda"),
                f(Kind::Gzip, b"\x1f\x8b\x08"),
                f(Kind::Yaz0, b"Yaz0"),
                f(Kind::Lz4, &LZ4_FRAME_MAGIC),
                f(Kind::Signed, codecs::YAY0),
                f(Kind::Signed, codecs::MIO0),
                f(Kind::Signed, codecs::XZ),
                f(Kind::Signed, codecs::SNAPPY),
                f(Kind::Signed, codecs::LZ2K),
                f(Kind::Ctl, &CTL_MAGIC),
            ],
            out: Vec::new(),
            st: CarveStats::default(),
            scan_left,
            out_left: lim.per_file_out,
            attempts: 0,
        }
    }

    /// Search `src`, windows at a time, and take what is there. `base` is the label the shaders carry (`carve:/<file>` and, for a stream, `@<offset>` of each stream on the way).
    fn run(&mut self, src: &dyn Source, base: &str, depth: usize) {
        let len = src.len();
        let (mut off, mut skip_until) = (0u64, 0u64);
        let mut buf: Vec<u8> = Vec::new();
        let mut saw_ctl = false;
        while off < len {
            let mut step = (len - off).min(WINDOW as u64);
            if depth == 0 {
                if self.scan_left == 0 {
                    self.st.capped += 1;
                    break;
                }
                step = step.min(self.scan_left);
            }
            let want = ((len - off).min(step + OVERLAP as u64)) as usize;
            buf.resize(want, 0);
            let mut got = 0;
            while got < want {
                match src.read_at(off + got as u64, &mut buf[got..want]) {
                    Ok(0) | Err(_) => break,
                    Ok(k) => got += k,
                }
            }
            if got == 0 {
                break;
            }
            let step = step.min(got as u64);
            self.st.scanned += step;
            if depth == 0 {
                self.scan_left -= step;
            }
            let mut hits: Vec<(usize, Kind)> = Vec::new();
            for (k, f) in &self.finders {
                for p in f.find_iter(&buf[..got]) {
                    if (p as u64) < step {
                        hits.push((p, *k));
                    }
                }
            }
            hits.sort_unstable();
            for (p, k) in hits {
                let o = off + p as u64;
                if o < skip_until {
                    continue;
                }
                let end = match k {
                    Kind::Ctl => {
                        saw_ctl = true;
                        None
                    }
                    Kind::Bnsh => self.bnsh(src, o, base),
                    Kind::Bahs => self.bahs(src, o, base),
                    Kind::Glslc => self.glslc(src, o, base),
                    Kind::Zlib => {
                        // the window holds the two bytes; FCHECK makes the pair a multiple of 31
                        let pair = ((buf[p] as u32) << 8) | *buf.get(p + 1).unwrap_or(&0) as u32;
                        if !pair.is_multiple_of(31) {
                            None
                        } else {
                            self.stream(src, o, base, depth, k)
                        }
                    }
                    _ => self.stream(src, o, base, depth, k),
                };
                if let Some(e) = end {
                    skip_until = skip_until.max(e);
                }
            }
            if got < want {
                break; // a short read ends the file as far as this search can tell
            }
            off += step;
        }
        // control sections no GLSLC output or BNSH covers, in a buffer small enough to read whole (a decoded stream, a small file): `main`'s raw scan
        if saw_ctl && len as usize <= RAW_MAX && (depth > 0 || self.scan_left > 0) {
            let d = read(src, 0, len as usize);
            self.raw(&d, base);
        }
    }

    fn accept(&mut self, v: Vec<Shader>) -> bool {
        if v.is_empty() {
            return false;
        }
        self.st.shaders += v.len() as u64;
        self.out.extend(v);
        true
    }

    /// the shaders a reader accepted: where the bytes they came from end, or a rejected candidate
    fn took(&mut self, v: Vec<Shader>, end: u64) -> Option<u64> {
        if self.accept(v) {
            Some(end)
        } else {
            self.st.rejected += 1;
            None
        }
    }

    fn bnsh(&mut self, src: &dyn Source, o: u64, base: &str) -> Option<u64> {
        let head = read(src, o, 0x80);
        if head.len() < 0x64 || &head[0x60..0x64] != b"grsc" {
            return None;
        }
        let size = le32(&head, 0x1c)? as usize;
        if size < 0x80 || size > self.lim.max_object || o + size as u64 > src.len() {
            self.st.rejected += 1;
            return None;
        }
        let body = read(src, o, size);
        if body.len() != size {
            return None;
        }
        match bnsh_shaders(&body, 0, &format!("{base}@{o:#x}")) {
            Ok(v) => self.took(v, o + size as u64),
            Err(_) => {
                self.st.rejected += 1;
                None
            }
        }
    }

    fn bahs(&mut self, src: &dyn Source, o: u64, base: &str) -> Option<u64> {
        let head = read(src, o, 0x20);
        if head.len() < 0x20 {
            return None;
        }
        let (rsz, region) = (le32(&head, 0x18)? as u64, le32(&head, 0x1c)? as u64);
        let total = rsz + region;
        if region < 0x20 || total > self.lim.max_object as u64 || o + total > src.len() {
            return None; // `BAHS` in text or data: not a header
        }
        let body = read(src, o, total as usize);
        if body.len() as u64 != total {
            return None;
        }
        match bahs_shaders(self.cx, &body, &format!("{base}@{o:#x}")) {
            Ok(v) => self.took(v, o + total),
            Err(_) => {
                self.st.rejected += 1;
                None
            }
        }
    }

    fn glslc(&mut self, src: &dyn Source, o: u64, base: &str) -> Option<u64> {
        let head = read(src, o, 0x800);
        let (size, ..) = glslc_layout(&head, 0).ok()?;
        if size == 0 || size > self.lim.max_object {
            return None;
        }
        let n = glslc_window(&head, src.len() - o).ok()? as usize;
        let body = read(src, o, n);
        match glslc_shaders_window(&body, base, o as usize) {
            Ok(v) => self.took(v, o + size as u64),
            Err(_) => {
                self.st.rejected += 1;
                None
            }
        }
    }

    /// `main`'s raw scan of a buffer that holds control sections: the ones in no GLSLC output or BNSH, with the code area they name
    fn raw(&mut self, d: &[u8], base: &str) {
        if !contains(d, &CTL_MAGIC) {
            return;
        }
        let known: HashSet<Vec<u8>> = self
            .out
            .iter()
            .filter_map(|s| {
                let n = le32(&s.ctl, 0x20)? as usize;
                Some(s.ctl.get(..n)?.to_vec())
            })
            .collect();
        // the raw scan names every control section it cannot place on the log: a search of bytes that are not `main` has no business doing that
        let quiet = Ctx {
            rules: self.cx.rules,
            zstd: self.cx.zstd,
            common: self.cx.common,
            borrowed: self.cx.borrowed,
            zdicts: self.cx.zdicts,
            log: &quiet_log,
            files: self.cx.files,
            oodle: self.cx.oodle,
            bahs_var: Default::default(),
            target_nvn2: self.cx.target_nvn2,
        };
        match raw_shaders(&quiet, d, base, &known) {
            Ok(v) => {
                self.accept(v);
            }
            Err(_) => self.st.rejected += 1,
        }
    }

    /// a compressed stream at `o`: decoded within the limits, then searched
    fn stream(
        &mut self,
        src: &dyn Source,
        o: u64,
        base: &str,
        depth: usize,
        k: Kind,
    ) -> Option<u64> {
        if depth >= self.lim.depth {
            return None;
        }
        if self.attempts >= self.lim.max_attempts {
            if self.attempts == self.lim.max_attempts {
                self.attempts += 1;
                self.st.capped += 1;
            }
            return None;
        }
        // a start that is not a stream fails in its first bytes: that costs a 2 KiB read, not the stream's whole input
        let probe = read(src, o, PROBE);
        let probed = match k {
            Kind::Zlib => inflate::run(&probe, Wrap::Zlib, Some(1 << 16)).is_ok(),
            Kind::Gzip => inflate::gzip_member(&probe, 1 << 16).is_ok(),
            Kind::Lz4 => {
                probe.len() > 6
                    && probe[4] >> 6 == 1
                    && probe[4] & 2 == 0
                    && probe[5] & 0x8f == 0
                    && (4..=7).contains(&((probe[5] >> 4) & 7))
            }
            Kind::Yaz0 => probe.len() >= 16 && yaz0_size(&probe) > 0,
            _ => true,
        };
        if !probed {
            return None;
        }
        self.attempts += 1;
        if self.out_left == 0 {
            self.st.capped += 1;
            return None;
        }
        // what this stream may expand to: its own cap, and what the file has left
        let room = (self.lim.per_stream_out as u64).min(self.out_left) as usize;
        let want_in = (self.lim.per_stream_in as u64).min(src.len() - o) as usize;
        let inp: Vec<u8>;
        let res = match k {
            Kind::Zlib => {
                inp = read(src, o, want_in);
                self.limited(
                    inflate::run(&inp, Wrap::Zlib, Some(self.cap(room, inp.len()) + 1)),
                    room,
                    inp.len(),
                )
            }
            Kind::Gzip => {
                inp = read(src, o, want_in);
                self.limited(
                    inflate::gzip_member(&inp, self.cap(room, inp.len()) + 1),
                    room,
                    inp.len(),
                )
            }
            Kind::Zstd => {
                inp = read(src, o, want_in);
                self.zstd(&inp, room)
            }
            Kind::Lz4 => {
                inp = read(src, o, want_in);
                let cap = self.cap(room, inp.len());
                match lz4_frame_capped(&inp, cap) {
                    Ok(out) => Ok(Decoded { out, used: None }),
                    Err(e) if e.contains("passes") || e.contains("more than") => Err(Why::Cap),
                    Err(_) => Err(Why::Bad),
                }
            }
            Kind::Yaz0 => {
                let size = yaz0_size(&probe);
                // the input a Yaz0 stream of that size may take, and no more
                let take = (size + size / 8 + 0x40).min(want_in);
                inp = read(src, o, take);
                if size > room || size > self.lim.ratio.saturating_mul(inp.len()) {
                    Err(Why::Cap)
                } else {
                    yaz0(&inp, "carve")
                        .map(|out| Decoded { out, used: None })
                        .map_err(|_| Why::Bad)
                }
            }
            Kind::Signed => {
                inp = read(src, o, want_in);
                let cap = self.cap(room, inp.len());
                match codecs::open_signed(&inp, cap) {
                    Ok(r) if r.out.len() > self.lim.ratio.saturating_mul(r.used.max(PROBE)) => {
                        Err(Why::Cap)
                    }
                    Ok(r) => Ok(Decoded {
                        out: r.out,
                        used: Some(r.used),
                    }),
                    Err(codecs::Refused::Cap) => Err(Why::Cap),
                    Err(codecs::Refused::Bad) => Err(Why::Bad),
                }
            }
            _ => return None,
        };
        let d = match res {
            Ok(d) => d,
            Err(Why::Cap) => {
                // what was produced before the limit counts against the file (a bomb cannot be tried again and again)
                self.out_left = self.out_left.saturating_sub(room as u64 / 4);
                self.st.capped += 1;
                return None;
            }
            Err(Why::Bad) => return None,
        };
        self.out_left = self.out_left.saturating_sub(d.out.len() as u64);
        self.st.expanded += d.out.len() as u64;
        self.st.streams += 1;
        let at = format!("{base}@{o:#x}");
        self.run(&MemSource(&d.out), &at, depth + 1);
        d.used.map(|u| o + u as u64)
    }

    /// the most a stream of `n` input bytes may expand to
    fn cap(&self, room: usize, n: usize) -> usize {
        room.min(self.lim.ratio.saturating_mul(n.max(PROBE)))
    }

    /// a zlib / gzip decode: whole (its end reached) and within the cap, else why not
    fn limited(
        &self,
        r: Result<inflate::Inflated, String>,
        room: usize,
        n: usize,
    ) -> Result<Decoded, Why> {
        let r = r.map_err(|_| Why::Bad)?;
        let cap = self.cap(room, n);
        if r.out.len() > cap {
            return Err(Why::Cap);
        }
        if !r.eof {
            return Err(Why::Bad);
        }
        // the ratio of what it expanded to to what it took
        if r.out.len() > self.lim.ratio.saturating_mul(r.used.max(PROBE)) {
            return Err(Why::Cap);
        }
        Ok(Decoded {
            used: Some(r.used),
            out: r.out,
        })
    }

    fn zstd(&self, inp: &[u8], room: usize) -> Result<Decoded, Why> {
        let cap = self.cap(room, inp.len());
        if let Some(declared) = zstd::frame_size(inp)
            && declared > cap as u64
        {
            return Err(Why::Cap);
        }
        let n = zstd::frame_len(inp, 0)
            .filter(|&n| n <= inp.len())
            .ok_or(Why::Bad)?;
        let did = zstd::dict_id(inp);
        let dict = if did != 0 {
            Some(self.cx.zdicts.get(&did).ok_or(Why::Bad)?.as_slice())
        } else {
            None
        };
        let cap = room.min(self.lim.ratio.saturating_mul(n.max(PROBE)));
        let out = self
            .cx
            .zstd
            .decompress(&inp[..n], dict, Some(cap + 1))
            .map_err(|_| Why::Bad)?;
        if out.len() > cap {
            return Err(Why::Cap);
        }
        Ok(Decoded { out, used: Some(n) })
    }
}

/// the largest buffer `raw_shaders` is run on (it searches the whole of it for relocations)
const RAW_MAX: usize = 16 << 20;

/// Carve one file: the shaders found by their bytes, whatever the container. `rel` is the file's path (the label's, `carve:/<rel>@<offset>`). The file is searched up to
/// `lim.per_file_scan` bytes; a stream is decoded within `lim`. Nothing here fails: what no reader accepts is left, and counted in the stats.
pub fn carve_source(cx: &Ctx<'_>, src: &dyn Source, rel: &str, lim: &CarveLimits) -> FileCarve {
    let mut c = Carver::new(cx, lim, lim.per_file_scan);
    c.st.files = 1;
    c.run(src, &format!("carve:/{rel}"), 0);
    FileCarve {
        shaders: c.out,
        stats: c.st,
    }
}

/// carve a buffer already in memory (a stream, a member)
pub fn carve_bytes(cx: &Ctx<'_>, d: &[u8], rel: &str, lim: &CarveLimits) -> FileCarve {
    carve_source(cx, &MemSource(d), rel, lim)
}
