//! The interpreter: walks the typed tree over the bytes of one file.
//!
//! What a reader is given is hostile twice over: the file (a damaged or a made-up container) and, for the same price, the reader itself. So nothing here trusts either: every offset is
//! checked against the bytes there are, every sum is checked for overflow, every allocation is charged to a memory budget before it is made, every step to a work budget, and the depth of
//! the calls to a depth budget. A reader has no way to write a file, to open one that is not handed to it, or to reach the network: there is no such operation.

use crate::lex::Fmt;
use crate::tree::*;
use crate::{Done, Host, Input, Limits, RunError, Why};
use std::cell::Cell;
use std::ops::Deref;
use std::rc::Rc;
use std::sync::Arc;

/// bytes of a file read at a time for its numbers
const PAGE: usize = 64 << 10;
/// a slice of a file this short is read through the page
const SMALL: u64 = 4 << 10;
/// a file is searched in windows that double from the first size to the second: a hit near the start costs a small read, a long search large ones
const FIRST_WINDOW: usize = 4 << 10;
const WINDOW: usize = 1 << 20;
/// what a name of a member may take
const NAME: usize = 512;
/// a buffer being written is charged by steps of this
const STEP: usize = 16 << 10;
/// steps between two looks at the stop request
const LOOK: u64 = 1 << 20;

/// Memory in use by the buffers of one run, and what is left of the budget
struct Meter {
    live: Cell<u64>,
}

/// A buffer in memory, counted while it lives
struct Buf {
    v: Vec<u8>,
    m: Rc<Meter>,
}

impl Drop for Buf {
    fn drop(&mut self) {
        self.m
            .live
            .set(self.m.live.get().saturating_sub(self.v.len() as u64));
    }
}

#[derive(Clone)]
enum Data {
    /// one of the files
    File(u16),
    Mem(Rc<Buf>),
    /// a text of the reader
    Const(Arc<[u8]>),
}

/// `len` bytes of something from `off`: always inside it
#[derive(Clone)]
struct Slice {
    data: Data,
    off: u64,
    len: u64,
}

/// bytes in hand
enum Held {
    Mem(Rc<Buf>, usize, usize),
    Const(Arc<[u8]>, usize, usize),
    Own(Buf),
}

impl Deref for Held {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match self {
            Held::Mem(b, a, e) => &b.v[*a..*e],
            Held::Const(b, a, e) => &b[*a..*e],
            Held::Own(b) => &b.v,
        }
    }
}

/// How a block ended
enum Flow {
    On,
    Break,
    Continue,
    Return,
    Stop,
    Skip,
}

/// The error in a box: a result of a number then travels in two registers, in the inside of every loop
type R<T> = Result<T, Box<Why>>;

#[cold]
fn bad<T>(m: impl Into<String>) -> R<T> {
    Err(Box::new(Why::Reader(m.into())))
}

#[cold]
fn over<T>(m: &'static str) -> R<T> {
    Err(Box::new(Why::Budget(m)))
}

struct Page {
    file: u16,
    off: u64,
    v: Vec<u8>,
}

/// A buffer being written: its bytes and the most it may hold
#[derive(Default)]
struct Out {
    v: Vec<u8>,
    max: usize,
    /// what is charged for it: `STEP` bytes at a time, so that one more byte is nearly always free
    charged: usize,
}

pub(crate) struct Vm<'a> {
    prog: &'a Program,
    files: &'a [&'a dyn Input],
    host: &'a mut dyn Host,
    limits: &'a Limits,
    part: (u32, u32),
    meter: Rc<Meter>,
    page: Page,
    ints: Vec<i64>,
    bytes: Vec<Slice>,
    outs: Vec<Out>,
    /// where the variables of the function in hand start, for each kind
    base: [usize; 3],
    depth: u32,
    work: u64,
    look: u64,
    /// bytes every decode gave together
    unpacked: u64,
    found: u64,
    used: i64,
    line: u32,
    /// the value a `return` gives
    ret_int: i64,
    ret_bytes: Option<Slice>,
}

fn empty() -> Slice {
    Slice {
        data: Data::Const(Arc::from(Vec::new())),
        off: 0,
        len: 0,
    }
}

/// the integer in exactly `w.bytes` bytes
#[inline(always)]
fn decode(w: Width, b: &[u8]) -> R<i64> {
    let v = match (b, w.big) {
        ([a], _) => *a as u64,
        ([a, b], false) => u16::from_le_bytes([*a, *b]) as u64,
        ([a, b], true) => u16::from_be_bytes([*a, *b]) as u64,
        ([a, b, c, d], false) => u32::from_le_bytes([*a, *b, *c, *d]) as u64,
        ([a, b, c, d], true) => u32::from_be_bytes([*a, *b, *c, *d]) as u64,
        (_, true) => b.iter().fold(0, |v, x| v << 8 | *x as u64),
        (_, false) => b.iter().rev().fold(0, |v, x| v << 8 | *x as u64),
    };
    if w.signed {
        let s = 64 - 8 * w.bytes as u32;
        return Ok(((v << s) as i64) >> s);
    }
    if v > i64::MAX as u64 {
        return bad(format!(
            "u64 value {v:#x} is too big for a size or an offset (i64 reads it as it is)"
        ));
    }
    Ok(v as i64)
}

impl<'a> Vm<'a> {
    pub fn new(
        prog: &'a Program,
        files: &'a [&'a dyn Input],
        host: &'a mut dyn Host,
        limits: &'a Limits,
        part: (u32, u32),
    ) -> Vm<'a> {
        Vm {
            prog,
            files,
            host,
            limits,
            part,
            meter: Rc::new(Meter { live: Cell::new(0) }),
            page: Page {
                file: u16::MAX,
                off: 0,
                v: Vec::new(),
            },
            ints: Vec::new(),
            bytes: Vec::new(),
            outs: Vec::new(),
            base: [0; 3],
            depth: 0,
            work: 0,
            // a budget under `LOOK` is what a reader run on a member may be left: looked at as soon as it is passed
            look: LOOK.min(limits.work.saturating_add(1)),
            unpacked: 0,
            found: 0,
            used: 0,
            line: 0,
            ret_int: 0,
            ret_bytes: None,
        }
    }

    pub fn run(mut self) -> Result<Done, RunError> {
        let main = &self.prog.main;
        self.frame(main);
        self.depth = main.depth;
        // a reader run on a member has what the calls above it left
        let ended = if main.depth > self.limits.depth {
            over("the reader's functions call each other too deep")
        } else {
            self.block(&main.body)
        };
        let mine = match ended {
            Ok(Flow::Skip) => false,
            Ok(_) => true,
            Err(why) => match *why {
                Why::End(mine) => mine,
                why => {
                    return Err(RunError {
                        line: self.line,
                        why,
                        work: self.work,
                        unpacked: self.unpacked,
                        found: self.found,
                    });
                }
            },
        };
        Ok(Done {
            mine,
            found: self.found,
            work: self.work,
            unpacked: self.unpacked,
        })
    }

    fn frame(&mut self, f: &Func) {
        self.base = [self.ints.len(), self.bytes.len(), self.outs.len()];
        self.ints.resize(self.base[0] + f.slots[0] as usize, 0);
        self.bytes
            .resize_with(self.base[1] + f.slots[1] as usize, empty);
        self.outs
            .resize_with(self.base[2] + f.slots[2] as usize, Out::default);
    }

    // ---- budgets ------------------------------------------------------------------------------------------------------------------------

    #[inline(always)]
    fn spend(&mut self, n: u64) -> R<()> {
        self.work = self.work.saturating_add(n);
        if self.work < self.look {
            return Ok(());
        }
        self.look()
    }

    #[cold]
    fn look(&mut self) -> R<()> {
        {
            if self.work > self.limits.work {
                return over("the reader does too much work on this file");
            }
            self.look = self.work + LOOK;
            if self.host.stop() {
                return Err(Box::new(Why::Stopped));
            }
        }
        Ok(())
    }

    /// charges `n` bytes about to be allocated
    fn take(&mut self, n: u64) -> R<()> {
        if n > self.limits.buffer {
            return over("one buffer is bigger than a reader may have");
        }
        let live = self.meter.live.get().saturating_add(n);
        if live > self.limits.memory {
            return over("the reader holds too much memory");
        }
        self.meter.live.set(live);
        Ok(())
    }

    /// a buffer of `have` bytes about to get `more`: refused before they are made (`take` charges the whole of it once it is)
    fn fits(&self, have: usize, more: u64) -> R<()> {
        if (have as u64).saturating_add(more) > self.limits.buffer {
            return over("one buffer is bigger than a reader may have");
        }
        Ok(())
    }

    /// gives back what `take` charged for bytes that were not made, or are smaller than asked
    fn give_back(&self, n: u64) {
        self.meter.live.set(self.meter.live.get().saturating_sub(n));
    }

    /// these bytes as a slice, when `take` has charged them already
    fn charged(&self, v: Vec<u8>) -> Slice {
        let len = v.len() as u64;
        Slice {
            data: Data::Mem(Rc::new(Buf {
                v,
                m: self.meter.clone(),
            })),
            off: 0,
            len,
        }
    }

    /// `more` bytes at the end of a buffer being made, charged before they are written: what runs while it is being made sees it
    fn more(&mut self, b: &mut Buf, more: u64) -> R<()> {
        self.fits(b.v.len(), more)?;
        self.take(more)
    }

    /// a counted buffer of these bytes (their size not charged yet)
    fn hold(&mut self, v: Vec<u8>) -> R<Buf> {
        self.take(v.len() as u64)?;
        Ok(Buf {
            v,
            m: self.meter.clone(),
        })
    }

    // ---- the files ----------------------------------------------------------------------------------------------------------------------

    /// `buf.len()` bytes of a file at `off`, all of them
    fn read_file(&mut self, file: u16, off: u64, buf: &mut [u8]) -> R<()> {
        let f = self.files[file as usize];
        let mut got = 0;
        while got < buf.len() {
            match f.read_at(off + got as u64, &mut buf[got..]) {
                Ok(0) => return bad("the file ends before its length"),
                Ok(n) => got += n.min(buf.len() - got),
                Err(e) => return bad(e),
            }
        }
        Ok(())
    }

    /// the page of `file` that holds [off, off + n), n at most [`SMALL`]
    fn paged(&mut self, file: u16, off: u64, n: usize) -> R<&[u8]> {
        let hit = self.page.file == file
            && off >= self.page.off
            && off + n as u64 <= self.page.off + self.page.v.len() as u64;
        if !hit {
            let len = self.files[file as usize].len();
            // a page starts a little before, for readers that go back over a header
            let start = off & !0xfff;
            let want = (PAGE as u64).min(len - start) as usize;
            let mut v = std::mem::take(&mut self.page.v);
            self.page.file = u16::MAX;
            v.resize(want, 0);
            self.read_file(file, start, &mut v)?;
            self.page = Page {
                file,
                off: start,
                v,
            };
            self.spend(PAGE as u64 / 256)?;
        }
        let a = (off - self.page.off) as usize;
        Ok(&self.page.v[a..a + n])
    }

    /// the bytes of a slice, in hand
    fn grab(&mut self, s: &Slice) -> R<Held> {
        let (a, n) = (s.off, s.len);
        Ok(match &s.data {
            Data::Mem(b) => Held::Mem(b.clone(), a as usize, (a + n) as usize),
            Data::Const(b) => Held::Const(b.clone(), a as usize, (a + n) as usize),
            Data::File(_) if n == 0 => Held::Own(self.hold(Vec::new())?),
            Data::File(f) if n <= SMALL => {
                let v = self.paged(*f, a, n as usize)?.to_vec();
                Held::Own(self.hold(v)?)
            }
            Data::File(f) => {
                self.take(n)?;
                let mut b = Buf {
                    v: vec![0; n as usize],
                    m: self.meter.clone(),
                };
                self.spend(n / 256)?;
                self.read_file(*f, a, &mut b.v)?;
                Held::Own(b)
            }
        })
    }

    fn read(&mut self, w: Width, s: &Slice, off: i64) -> R<i64> {
        let n = w.bytes as u64;
        let at = u64::try_from(off)
            .ok()
            .filter(|o| o.checked_add(n).is_some_and(|e| e <= s.len));
        let Some(at) = at else {
            return bad(format!(
                "{n} byte(s) at {off:#x} lie outside the {:#x} there are",
                s.len
            ));
        };
        let a = s.off + at;
        match &s.data {
            Data::Mem(b) => decode(w, &b.v[a as usize..(a + n) as usize]),
            Data::Const(b) => decode(w, &b[a as usize..(a + n) as usize]),
            Data::File(f) => {
                let f = *f;
                decode(w, self.paged(f, a, n as usize)?)
            }
        }
    }

    fn same(&mut self, a: &Slice, b: &Slice) -> R<bool> {
        if a.len != b.len {
            return Ok(false);
        }
        self.spend(a.len / 256)?;
        let (a, b) = (self.grab(a)?, self.grab(b)?);
        Ok(*a == *b)
    }

    fn find(&mut self, d: &Slice, needle: &Slice, from: i64) -> R<i64> {
        let needle = self.grab(needle)?;
        if needle.is_empty() || needle.len() > SMALL as usize {
            return bad("find: the bytes to look for are 1 to 4096");
        }
        let Some(from) = u64::try_from(from).ok().filter(|f| *f <= d.len) else {
            return bad(format!(
                "find: {from:#x} lies outside the {:#x} bytes there are",
                d.len
            ));
        };
        let Data::File(f) = d.data else {
            let h = self.grab(d)?;
            let hit = memchr::memmem::find(&h[from as usize..], &needle);
            let seen = hit.map_or(d.len - from, |p| p as u64);
            self.spend(seen / 64)?;
            return Ok(hit.map_or(-1, |p| (from + p as u64) as i64));
        };
        // a file is searched a window at a time, each with the bytes a needle over its end takes
        let finder = memchr::memmem::Finder::new(&*needle);
        let mut w = self.hold(Vec::new())?;
        let (mut at, mut size) = (from, FIRST_WINDOW);
        while at < d.len {
            let n = (d.len - at).min((size + needle.len() - 1) as u64) as usize;
            if n > w.v.len() {
                self.take((n - w.v.len()) as u64)?;
                w.v.resize(n, 0);
            }
            self.spend(n as u64 / 64)?;
            self.read_file(f, d.off + at, &mut w.v[..n])?;
            if let Some(p) = finder.find(&w.v[..n]) {
                return Ok((at + p as u64) as i64);
            }
            at += size as u64;
            size = (size * 2).min(WINDOW);
        }
        Ok(-1)
    }

    // ---- values -------------------------------------------------------------------------------------------------------------------------

    /// A number. The kinds an inner loop is made of are here, and nothing that needs room on the stack: a decoder written in the language spends its time in this function.
    fn int(&mut self, e: &Int) -> R<i64> {
        match e {
            Int::Const(n) => Ok(*n),
            Int::Var(s) => Ok(self.ints[self.base[0] + *s as usize]),
            Int::OpVar(op, s, b) => arith(*op, self.ints[self.base[0] + *s as usize], *b),
            Int::Op(op, a, b) => {
                let a = self.int(a)?;
                let b = self.int(b)?;
                arith(*op, a, b)
            }
            Int::AndThen(a, b) => Ok((self.int(a)? != 0 && self.int(b)? != 0) as i64),
            Int::OrElse(a, b) => Ok((self.int(a)? != 0 || self.int(b)? != 0) as i64),
            Int::Not(a) => Ok((self.int(a)? == 0) as i64),
            Int::ReadVar(w, s, at) => {
                let at = self.int(at)?;
                let s = &self.bytes[self.base[1] + *s as usize];
                let n = w.bytes as u64;
                if at >= 0 && s.len >= n && at as u64 <= s.len - n {
                    let a = s.off + at as u64;
                    // the bytes in memory, or in the page of the file at hand, without counting a reference
                    match &s.data {
                        Data::Mem(b) => return decode(*w, &b.v[a as usize..(a + n) as usize]),
                        Data::File(f)
                            if *f == self.page.file
                                && a >= self.page.off
                                && a + n <= self.page.off + self.page.v.len() as u64 =>
                        {
                            let a = (a - self.page.off) as usize;
                            return decode(*w, &self.page.v[a..a + n as usize]);
                        }
                        _ => {}
                    }
                }
                self.read_far(*w, s.clone(), at)
            }
            Int::LenBuf(o) => Ok(self.outs[self.base[2] + *o as usize].v.len() as i64),
            Int::Len(d) if matches!(**d, Bytes::Var(_)) => match **d {
                Bytes::Var(s) => Ok(self.bytes[self.base[1] + s as usize].len as i64),
                _ => Ok(0),
            },
            e => self.int_rest(e),
        }
    }

    #[inline(never)]
    fn read_far(&mut self, w: Width, s: Slice, at: i64) -> R<i64> {
        self.read(w, &s, at)
    }

    /// the ones that are not in the inside of a loop
    #[inline(never)]
    fn int_rest(&mut self, e: &Int) -> R<i64> {
        Ok(match e {
            Int::Len(d) => self.val(d)?.len as i64,
            Int::Neg(a) => match self.int(a)?.checked_neg() {
                Some(v) => v,
                None => return bad("a number overflows"),
            },
            Int::Read(w, d, at) => {
                let d = self.val(d)?;
                let at = self.int(at)?;
                self.read(*w, &d, at)?
            }
            Int::ReadBuf(w, o, at) => {
                let at = self.int(at)?;
                let o = &self.outs[self.base[2] + *o as usize];
                let n = w.bytes as usize;
                let b = usize::try_from(at)
                    .ok()
                    .and_then(|a| o.v.get(a..a.checked_add(n)?));
                match b {
                    Some(b) => decode(*w, b)?,
                    None => {
                        return bad(format!(
                            "{n} byte(s) at {at:#x} lie outside the {:#x} the buffer holds",
                            o.v.len()
                        ));
                    }
                }
            }
            Int::Same(a, b) => {
                let (a, b) = (self.val(a)?, self.val(b)?);
                self.same(&a, &b)? as i64
            }
            Int::Starts(d, p) | Int::Ends(d, p) => {
                let (d, p) = (self.val(d)?, self.val(p)?);
                if p.len > d.len {
                    return Ok(0);
                }
                let part = Slice {
                    off: if matches!(e, Int::Starts(..)) {
                        d.off
                    } else {
                        d.off + d.len - p.len
                    },
                    len: p.len,
                    data: d.data,
                };
                self.same(&part, &p)? as i64
            }
            Int::Find(d, n, from) => {
                let (d, n) = (self.val(d)?, self.val(n)?);
                let from = match from {
                    Some(f) => self.int(f)?,
                    None => 0,
                };
                self.find(&d, &n, from)?
            }
            Int::Has(d, a, n) => {
                let len = self.val(d)?.len;
                let (a, n) = (self.int(a)?, self.int(n)?);
                (a >= 0 && n >= 0 && (a as u64).saturating_add(n as u64) <= len) as i64
            }
            Int::Stage(c, k) => {
                let (c, k) = (self.val(c)?, self.val(k)?);
                self.spend(16)?;
                let (c, k) = (self.grab(&c)?, self.grab(&k)?);
                self.host.stage(&c, &k) as i64
            }
            Int::Number(d) => {
                let d = self.val(d)?;
                if d.len == 0 || d.len > 18 {
                    return Ok(-1);
                }
                let h = self.grab(&d)?;
                let mut v = 0i64;
                for c in h.iter() {
                    if !c.is_ascii_digit() {
                        return Ok(-1);
                    }
                    v = v * 10 + (*c - b'0') as i64;
                }
                v
            }
            Int::Crc32(d) => {
                let d = self.val(d)?;
                self.spend(d.len / 16)?;
                crc32(&self.grab(&d)?) as i64
            }
            Int::Fnv1a(d) => {
                let d = self.val(d)?;
                self.spend(d.len / 8)?;
                self.grab(&d)?.iter().fold(0x811c_9dc5u32, |h, &c| {
                    (h ^ c as u32).wrapping_mul(0x0100_0193)
                }) as i64
            }
            Int::Used => self.used,
            Int::Call(f, args) => {
                self.call(*f, args)?;
                self.ret_int
            }
            // every other kind is `int`'s own
            _ => return bad("not a number"),
        })
    }

    /// `d[a..b]`: inside d, or an error that says so
    fn slice(&self, d: Slice, a: i64, e: Option<i64>) -> R<Slice> {
        let len = d.len as i64;
        let e = e.unwrap_or(len);
        if a < 0 || e < a || e > len {
            return bad(format!(
                "bytes {a:#x}..{e:#x} lie outside the {len:#x} there are"
            ));
        }
        Ok(Slice {
            off: d.off + a as u64,
            len: (e - a) as u64,
            data: d.data,
        })
    }

    fn val(&mut self, e: &Bytes) -> R<Slice> {
        Ok(match e {
            Bytes::File(i) => Slice {
                data: Data::File(*i),
                off: 0,
                len: self.files[*i as usize].len(),
            },
            Bytes::Var(s) => self.bytes[self.base[1] + *s as usize].clone(),
            Bytes::Const(i) => {
                let c = &self.prog.consts[*i as usize];
                Slice {
                    data: Data::Const(c.clone()),
                    off: 0,
                    len: c.len() as u64,
                }
            }
            Bytes::Slice(d, a, end) => {
                let d = self.val(d)?;
                let a = self.int(a)?;
                let e = match end {
                    End::Open => None,
                    End::At(e) => Some(self.int(e)?),
                    End::Len(n) => {
                        let n = self.int(n)?;
                        match a.checked_add(n) {
                            Some(e) if n >= 0 => Some(e),
                            _ => return bad(format!("{n} bytes from {a:#x}: no such length")),
                        }
                    }
                };
                self.slice(d, a, e)?
            }
            Bytes::Clip(d, a, n) => {
                let d = self.val(d)?;
                let (a, n) = (self.int(a)?.max(0), self.int(n)?.max(0));
                let len = d.len as i64;
                let a = a.min(len);
                let e = a.saturating_add(n).min(len);
                self.slice(d, a, Some(e))?
            }
            Bytes::Load(d) => {
                let d = self.val(d)?;
                match d.data {
                    Data::File(_) => {
                        let b = match self.grab(&d)? {
                            Held::Own(b) => b,
                            h => {
                                let v = h.to_vec();
                                self.hold(v)?
                            }
                        };
                        Slice {
                            data: Data::Mem(Rc::new(b)),
                            off: 0,
                            len: d.len,
                        }
                    }
                    _ => d,
                }
            }
            Bytes::Zstr(d, at) => {
                let d = self.val(d)?;
                let at = self.int(at)?;
                self.zstr(d, at)?
            }
            Bytes::Lower(d) => {
                let d = self.val(d)?;
                let h = self.grab(&d)?;
                self.spend(d.len / 64)?;
                self.take(d.len)?;
                self.charged(h.to_ascii_lowercase())
            }
            Bytes::Text(parts) => {
                // counted as it grows (and given back when it is not made): a part may call a function that makes another text
                let mut t = self.hold(Vec::new())?;
                for p in parts {
                    match p {
                        Part::Lit(b) => {
                            self.more(&mut t, b.len() as u64)?;
                            t.v.extend_from_slice(b);
                        }
                        Part::Int(e, f) => {
                            let n = self.int(e)?;
                            let n = number(n, *f);
                            self.more(&mut t, n.len() as u64)?;
                            t.v.extend_from_slice(n.as_bytes());
                        }
                        Part::Bytes(e, f) => {
                            let d = self.val(e)?;
                            // in hexadecimal a byte makes two
                            let each = if *f == Fmt::Bytes { 2 } else { 1 };
                            self.fits(t.v.len(), d.len.saturating_mul(each))?;
                            self.spend(d.len / 64)?;
                            let h = self.grab(&d)?;
                            self.take(d.len.saturating_mul(each))?;
                            if *f == Fmt::Bytes {
                                for b in h.iter() {
                                    t.v.push(HEX[(b >> 4) as usize]);
                                    t.v.push(HEX[(b & 15) as usize]);
                                }
                            } else {
                                t.v.extend_from_slice(&h);
                            }
                        }
                    }
                }
                let len = t.v.len() as u64;
                Slice {
                    data: Data::Mem(Rc::new(t)),
                    off: 0,
                    len,
                }
            }
            Bytes::Unpack {
                codecs,
                from,
                size,
                how,
            } => {
                let from = self.val(from)?;
                let n = self.int(size)?;
                self.unpack(codecs, &from, n, *how)?
            }
            Bytes::Crypt(how, d, key, iv) => {
                let (d, key) = (self.val(d)?, self.val(key)?);
                let iv = match iv {
                    Some(e) => Some(self.val(e)?),
                    None => None,
                };
                self.crypt(*how, &d, &key, iv.as_ref())?
            }
            Bytes::Done(o) => {
                let i = self.base[2] + *o as usize;
                let v = std::mem::take(&mut self.outs[i].v);
                // its bytes were charged as they were written: what was charged ahead is given back
                let (len, charged) = (v.len() as u64, std::mem::take(&mut self.outs[i].charged));
                let live = self.meter.live.get() + len;
                self.meter.live.set(live.saturating_sub(charged as u64));
                Slice {
                    data: Data::Mem(Rc::new(Buf {
                        v,
                        m: self.meter.clone(),
                    })),
                    off: 0,
                    len,
                }
            }
            Bytes::Call(f, args) => {
                self.call(*f, args)?;
                self.ret_bytes.take().unwrap_or_else(empty)
            }
        })
    }

    /// the bytes from `at` to the NUL
    fn zstr(&mut self, d: Slice, at: i64) -> R<Slice> {
        let Some(a) = u64::try_from(at).ok().filter(|a| *a < d.len) else {
            return bad(format!(
                "a text at {at:#x} lies outside the {:#x} bytes there are",
                d.len
            ));
        };
        // a name is short: look near first, and in the whole of a file only for a long one
        let near = Slice {
            data: d.data.clone(),
            off: d.off + a,
            len: match d.data {
                Data::File(_) => (d.len - a).min(512),
                _ => d.len - a,
            },
        };
        let nul = memchr::memchr(0, &self.grab(&near)?);
        // a slice in memory is searched to its end, however long the name is
        self.spend(nul.map_or(near.len, |p| p as u64) / 64)?;
        let e = match nul {
            Some(p) => at + p as i64,
            None if near.len == d.len - a => -1,
            None => {
                let nul = Slice {
                    data: Data::Const(Arc::from([0u8].as_slice())),
                    off: 0,
                    len: 1,
                };
                self.find(&d, &nul, at)?
            }
        };
        if e < 0 {
            return bad(format!("the text at {at:#x} has no end"));
        }
        self.slice(d, at, Some(e))
    }

    fn unpack(&mut self, codecs: &[Codec], from: &Slice, n: i64, how: Size) -> R<Slice> {
        let Some(n) = u64::try_from(n).ok().filter(|n| *n <= self.limits.buffer) else {
            return bad(format!(
                "unpack: {n} bytes is not a size a reader may ask ({} at most)",
                self.limits.buffer
            ));
        };
        let inp = self.grab(from)?;
        self.spend((from.len + n) / 16)?;
        // room for the answer, given back if it is shorter
        self.take(n)?;
        let mut why = String::new();
        for c in codecs {
            match self.host.unpack(*c, &inp, n as usize, how) {
                Ok(u)
                    if u.data.len() as u64 > n
                        || (how == Size::Exact && u.data.len() as u64 != n) =>
                {
                    why = format!("{} gives {} bytes, not {n}", c.name(), u.data.len());
                }
                Ok(u) => {
                    let len = u.data.len() as u64;
                    self.decoded(len)?;
                    self.give_back(n - len);
                    self.used = u.used.min(inp.len()) as i64;
                    return Ok(Slice {
                        data: Data::Mem(Rc::new(Buf {
                            v: u.data,
                            m: self.meter.clone(),
                        })),
                        off: 0,
                        len,
                    });
                }
                Err(e) => why = format!("{}: {e}", c.name()),
            }
        }
        self.give_back(n);
        bad(why)
    }

    /// counts the bytes a decode gave, this reader's or those of the readers run on a member
    fn decoded(&mut self, n: u64) -> R<()> {
        self.unpacked = self.unpacked.saturating_add(n);
        if self.unpacked > self.limits.unpacked {
            return over("the file unpacks to more than a reader may ask");
        }
        Ok(())
    }

    fn crypt(&mut self, how: Crypt, d: &Slice, key: &Slice, iv: Option<&Slice>) -> R<Slice> {
        self.spend(d.len / 16)?;
        let key = self.grab(key)?;
        let data = self.grab(d)?;
        if how == Crypt::Xor {
            if key.is_empty() {
                return bad("xor: an empty key");
            }
            self.take(d.len)?;
            let mut v = Vec::with_capacity(data.len());
            for part in data.chunks(key.len()) {
                v.extend(part.iter().zip(key.iter()).map(|(a, b)| a ^ b));
            }
            return Ok(self.charged(v));
        }
        let iv = match iv {
            Some(s) => self.grab(s)?.to_vec(),
            None => Vec::new(),
        };
        self.take(d.len)?;
        let why = match self
            .host
            .aes(&data, &key, (how == Crypt::AesCbc).then_some(&iv))
        {
            Ok(v) if v.len() as u64 == d.len => return Ok(self.charged(v)),
            Ok(_) => "aes: not the same length".into(),
            Err(e) => format!("aes: {e}"),
        };
        self.give_back(d.len);
        bad(why)
    }

    /// a name of a member, or a message: text on one line, cut at [`NAME`] bytes
    fn name(&mut self, e: &Bytes) -> R<String> {
        let mut s = self.val(e)?;
        s.len = s.len.min(NAME as u64);
        let h = self.grab(&s)?;
        Ok(String::from_utf8_lossy(&h)
            .chars()
            .map(|c| if c.is_control() { '?' } else { c })
            .collect())
    }

    // ---- calls --------------------------------------------------------------------------------------------------------------------------

    fn call(&mut self, index: u16, args: &[Arg]) -> R<()> {
        let prog = self.prog;
        let f = &prog.funcs[index as usize];
        let depth = self.depth + f.depth + 1;
        if depth > self.limits.depth {
            return over("the reader's functions call each other too deep");
        }
        let mut ints = [0i64; 12];
        let mut bytes: Vec<Slice> = Vec::new();
        for (i, a) in args.iter().enumerate() {
            match a {
                Arg::Int(e) => ints[i] = self.int(e)?,
                Arg::Bytes(e) => bytes.push(self.val(e)?),
            }
        }
        let (base, was, line) = (self.base, self.depth, self.line);
        self.frame(f);
        let mut k = 0;
        for (i, t) in f.params.iter().enumerate() {
            if *t == Ty::Int {
                self.ints[self.base[0] + k] = ints[i];
                k += 1;
            }
        }
        for (i, b) in bytes.into_iter().enumerate() {
            let at = self.base[1] + i;
            self.bytes[at] = b;
        }
        self.depth = depth;
        let r = self.block(&f.body);
        for o in self.base[2]..self.outs.len() {
            self.drop_out(o);
        }
        self.ints.truncate(self.base[0]);
        self.bytes.truncate(self.base[1]);
        self.outs.truncate(self.base[2]);
        self.base = base;
        self.depth = was;
        match r? {
            // the reader itself ends inside a function
            Flow::Stop => Err(Box::new(Why::End(true))),
            Flow::Skip => Err(Box::new(Why::End(false))),
            _ => {
                self.line = line;
                Ok(())
            }
        }
    }

    /// a buffer that is written no more: its bytes are not counted any longer
    fn drop_out(&mut self, i: usize) {
        self.outs[i].v = Vec::new();
        let charged = std::mem::take(&mut self.outs[i].charged) as u64;
        let live = self.meter.live.get();
        self.meter.live.set(live.saturating_sub(charged));
    }

    // ---- statements ---------------------------------------------------------------------------------------------------------------------

    /// room for `n` more bytes in a buffer, charged
    #[inline(always)]
    fn grow(&mut self, o: u16, n: usize) -> R<usize> {
        let i = self.base[2] + o as usize;
        let out = &self.outs[i];
        if n <= out.charged - out.v.len() {
            return Ok(i);
        }
        self.charge(i, n)
    }

    #[cold]
    fn charge(&mut self, i: usize, n: usize) -> R<usize> {
        let out = &self.outs[i];
        let (len, max) = (out.v.len(), out.max);
        if n > max - len {
            return bad(format!(
                "the buffer holds {len} of {max} bytes: no room for {n}"
            ));
        }
        let want = (len + n).next_multiple_of(STEP).min(max);
        let live = self
            .meter
            .live
            .get()
            .saturating_add((want - out.charged) as u64);
        if live > self.limits.memory {
            return over("the reader holds too much memory");
        }
        self.meter.live.set(live);
        self.outs[i].charged = want;
        Ok(i)
    }

    fn block(&mut self, b: &Block) -> R<Flow> {
        for s in b {
            self.spend(s.cost as u64)?;
            self.line = s.line;
            match self.step(&s.kind)? {
                Flow::On => {}
                f => return Ok(f),
            }
        }
        Ok(Flow::On)
    }

    /// the statements an inner loop is made of
    #[inline(always)]
    fn step(&mut self, k: &Do) -> R<Flow> {
        match k {
            Do::Int(s, e) => {
                let v = self.int(e)?;
                self.ints[self.base[0] + *s as usize] = v;
                Ok(Flow::On)
            }
            Do::If(c, a, b) => {
                let b = if self.int(c)? != 0 { a } else { b };
                if b.is_empty() {
                    return Ok(Flow::On);
                }
                self.block(b)
            }
            Do::Push(o, v) => {
                let v = self.int(v)?;
                if v as u64 > 255 {
                    return bad(not_a_byte(v));
                }
                let i = self.grow(*o, 1)?;
                self.outs[i].v.push(v as u8);
                Ok(Flow::On)
            }
            Do::Copy(o, back, n) => {
                let back = self.int(back)?;
                let n = self.int(n)?;
                self.copy_back(*o, back, n)?;
                Ok(Flow::On)
            }
            Do::Break => Ok(Flow::Break),
            Do::Continue => Ok(Flow::Continue),
            k => self.step_rest(k),
        }
    }

    /// `copy(o, back, n)`
    fn copy_back(&mut self, o: u16, back: i64, n: i64) -> R<()> {
        let have = self.outs[self.base[2] + o as usize].v.len();
        if n < 0 || back < 1 || back as u64 > have as u64 {
            return bad(format!(
                "copy: {n} bytes from {back} back in a buffer of {have} bytes"
            ));
        }
        self.spend(n as u64 / 16)?;
        let n = n as usize;
        let i = self.grow(o, n)?;
        let v = &mut self.outs[i].v;
        // the source may run into what is written: whole periods of it at a time
        let start = have - back as usize;
        let mut left = n;
        while left > 0 {
            let k = left.min(v.len() - start);
            v.extend_from_within(start..start + k);
            left -= k;
        }
        Ok(())
    }

    #[inline(never)]
    fn step_rest(&mut self, k: &Do) -> R<Flow> {
        match k {
            Do::Bytes(s, e) => {
                let v = self.val(e)?;
                self.bytes[self.base[1] + *s as usize] = v;
            }
            Do::Buf(s, max) => {
                let max = self.int(max)?;
                let Some(max) = u64::try_from(max).ok().filter(|m| *m <= self.limits.buffer) else {
                    return bad(format!(
                        "buf: {max} bytes is not a size a reader may ask ({} at most)",
                        self.limits.buffer
                    ));
                };
                let i = self.base[2] + *s as usize;
                self.drop_out(i);
                self.outs[i].max = max as usize;
            }
            Do::While(c, body) => loop {
                let line = self.line;
                if self.int(c)? == 0 {
                    break;
                }
                self.spend(1)?;
                match self.block(body)? {
                    Flow::On | Flow::Continue => {}
                    Flow::Break => break,
                    f => return Ok(f),
                }
                self.line = line;
            },
            Do::For {
                var,
                from,
                to,
                body,
                parallel,
            } => {
                let (mut a, mut b) = (self.int(from)?, self.int(to)?);
                if *parallel && self.part.1 > 1 && a < b {
                    // this run's share of the turns: consecutive ones, so that the shares in order are the whole loop in order
                    let (p, n) = (self.part.0 as i128, self.part.1 as i128);
                    let (lo, span) = (a as i128, b as i128 - a as i128);
                    a = (lo + span * p / n) as i64;
                    b = (lo + span * (p + 1) / n) as i64;
                }
                while a < b {
                    self.spend(1)?;
                    self.ints[self.base[0] + *var as usize] = a;
                    match self.block(body)? {
                        Flow::On | Flow::Continue => {}
                        Flow::Break => break,
                        f => return Ok(f),
                    }
                    a += 1;
                }
            }
            Do::Stop => return Ok(Flow::Stop),
            Do::Skip => return Ok(Flow::Skip),
            Do::Need(c, why) => {
                if self.int(c)? == 0 {
                    let m = match why {
                        Some(w) => self.name(w)?,
                        None => "a check of the reader failed".into(),
                    };
                    return bad(m);
                }
            }
            Do::Fail(why) => {
                let m = self.name(why)?;
                return bad(m);
            }
            Do::Log(e) => {
                let m = self.name(e)?;
                self.found(1)?;
                self.host.log(&m);
            }
            Do::Try(a, b) => {
                let (base, depth) = (self.base, self.depth);
                let tops = [self.ints.len(), self.bytes.len(), self.outs.len()];
                match self.block(a) {
                    Err(e) if matches!(*e, Why::Reader(_)) => {
                        // the error may have left functions half way: back to this one's variables
                        for o in tops[2]..self.outs.len() {
                            self.drop_out(o);
                        }
                        self.ints.truncate(tops[0]);
                        self.bytes.truncate(tops[1]);
                        self.outs.truncate(tops[2]);
                        self.base = base;
                        self.depth = depth;
                        return self.block(b);
                    }
                    r => return r,
                }
            }
            Do::Return(v) => {
                match v {
                    None => {}
                    Some(Arg::Int(e)) => self.ret_int = self.int(e)?,
                    Some(Arg::Bytes(e)) => self.ret_bytes = Some(self.val(e)?),
                }
                return Ok(Flow::Return);
            }
            Do::Call(f, args) => self.call(*f, args)?,
            Do::Scan(d, name, required) => {
                let d = self.val(d)?;
                let name = self.name(name)?;
                self.found(1)?;
                self.spend(d.len / 16)?;
                let h = self.grab(&d)?;
                let left = Limits {
                    work: self.limits.work - self.work.min(self.limits.work),
                    memory: self.limits.memory - self.meter.live.get().min(self.limits.memory),
                    found: self.limits.found - self.found.min(self.limits.found),
                    unpacked: self.limits.unpacked - self.unpacked.min(self.limits.unpacked),
                    // the member's readers run on the same native stack, above this one's calls
                    depth: self.limits.depth - self.depth.min(self.limits.depth),
                    ..self.limits.clone()
                };
                let got = self.host.scan(&name, &h, &left)?;
                // before a refusal, which `try` may catch: what the readers run on the member spent and found is spent
                self.spend(got.work)?;
                self.decoded(got.unpacked)?;
                self.found(got.found.max(got.shaders))?;
                if let Some(why) = got.refused {
                    return bad(why);
                }
                if *required && got.shaders == 0 {
                    return bad(format!("{name}: no shader in it"));
                }
            }
            Do::Shader {
                ctl,
                code,
                name,
                pair,
            } => {
                let (ctl, code) = (self.val(ctl)?, self.val(code)?);
                let name = self.name(name)?;
                self.found(1)?;
                self.spend((ctl.len + code.len) / 64)?;
                let (c, k) = (self.grab(&ctl)?, self.grab(&code)?);
                self.host
                    .shader(&name, *pair, &c, &k)
                    .map_err(|e| Box::new(Why::Reader(e)))?;
            }
            Do::PutInt(o, w, v) => {
                let v = self.int(v)?;
                let n = w.bytes as usize;
                if n < 8 && (v < -(1 << (8 * n - 1)) || v >= 1 << (8 * n)) {
                    return bad(format!("put: {v} does not fit {n} byte(s)"));
                }
                let i = self.grow(*o, n)?;
                if w.big {
                    self.outs[i].v.extend_from_slice(&v.to_be_bytes()[8 - n..]);
                } else {
                    self.outs[i].v.extend_from_slice(&v.to_le_bytes()[..n]);
                }
            }
            Do::Set(o, at, v) => {
                let (at, v) = (self.int(at)?, self.int(v)?);
                let i = self.base[2] + *o as usize;
                let slot = usize::try_from(at)
                    .ok()
                    .and_then(|a| self.outs[i].v.get_mut(a));
                match (slot, u8::try_from(v)) {
                    (Some(x), Ok(v)) => *x = v,
                    (None, _) => return bad(format!("{at:#x} lies outside the buffer")),
                    _ => return bad(format!("{v} is not a byte")),
                }
            }
            Do::Append(o, d) => {
                let d = self.val(d)?;
                self.spend(d.len / 64)?;
                let h = self.grab(&d)?;
                let i = self.grow(*o, h.len())?;
                self.outs[i].v.extend_from_slice(&h);
            }
            Do::Fill(o, v, n) => {
                let (v, n) = (self.int(v)?, self.int(n)?);
                let (Ok(v), Ok(n)) = (u8::try_from(v), usize::try_from(n)) else {
                    return bad("fill: a byte and a length");
                };
                self.spend(n as u64 / 64)?;
                let i = self.grow(*o, n)?;
                let len = self.outs[i].v.len();
                self.outs[i].v.resize(len + n, v);
            }
            // every other kind is `step`'s own
            _ => {}
        }
        Ok(Flow::On)
    }

    fn found(&mut self, n: u64) -> R<()> {
        self.found = self.found.saturating_add(n);
        if self.found > self.limits.found {
            return over("the reader gives too many members");
        }
        Ok(())
    }
}

#[cold]
fn not_a_byte(v: i64) -> String {
    format!("push: {v} is not a byte")
}

const HEX: &[u8; 16] = b"0123456789abcdef";

fn number(n: i64, f: Fmt) -> String {
    match f {
        Fmt::Hex { prefix, width } => {
            let s = format!("{:0w$x}", n as u64, w = width as usize);
            if prefix { format!("0x{s}") } else { s }
        }
        _ => n.to_string(),
    }
}

#[cold]
fn bad_shift(b: i64) -> R<i64> {
    bad(format!("a shift by {b}"))
}

#[inline(always)]
fn arith(op: Op, a: i64, b: i64) -> R<i64> {
    let v = match op {
        Op::Add => a.checked_add(b),
        Op::Sub => a.checked_sub(b),
        Op::Mul => a.checked_mul(b),
        Op::Div if b == 0 => return bad("a division by zero"),
        Op::Div => a.checked_div(b),
        Op::Rem if b == 0 => return bad("a division by zero"),
        Op::Rem => a.checked_rem(b),
        Op::Shl | Op::Shr if !(0..64).contains(&b) => return bad_shift(b),
        // a bit lost at the top is an overflow like any other
        Op::Shl => Some(a << b).filter(|v| v >> b == a),
        Op::Shr => Some(a >> b),
        Op::And => Some(a & b),
        Op::Or => Some(a | b),
        Op::Xor => Some(a ^ b),
        Op::Eq => Some((a == b) as i64),
        Op::Ne => Some((a != b) as i64),
        Op::Lt => Some((a < b) as i64),
        Op::Le => Some((a <= b) as i64),
        Op::Gt => Some((a > b) as i64),
        Op::Ge => Some((a >= b) as i64),
        Op::Min => Some(a.min(b)),
        Op::Max => Some(a.max(b)),
        Op::Align => {
            if a < 0 || b <= 0 {
                return bad("align: a number and a size");
            }
            a.checked_add((b - a % b) % b)
        }
    };
    match v {
        Some(v) => Ok(v),
        None => bad("a number overflows"),
    }
}

/// CRC-32 (IEEE), a byte at a time: a reader checks an index with it, not gigabytes
fn crc32(d: &[u8]) -> u32 {
    const T: [u32; 256] = {
        let mut t = [0u32; 256];
        let mut i = 0;
        while i < 256 {
            let mut c = i as u32;
            let mut k = 0;
            while k < 8 {
                c = if c & 1 != 0 {
                    0xedb8_8320 ^ (c >> 1)
                } else {
                    c >> 1
                };
                k += 1;
            }
            t[i] = c;
            i += 1;
        }
        t
    };
    !d.iter()
        .fold(!0u32, |c, b| T[((c ^ *b as u32) & 255) as usize] ^ (c >> 8))
}
