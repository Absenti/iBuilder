//! nn::jit: code a game generates at run time (Super Mario 64 of Super Mario 3D All-Stars translates the N64 code its precompiled NRO lacks through the game's JIT plugin).
//!
//! iOS runs no code made at run time. The engine (`host/hle_jit.c`) runs the plugin there all the same, as it is ordinary signed code of the game, and interprets what it writes; an image
//! holds that code signed, for the CPU to run (never needed, only faster: [`device`]). The Mac host runs the plugin's code as it is, and captures it (`DM_JIT_CAPTURE=<dir>`: one
//! `<key>.jit` file, format DMJ5, per request). An image is three files: `jit.img` (the code memory's first part, which iOS takes from the game image's signed `__TEXT,__dm<tag>_jit`
//! section, not from the file), `jit.tsv` (the layout and the requests) and `jit.out` (the outputs, for a host that does not run the plugin; empty in an image made on the device), read
//! from the serve folder (`DM_JIT_SERVE`, or on iOS the folder `jit` beside the RomFS).
//!
//! Here:
//! - [`build`]: the port of nxnative's `dm/tools/jit_capture.py` (9f59267e): captures of two Mac runs in different layouts make one position-independent image (address
//!   sequences become `adrp` / `add` to a canonical layout, requests moved off their captured offset keep their branches out of the block, output words that are host addresses
//!   become relocations); the files it writes are the script's, byte for byte.
//! - the build's staging ([`stage_image`]): `Documents/games/<id>/jit/` holds the game's image (`jit.img`, `jit.tsv`, `jit.out`, copied from a Mac or built here) and its captures
//!   (`jit/capture/<run>/*.jit`, one folder per run); the image is (re)built from the captures when they are newer, checked, and copied into the program's `flat/jit/`, where the
//!   assembler embeds `jit.img` as `__TEXT,__dm<tag>_jit` (`ibuilder_macho::assemble::jit_piece`).
//! - [`device`]: the image an iPhone makes of its own captures.
//! - the boot ([`set_jit_env`]): `DM_JIT_SERVE=<flat>/jit` when an image was staged, and on iOS `DM_JIT_CAPTURE`, where the engine keeps the code its interpreter spends its time in;
//!   on the Mac the per-game setting `jit_capture` (`Documents/games/<id>/settings.tsv`) sets `DM_JIT_CAPTURE` to a new `jit/capture/<run>/` instead.

use crate::ctx::Ctx;
use crate::util::{is_dir, is_file, list_names, parse_int0, read_text};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

#[path = "jit_device.rs"]
pub mod device;

/// The code memory's page: the image is padded to it (hle_jit.c maps it page by page).
pub const PAGE: u64 = 0x4000;
/// `nop`: the two words an address sequence leaves after its `adrp` / `add`.
pub const NOP: u32 = 0xd503_201f;
/// The serve folder the engine reads `jit.tsv` / `jit.out` from (`hle_jit.c`); on the Mac it maps `jit.img` from it too.
pub const SERVE_ENV: &str = "DM_JIT_SERVE";
/// The folder the Mac host writes its captures to (`hle_jit.c jit_capture_dir`).
pub const CAPTURE_ENV: &str = "DM_JIT_CAPTURE";
/// The image's folder: `Documents/games/<id>/jit/` (the source) and `<flat>/jit/` (what the build staged: the engine's "jit beside the RomFS").
pub const JIT_DIR: &str = "jit";
/// The captures' folder inside [`JIT_DIR`]: one folder per run.
pub const CAPTURE_DIR: &str = "capture";
/// The per-game setting (`Documents/games/<id>/settings.tsv`, `jit_capture<TAB>1`) that makes the next boots capture.
pub const CAPTURE_SETTING: &str = "jit_capture";
/// The import that says a program uses nn::jit (upstream's survey: main imports it).
pub const CREATE_SYMBOL: &[u8] =
    b"_ZN2nn3jit20CreateJitEnvironmentEPNS0_9JitHandleERKNS0_27JitEnvironmentConfigurationERKNS0_13JitPluginInfoEPvm";
/// The image's three files.
pub const IMAGE_FILES: [&str; 3] = ["jit.img", "jit.tsv", "jit.out"];

fn align(v: u64, a: u64) -> u64 {
    v.div_ceil(a) * a
}

/// Python's `f"{v:x}"` for a signed value (`-1c` for -0x1c).
fn hex_signed(v: i128) -> String {
    if v < 0 {
        format!("-{:x}", -v)
    } else {
        format!("{v:x}")
    }
}

// ---- the captures ---------------------------------------------------------------------------------------------------------------------

/// One region of the layout a request was made in: a module, or the code (`jit_rx`), data (`jit_ro`) or transfer memory (`jit_tmem`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Region {
    pub base: u64,
    pub size: u64,
    /// a module's patch area in front of its base
    pub pre: u64,
}

/// One `<key>.jit` file (DMJ5) of the Mac host's capture (`jit_capture.py read`).
#[derive(Clone, Debug)]
pub struct Capture {
    pub key: String,
    pub cmd: u32,
    pub c0: (u64, u64),
    /// the request's data with host words masked
    pub data: [u8; 32],
    pub dsize: u64,
    pub insha: [u8; 32],
    /// the request's data as it was
    pub raw: [u8; 32],
    pub ret: i32,
    /// the code the plugin wrote: offset and size in the code memory
    pub o0: (u64, u64),
    /// its data: offset and size in the data memory
    pub o1: (u64, u64),
    /// the regions in the file's order (a later one of the same name replaces the value, in the first one's place: a Python dict)
    pub regs: Vec<(String, Region)>,
    pub code: Vec<u8>,
    pub ro: Vec<u8>,
    pub out: Vec<u8>,
    /// the run it comes from: its code memory's base
    pub session: u64,
}

impl Capture {
    fn reg(&self, name: &str) -> Option<Region> {
        self.regs.iter().find(|(n, _)| n == name).map(|(_, r)| *r)
    }
}

struct Reader<'a> {
    b: &'a [u8],
    o: usize,
    what: &'a str,
}

impl Reader<'_> {
    fn take(&mut self, n: usize) -> Result<&[u8], String> {
        let end = self
            .o
            .checked_add(n)
            .filter(|&e| e <= self.b.len())
            .ok_or_else(|| format!("[RED] {}: truncated", self.what))?;
        let s = &self.b[self.o..end];
        self.o = end;
        Ok(s)
    }
    fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> Result<u64, String> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn b32(&mut self) -> Result<[u8; 32], String> {
        Ok(self.take(32)?.try_into().unwrap())
    }
    fn bytes(&mut self, n: u64) -> Result<Vec<u8>, String> {
        let n = usize::try_from(n).map_err(|_| format!("[RED] {}: truncated", self.what))?;
        Ok(self.take(n)?.to_vec())
    }
}

/// `read`: one capture file. Its key is the file's name (`load` replaces it with [`rekey`]'s).
pub fn read_capture(path: &Path) -> Result<Capture, String> {
    let b = fs::read(path).map_err(|e| format!("[RED] {}: {e}", path.display()))?;
    let what = path.display().to_string();
    if !b.starts_with(b"DMJ5") {
        return Err(format!(
            "[RED] {what}: not a capture of this format (rewrite it with the current host)"
        ));
    }
    let mut r = Reader {
        b: &b,
        o: 4,
        what: &what,
    };
    let cmd = r.u32()?;
    let (c0o, c0s, insz, dsize) = (r.u64()?, r.u64()?, r.u64()?, r.u64()?);
    let (insha, data, raw) = (r.b32()?, r.b32()?, r.b32()?);
    let outsz = r.u64()?;
    let ret = r.u32()? as i32;
    let o0 = (r.u64()?, r.u64()?);
    let o1 = (r.u64()?, r.u64()?);
    let nr = r.u32()?;
    let mut regs: Vec<(String, Region)> = Vec::new();
    for _ in 0..nr {
        let raw_name = r.take(16)?;
        let end = raw_name.iter().position(|&c| c == 0).unwrap_or(16);
        let name = String::from_utf8(raw_name[..end].to_vec())
            .map_err(|_| format!("[RED] {what}: a region name is not UTF-8"))?;
        let reg = Region {
            base: r.u64()?,
            size: r.u64()?,
            pre: r.u64()?,
        };
        match regs.iter_mut().find(|(n, _)| *n == name) {
            Some(slot) => slot.1 = reg,
            None => regs.push((name, reg)),
        }
    }
    let code = r.bytes(o0.1)?;
    let ro = r.bytes(o1.1)?;
    let out = r.bytes(outsz)?;
    let _ = insz; // the input (up to 1 MB) follows: the image does not use it
    let session = regs
        .iter()
        .find(|(n, _)| n == "jit_rx")
        .map(|(_, r)| r.base)
        .ok_or_else(|| format!("[RED] {what}: no jit_rx region"))?;
    let key = path
        .file_name()
        .map(|n| n.to_string_lossy().trim_end_matches(".jit").to_string())
        .unwrap_or_default();
    Ok(Capture {
        key,
        cmd,
        c0: (c0o, c0s),
        data,
        dsize,
        insha,
        raw,
        ret,
        o0,
        o1,
        regs,
        code,
        ro,
        out,
        session,
    })
}

/// `span_mask`: the 32-byte mask of the request bytes named by spans such as `0-7,24-27,30` (a span is one byte or an inclusive range).
pub fn span_mask(spans: &str) -> Result<[u8; 32], String> {
    let mut m = [0u8; 32];
    for sp in spans.split(',') {
        let (first, last) = sp.split_once('-').unwrap_or((sp, ""));
        let num = |s: &str| {
            parse_int0(s)
                .and_then(|v| usize::try_from(v).ok())
                .ok_or_else(|| format!("jit_key_data: {s:?} is not a byte index"))
        };
        let a = num(first)?;
        let b = if last.is_empty() { a } else { num(last)? };
        for i in a..=b {
            *m.get_mut(i)
                .ok_or_else(|| format!("jit_key_data: byte {i} is past the 32 request bytes"))? =
                0xff;
        }
    }
    Ok(m)
}

/// `key_masks`: command → 32-byte mask, from the words of the profile key `jit_key_data` (`4:0-7,24-27`).
pub fn key_masks(words: &[String]) -> Result<BTreeMap<u32, [u8; 32]>, String> {
    let mut out = BTreeMap::new();
    for item in words {
        let parts: Vec<&str> = item.split(':').collect();
        let [cmd, spans] = parts[..] else {
            return Err(format!("jit_key_data: {item:?} is not <command>:<spans>"));
        };
        let cmd: u32 = cmd
            .trim()
            .parse()
            .map_err(|_| format!("jit_key_data: {item:?}: no command number"))?;
        out.insert(cmd, span_mask(spans)?);
    }
    Ok(out)
}

/// `out_codes`: command → (entries, count, size) offsets, from the words of the profile key `jit_out_code` (`4:entries=4,count=0x20004,size=0x20000`).
pub fn out_codes(words: &[String]) -> Result<BTreeMap<u32, (u64, u64, u64)>, String> {
    let mut out = BTreeMap::new();
    for item in words {
        let parts: Vec<&str> = item.split(':').collect();
        let [cmd, kv] = parts[..] else {
            return Err(format!(
                "jit_out_code: {item:?} is not <command>:<key>=<value>,…"
            ));
        };
        let cmd: u32 = cmd
            .trim()
            .parse()
            .map_err(|_| format!("jit_out_code: {item:?}: no command number"))?;
        let mut d = HashMap::new();
        for x in kv.split(',') {
            let (k, v) = x
                .split_once('=')
                .filter(|(_, v)| !v.contains('='))
                .ok_or_else(|| format!("jit_out_code: {x:?} is not <key>=<value>"))?;
            d.insert(k, v);
        }
        let get = |k: &str| {
            d.get(k)
                .and_then(|v| parse_int0(v))
                .and_then(|v| u64::try_from(v).ok())
                .ok_or_else(|| format!("jit_out_code: {item:?} has no number {k}="))
        };
        out.insert(cmd, (get("entries")?, get("count")?, get("size")?));
    }
    Ok(out)
}

/// `rekey`: the request's key as hle_jit.c `jit_key` makes it: SHA-256 of the command, the data size, the data and the input's hash, first 16 bytes in hex. The data: host words
/// masked by value, unless the profile names the command's request bytes: then those bytes as they are.
pub fn rekey(r: &Capture, masks: &BTreeMap<u32, [u8; 32]>) -> String {
    let mut d = r.data;
    if let Some(m) = masks.get(&r.cmd) {
        for (i, x) in d.iter_mut().enumerate() {
            *x = if (i as u64) < r.dsize { r.raw[i] } else { 0 } & m[i];
        }
    }
    let mut h = Sha256::new();
    h.update(u64::from(r.cmd).to_le_bytes());
    h.update(r.dsize.to_le_bytes());
    h.update(d);
    h.update(r.insha);
    h.finalize()[..16]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The requests by key, in the order they were first met; per key one capture per run (a capture folder used twice adds nothing).
pub type Captures = Vec<(String, Vec<Capture>)>;

/// `load`: every `<key>.jit` of `dirs` (each folder's files in name order), keyed by [`rekey`].
pub fn load(dirs: &[PathBuf], masks: &BTreeMap<u32, [u8; 32]>) -> Result<Captures, String> {
    let mut recs: Captures = Vec::new();
    let mut at: HashMap<String, usize> = HashMap::new();
    for d in dirs {
        let rd = fs::read_dir(d).map_err(|e| format!("[RED] {}: {e}", d.display()))?;
        let mut names: Vec<String> = rd
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".jit"))
            .collect();
        names.sort();
        for f in names {
            let mut r = read_capture(&d.join(&f))?;
            r.key = rekey(&r, masks);
            let i = *at.entry(r.key.clone()).or_insert_with(|| {
                recs.push((r.key.clone(), Vec::new()));
                recs.len() - 1
            });
            recs[i].1.push(r);
        }
    }
    for (_, rl) in &mut recs {
        let mut seen = HashSet::new();
        rl.retain(|r| seen.insert(r.session));
    }
    Ok(recs)
}

// ---- the instructions ----------------------------------------------------------------------------------------------------------------

fn words(code: &[u8]) -> Vec<u32> {
    code.as_chunks::<4>()
        .0
        .iter()
        .map(|&c| u32::from_le_bytes(c))
        .collect()
}

fn pack(w: &[u32]) -> Vec<u8> {
    w.iter().flat_map(|x| x.to_le_bytes()).collect()
}

/// `seqs`: (position, register, value) of each `movz #, lsl #48; movk lsl #32; movk lsl #16; movk` on one register.
fn seqs(code: &[u8]) -> Vec<(usize, u32, u64)> {
    let w = words(code);
    let mut out = Vec::new();
    let mut i = 0;
    while i + 3 < w.len() {
        let a = w[i];
        if a & 0xffe0_0000 == 0xd2e0_0000 {
            let rd = a & 31;
            if w[i + 1] & 0xffe0_001f == 0xf2c0_0000 | rd
                && w[i + 2] & 0xffe0_001f == 0xf2a0_0000 | rd
                && w[i + 3] & 0xffe0_001f == 0xf280_0000 | rd
            {
                let f = |x: u32| u64::from((x >> 5) & 0xffff);
                let v = f(a) << 48 | f(w[i + 1]) << 32 | f(w[i + 2]) << 16 | f(w[i + 3]);
                out.push((i * 4, rd, v));
                i += 4;
                continue;
            }
        }
        i += 1;
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Branch {
    B26,
    B19,
    B14,
    /// adr / adrp / literal loads: the forms the image does not move
    Lit,
}

/// `branch_target`: the kind and target of a PC-relative instruction at `pos`, `None` for the others.
fn branch_target(word: u32, pos: i128) -> Option<(Branch, i128)> {
    let sx = |v: u32, bits: u32| -> i128 {
        let m = 1i128 << (bits - 1);
        ((i128::from(v)) ^ m) - m
    };
    if word & 0x7c00_0000 == 0x1400_0000 {
        return Some((Branch::B26, pos + sx(word & 0x3ff_ffff, 26) * 4));
    }
    if word & 0xff00_0010 == 0x5400_0000 || word & 0x7e00_0000 == 0x3400_0000 {
        return Some((Branch::B19, pos + sx((word >> 5) & 0x7_ffff, 19) * 4));
    }
    if word & 0x7e00_0000 == 0x3600_0000 {
        return Some((Branch::B14, pos + sx((word >> 5) & 0x3fff, 14) * 4));
    }
    if word & 0x1f00_0000 == 0x1000_0000 || word & 0x3b00_0000 == 0x1800_0000 {
        return Some((Branch::Lit, 0));
    }
    None
}

/// `set_branch`: the branch with its displacement replaced.
fn set_branch(word: u32, kind: Branch, disp: i128) -> Result<u32, String> {
    let d = disp.div_euclid(4);
    let reach = |bits: u32| -(1i128 << (bits - 1)) <= d && d < 1i128 << (bits - 1);
    match kind {
        Branch::B26 if reach(26) => Ok(word & 0xfc00_0000 | (d as u32) & 0x3ff_ffff),
        Branch::B19 if reach(19) => Ok(word & 0xff00_001f | ((d as u32) & 0x7_ffff) << 5),
        Branch::B14 if reach(14) => Ok(word & 0xfff8_001f | ((d as u32) & 0x3fff) << 5),
        Branch::Lit => Err("a literal form has no branch to move".into()),
        _ => Err("branch out of reach".into()),
    }
}

/// `adrp_add`: `adrp xd; add xd, xd, #lo12; nop; nop` at `pos` reaching `target`.
fn adrp_add(rd: u32, pos: i128, target: i128) -> Result<[u32; 4], String> {
    let pages = (target >> 12) - (pos >> 12);
    if !(-(1i128 << 20)..(1i128 << 20)).contains(&pages) {
        return Err("adrp out of reach".into());
    }
    let p = pages as u32;
    let adrp = 0x9000_0000 | (p & 3) << 29 | ((p >> 2) & 0x7_ffff) << 5 | rd;
    let add = 0x9100_0000 | ((target & 0xfff) as u32) << 10 | rd << 5 | rd;
    Ok([adrp, add, NOP, NOP])
}

/// `region_of`: the region a host address lies in (its patch area in front included), and the offset from its base.
fn region_of(regs: &[(String, Region)], v: u64) -> Option<(&str, i128)> {
    let v = i128::from(v);
    regs.iter().find_map(|(n, r)| {
        let (base, size, pre) = (i128::from(r.base), i128::from(r.size), i128::from(r.pre));
        (base - pre <= v && v < base + size).then_some((n.as_str(), v - base))
    })
}

// ---- the image -----------------------------------------------------------------------------------------------------------------------

/// What stopped a build.
#[derive(Debug)]
enum Stop {
    /// `Unplaced`: a run's code refers to code memory that none of its own requests holds
    Unplaced {
        session: u64,
        off: i128,
    },
    Fail(String),
}

impl From<String> for Stop {
    fn from(s: String) -> Stop {
        Stop::Fail(s)
    }
}

/// What a build made: the script's summary line, its `[RED]` lines, and the requests whose captures disagree after relocation (the script's exit status 1).
#[derive(Debug, Default)]
pub struct Built {
    pub summary: String,
    pub red: Vec<String>,
    pub disagree: Vec<String>,
}

/// `build`: the image of the captures in `dirs`, written to `out_dir` (`jit.img`, `jit.tsv`, `jit.out`; `None`: only the check). A run whose code calls into code memory it did
/// not capture itself (one that started after an in-process program switch, or a second run in the same folder: the host skips a request already there) is left out, and the rest
/// builds. `Err` for what the script stops on (`sys.exit` / an assertion).
pub fn build(
    dirs: &[PathBuf],
    out_dir: Option<&Path>,
    masks: &BTreeMap<u32, [u8; 32]>,
    ocs: &BTreeMap<u32, (u64, u64, u64)>,
) -> Result<Built, String> {
    let mut recs = load(dirs, masks)?;
    let mut red = Vec::new();
    loop {
        if recs.is_empty() {
            return Err("[RED] no captures".into());
        }
        match build_from(&recs, masks, ocs, out_dir) {
            Ok(mut b) => {
                red.append(&mut b.red);
                b.red = red;
                return Ok(b);
            }
            Err(Stop::Fail(e)) => return Err(e),
            Err(Stop::Unplaced { session, off }) => {
                let n = recs
                    .iter()
                    .flat_map(|(_, rl)| rl)
                    .filter(|r| r.session == session)
                    .count();
                let only = recs
                    .iter()
                    .filter(|(_, rl)| rl.iter().all(|r| r.session == session))
                    .count();
                red.push(format!(
                    "[RED] capture session {session:#x} left out (code offset {} of session {session:#x} lies in no captured request): its {n} requests, {only} of them captured in no other session",
                    py_hex(off)
                ));
                for (_, rl) in &mut recs {
                    rl.retain(|r| r.session != session);
                }
                recs.retain(|(_, rl)| !rl.is_empty());
            }
        }
    }
}

/// Python's `f"{v:#x}"`.
fn py_hex(v: i128) -> String {
    if v < 0 {
        format!("-{:#x}", -v)
    } else {
        format!("{v:#x}")
    }
}

fn build_from(
    recs: &Captures,
    masks: &BTreeMap<u32, [u8; 32]>,
    ocs: &BTreeMap<u32, (u64, u64, u64)>,
    out_dir: Option<&Path>,
) -> Result<Built, Stop> {
    let any_r = &recs[0].1[0];
    let need = |r: &Capture, n: &str| {
        r.reg(n)
            .ok_or_else(|| Stop::Fail(format!("[RED] {}: no {n} region", r.key)))
    };
    let rx_size = need(any_r, "jit_rx")?.size;
    let ro_size = need(any_r, "jit_ro")?.size;
    // Canonical layout: the code memory at 0, then every module in load order (the order of the capture's regions), 16 KB aligned, a front patch area in front of its base
    let mut mods: Vec<(String, (u64, u64, u64))> = Vec::new();
    let mut cur = align(rx_size, PAGE);
    for (name, r) in &any_r.regs {
        if name.starts_with("jit_") {
            continue;
        }
        let off = align(cur + r.pre, PAGE);
        mods.push((name.clone(), (off, r.size, r.pre)));
        cur = off + r.size;
    }
    let module = |name: &str| mods.iter().find(|(n, _)| n == name).map(|(_, m)| *m);
    for (_, rl) in recs {
        for r in rl {
            for (name, g) in &r.regs {
                if name.starts_with("jit_") {
                    continue;
                }
                match module(name) {
                    Some((_, size, pre)) if (size, pre) == (g.size, g.pre) => {}
                    other => {
                        return Err(Stop::Fail(format!(
                            "[RED] {}: module {name} is {:#x} + {:#x} here, {} elsewhere",
                            r.key,
                            g.size,
                            g.pre,
                            other
                                .map(|(o, s, p)| format!("({o}, {s}, {p})"))
                                .unwrap_or_else(|| "None".into())
                        )));
                    }
                }
            }
        }
    }
    // Placement: requests that every capture made at the same offset keep it, first come first served; the rest go after the end
    let max_n = recs.iter().map(|(_, rl)| rl.len()).max().unwrap_or(0);
    let mut order: Vec<usize> = (0..recs.len()).collect();
    order.sort_by(|&a, &b| {
        let ka = (
            std::cmp::Reverse(recs[a].1.len()),
            recs[a].1[0].o0.0,
            &recs[a].0,
        );
        let kb = (
            std::cmp::Reverse(recs[b].1.len()),
            recs[b].1[0].o0.0,
            &recs[b].0,
        );
        ka.cmp(&kb)
    });
    let mut placed: Vec<(u64, u64)> = Vec::new();
    let mut where_: Vec<Option<u64>> = vec![None; recs.len()];
    let free = |placed: &[(u64, u64)], o: u64, n: u64| {
        placed.iter().all(|&(p, m)| o + n <= p || p + m <= o)
    };
    for &k in &order {
        let rl = &recs[k].1;
        let offs: HashSet<u64> = rl.iter().map(|r| r.o0.0).collect();
        let n = rl[0].o0.1;
        if offs.len() == 1 {
            let o = rl[0].o0.0;
            if free(&placed, o, n) && rl.len() == max_n {
                where_[k] = Some(o);
                placed.push((o, n));
            }
        }
    }
    let mut end = align(placed.iter().map(|&(o, n)| o + n).max().unwrap_or(0), 64);
    for &k in &order {
        if where_[k].is_some() {
            continue;
        }
        let n = recs[k].1[0].o0.1;
        where_[k] = Some(end);
        placed.push((end, n));
        end = align(end + n, 64);
    }
    let where_: Vec<u64> = where_.into_iter().map(|w| w.unwrap_or(0)).collect();
    if end > rx_size {
        return Err(Stop::Fail(format!(
            "[RED] the image ({end:#x} bytes) does not fit the code memory ({rx_size:#x})"
        )));
    }
    // Captured code offset → image offset, per session
    let mut spans: HashMap<u64, Vec<(u64, u64, u64)>> = HashMap::new();
    for (k, (_, rl)) in recs.iter().enumerate() {
        for r in rl {
            spans
                .entry(r.session)
                .or_default()
                .push((r.o0.0, r.o0.1, where_[k]));
        }
    }
    let map_rx = |session: u64, off: i128| -> Result<i128, Stop> {
        for &(c, n, i) in spans.get(&session).map(Vec::as_slice).unwrap_or(&[]) {
            let (c, n, i) = (i128::from(c), i128::from(n), i128::from(i));
            if (c <= off && off < c + n) || (n == 0 && off == c) {
                return Ok(i + off - c);
            }
        }
        Err(Stop::Unplaced { session, off })
    };
    let canon = |r: &Capture, v: u64| -> Result<Option<i128>, Stop> {
        let Some((name, off)) = region_of(&r.regs, v) else {
            return Ok(None);
        };
        if name == "jit_rx" {
            return map_rx(r.session, off).map(Some);
        }
        if let Some((o, _, _)) = module(name) {
            return Ok(Some(i128::from(o) + off));
        }
        Err(Stop::Fail(format!(
            "{}: an address into {name} (+{}), which the canonical layout does not hold",
            r.key,
            py_hex(off)
        )))
    };
    let mut img = vec![0u8; end as usize];
    let (mut addresses, mut constants, mut branches_out, mut relocations) =
        (0u64, 0u64, 0u64, 0u64);
    let mut disagree: Vec<String> = Vec::new();
    for (k, (key, rl)) in recs.iter().enumerate() {
        let r = &rl[0];
        let pos0 = where_[k];
        let cap0 = i128::from(r.o0.0);
        let code = &r.code;
        let mut w = words(code);
        let mut inseq = HashSet::new();
        for (p, rd, v) in seqs(code) {
            let t = canon(r, v)?;
            for j in 0..4 {
                inseq.insert(p / 4 + j);
            }
            let Some(t) = t else {
                constants += 1;
                continue;
            };
            w[p / 4..p / 4 + 4].copy_from_slice(&adrp_add(rd, i128::from(pos0) + p as i128, t)?);
            addresses += 1;
        }
        for (i, slot) in w.iter_mut().enumerate() {
            if inseq.contains(&i) {
                continue;
            }
            let Some((kind, tgt)) = branch_target(*slot, cap0 + 4 * i as i128) else {
                continue;
            };
            if kind == Branch::Lit {
                return Err(Stop::Fail(format!(
                    "{key}: a literal / adr form at +{:#x}, which the image does not move",
                    4 * i
                )));
            }
            if cap0 <= tgt && tgt < cap0 + code.len() as i128 {
                continue; // inside the request: moves with it
            }
            let to = map_rx(r.session, tgt)?;
            *slot = set_branch(*slot, kind, to - (i128::from(pos0) + 4 * i as i128))?;
            branches_out += 1;
        }
        let packed = pack(&w);
        img[pos0 as usize..pos0 as usize + packed.len()].copy_from_slice(&packed);
        for r2 in &rl[1..] {
            // the same request from another session must come out the same
            let c2 = &r2.code;
            if c2.len() != code.len() {
                disagree.push(key.clone());
                continue;
            }
            let mut x = words(c2);
            for (p, rd, v) in seqs(c2) {
                if let Some(t) = canon(r2, v)? {
                    x[p / 4..p / 4 + 4].copy_from_slice(&adrp_add(
                        rd,
                        i128::from(pos0) + p as i128,
                        t,
                    )?);
                }
            }
            let c2o = i128::from(r2.o0.0);
            for (i, slot) in x.iter_mut().enumerate() {
                if let Some((kind, tgt)) = branch_target(*slot, c2o + 4 * i as i128)
                    && kind != Branch::Lit
                    && !(c2o <= tgt && tgt < c2o + c2.len() as i128)
                {
                    let to = map_rx(r2.session, tgt)?;
                    *slot = set_branch(*slot, kind, to - (i128::from(pos0) + 4 * i as i128))?;
                }
            }
            if pack(&x) != packed {
                disagree.push(key.clone());
            }
        }
    }
    // Output buffers and their relocations
    let mut red = Vec::new();
    let mut rows: Vec<String> = Vec::new();
    let mut blob: Vec<u8> = Vec::new();
    let q = |b: &[u8], i: usize| -> Option<u64> {
        b.get(i..i + 8)
            .map(|s| u64::from_le_bytes(s.try_into().unwrap()))
    };
    for (k, (key, rl)) in recs.iter().enumerate() {
        let r = &rl[0];
        let out = &r.out;
        let mut rel: Vec<(usize, String, i128)> = Vec::new();
        if rl.len() > 1 {
            let r2 = &rl[1];
            let o2 = &r2.out;
            let mut i = 0;
            while i + 8 <= out.len() {
                let a = q(out, i).unwrap();
                let b = q(o2, i).ok_or_else(|| {
                    Stop::Fail(format!("{key}: the output is shorter in another capture"))
                })?;
                if a != b {
                    let x = region_of(&r.regs, a);
                    let y = region_of(&r2.regs, b);
                    match (x, y) {
                        (Some((n1, off1)), Some((n2, off2)))
                            if n1 == n2 && (n1 == "jit_rx" || off1 == off2) =>
                        {
                            if n1 == "jit_rx" {
                                rel.push((i, n1.to_string(), map_rx(r.session, off1)?));
                            } else {
                                rel.push((i, n1.to_string(), off1));
                            }
                        }
                        _ => {
                            return Err(Stop::Fail(format!(
                                "{key}: output word +{i:#x} differs between captures ({a:#x}, {b:#x}) and is no host address in both"
                            )));
                        }
                    }
                }
                i += 8;
            }
            for (name, g) in &r.regs {
                if let Some(g2) = r2.reg(name)
                    && g.base == g2.base
                    && !name.starts_with("jit_t")
                {
                    red.push(format!("[RED] {key}: {name} was at the same base in both captures; its addresses in the output cannot be told apart"));
                }
            }
        } else {
            let mut i = 0;
            while i + 8 <= out.len() {
                let v = q(out, i).unwrap();
                if v >> 32 != 0 && region_of(&r.regs, v).is_some() {
                    return Err(Stop::Fail(format!(
                        "{key}: output word +{i:#x} ({v:#x}) may be a host address and the request was captured once: capture it again in another run"
                    )));
                }
                i += 8;
            }
        }
        relocations += rel.len() as u64;
        let o = blob.len();
        blob.extend_from_slice(&r.ro);
        blob.extend_from_slice(out);
        let rl_s = if rel.is_empty() {
            "-".to_string()
        } else {
            rel.iter()
                .map(|(i, n, v)| format!("{i:x}={n}+{}", hex_signed(*v)))
                .collect::<Vec<_>>()
                .join(",")
        };
        rows.push(format!(
            "req\t{key}\t{}\t{:#x}\t{:#x}\t{:#x}\t{:#x}\t{}\t{o:#x}\t{:#x}\t{rl_s}",
            r.cmd,
            where_[k],
            r.o0.1,
            r.o1.0,
            r.o1.1,
            r.ret,
            out.len()
        ));
    }
    let sessions: HashSet<u64> = recs
        .iter()
        .flat_map(|(_, rl)| rl)
        .map(|r| r.session)
        .collect();
    let mut by_cmd: Vec<(u32, usize)> = Vec::new();
    for (_, rl) in recs {
        match by_cmd.iter_mut().find(|(c, _)| *c == rl[0].cmd) {
            Some(e) => e.1 += 1,
            None => by_cmd.push((rl[0].cmd, 1)),
        }
    }
    let summary = format!(
        "{} requests from {} captures: {{{}}} by command; image {:.1} MB; {addresses} address sequences made PC-relative, {constants} constants left, {branches_out} branches moved, {relocations} output relocations; {} requests seen in more than one capture, {} of them different after relocation",
        recs.len(),
        sessions.len(),
        by_cmd
            .iter()
            .map(|(c, n)| format!("{c}: {n}"))
            .collect::<Vec<_>>()
            .join(", "),
        end as f64 / 1_048_576.0,
        recs.iter().filter(|(_, rl)| rl.len() > 1).count(),
        disagree.len()
    );
    if !disagree.is_empty() {
        red.push(format!(
            "[RED] requests that differ between captures: {}",
            disagree.join(" ")
        ));
    }
    if let Some(dir) = out_dir {
        let img_size = align(end, PAGE);
        img.resize(img_size as usize, 0);
        let mut tsv = format!(
            "# nn::jit image (dm/tools/jit_capture.py) from {} captures\nlayout\t{rx_size:#x}\t{ro_size:#x}\t{img_size:#x}\n",
            sessions.len()
        );
        for (c, m) in masks {
            let hex: String = m.iter().map(|b| format!("{b:02x}")).collect();
            tsv.push_str(&format!("keydata\t{c}\t{hex}\n"));
        }
        for (c, (e, n, z)) in ocs {
            tsv.push_str(&format!("outcode\t{c}\t{e:#x}\t{n:#x}\t{z:#x}\n"));
        }
        for (name, (off, size, pre)) in &mods {
            tsv.push_str(&format!("mod\t{name}\t{off:#x}\t{size:#x}\t{pre:#x}\n"));
        }
        tsv.push_str(&(rows.join("\n") + "\n"));
        write_image(dir, &img, &blob, &tsv).map_err(Stop::Fail)?;
    }
    Ok(Built {
        summary,
        red,
        disagree,
    })
}

/// The three files, each whole (a temporary beside it renamed over it); `jit.tsv` last: it is what says an image is there.
fn write_image(dir: &Path, img: &[u8], out: &[u8], tsv: &str) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| format!("[RED] {}: {e}", dir.display()))?;
    for (name, data) in [
        ("jit.img", img),
        ("jit.out", out),
        ("jit.tsv", tsv.as_bytes()),
    ] {
        let p = dir.join(name);
        crate::util::write_atomic(&p, data).map_err(|e| format!("[RED] {}: {e}", p.display()))?;
    }
    Ok(())
}

// ---- the build: the game's image into flat/jit/ --------------------------------------------------------------------------------------

/// `Documents/games/<id>/jit/`: the game's image and its captures.
pub fn game_jit_dir(ctx: &Ctx, tid: &str) -> PathBuf {
    ctx.docs.game_dir(tid).join(JIT_DIR)
}

/// The capture runs in `<jit>/capture/`: every folder holding a `.jit` file, in name order.
pub fn capture_runs(jit_dir: &Path) -> Vec<PathBuf> {
    let root = jit_dir.join(CAPTURE_DIR);
    list_names(&root)
        .into_iter()
        .map(|n| root.join(n))
        .filter(|d| is_dir(d) && list_names(d).iter().any(|n| n.ends_with(".jit")))
        .collect()
}

/// What an image was built from, beside it (`jit.from`; never staged): the first line is [`image_source`], the next ones the [RED] lines of that build.
const IMAGE_FROM: &str = "jit.from";

/// The captures (run, name, size, time) and the profile's words an image comes from, as one line.
fn image_source(runs: &[PathBuf], key_data: &[String], out_code: &[String]) -> String {
    let mut h = Sha256::new();
    for d in runs {
        let run = d.file_name().unwrap_or_default().to_string_lossy();
        for n in list_names(d).iter().filter(|n| n.ends_with(".jit")) {
            let p = d.join(n);
            let len = fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
            h.update(format!(
                "{run}/{n}\t{len}\t{}\n",
                crate::util::mtime_secs(&p)
            ));
        }
    }
    h.update(format!("key {key_data:?}\nout {out_code:?}\n"));
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn newest_capture(runs: &[PathBuf]) -> f64 {
    runs.iter()
        .flat_map(|d| list_names(d).into_iter().map(move |n| d.join(n)))
        .filter(|p| p.extension().is_some_and(|e| e == "jit"))
        .map(|p| crate::util::mtime_secs(&p))
        .fold(0.0, f64::max)
}

/// The words of the profile keys `jit_key_data` / `jit_out_code` of the game's table (`game.tsv`: derived, bundle, upstream cache); none without a table.
fn profile_words(ctx: &Ctx, tid: &str) -> (Vec<String>, Vec<String>) {
    let Some(dir) = crate::tsv::game_table_dir(&ctx.docs.profile_derived(), &ctx.bundle, tid)
    else {
        return (Vec::new(), Vec::new());
    };
    let Ok(g) = crate::tsv::Game::load(&dir) else {
        return (Vec::new(), Vec::new());
    };
    let w = |k: &str| {
        g.get_or(k, "")
            .split_whitespace()
            .map(str::to_string)
            .collect()
    };
    (w("jit_key_data"), w("jit_out_code"))
}

/// The image of `<jit>` built from its captures when it has none, or when the captures or the profile's words are not those it was built from (`jit.from`; an image without that
/// file: when a capture is newer than its `jit.tsv`). An image kept as it is repeats the [RED] lines of its build. A build that fails leaves the image there as it was. Then the captures
/// this device made itself go in ([`device::merge_runs`]). Returns what to log.
pub fn refresh_from_captures(
    jit_dir: &Path,
    key_data: &[String],
    out_code: &[String],
) -> Vec<String> {
    let mut log = refresh_from_mac_runs(jit_dir, key_data, out_code);
    log.extend(device::merge_runs(jit_dir, key_data, out_code));
    log
}

fn refresh_from_mac_runs(jit_dir: &Path, key_data: &[String], out_code: &[String]) -> Vec<String> {
    let mut runs = capture_runs(jit_dir);
    runs.retain(|d| !device::is_device_run(d));
    if runs.is_empty() {
        return Vec::new();
    }
    let tsv = jit_dir.join("jit.tsv");
    let from = jit_dir.join(IMAGE_FROM);
    let source = image_source(&runs, key_data, out_code);
    if is_file(&tsv) {
        match read_text(&from) {
            Ok(t) if t.lines().next() == Some(source.as_str()) => {
                return t.lines().skip(1).map(str::to_string).collect();
            }
            Ok(_) => {}
            Err(_) if crate::util::mtime_secs(&tsv) >= newest_capture(&runs) => return Vec::new(),
            Err(_) => {}
        }
    }
    let mut log = vec![format!(
        "nn::jit: building the image of {} from {} capture run(s) (jit_capture.py's build)",
        jit_dir.display(),
        runs.len()
    )];
    let built = key_masks(key_data)
        .and_then(|m| out_codes(out_code).map(|o| (m, o)))
        .and_then(|(m, o)| build(&runs, Some(jit_dir), &m, &o));
    match built {
        Ok(b) => {
            log.push(format!("nn::jit: {}", b.summary));
            let red: Vec<String> = b.red.iter().map(|l| format!("nn::jit: {l}")).collect();
            let mut note = source + "\n";
            for l in &red {
                note.push_str(&l.replace('\n', " "));
                note.push('\n');
            }
            // without it the next build goes by the files' times, as before
            if fs::write(&from, note).is_err() {
                let _ = fs::remove_file(&from);
            }
            log.extend(red);
        }
        Err(e) => log.push(format!(
            "nn::jit: [RED] the captures make no image: {e}{}",
            if is_file(&tsv) {
                " (the image there is kept)"
            } else {
                ""
            }
        )),
    }
    log
}

/// The `layout` row of a `jit.tsv`: (code size, data size, image size).
pub fn tsv_layout(text: &str) -> Option<(u64, u64, u64)> {
    text.lines().find_map(|l| {
        let mut c = l.strip_prefix("layout\t")?.split('\t');
        let mut num = || {
            let s = c.next()?.trim();
            u64::from_str_radix(s.trim_start_matches("0x"), 16).ok()
        };
        Some((num()?, num()?, num()?))
    })
}

/// Why `<dir>` holds no image the engine can serve, `None` when it holds one: the three files, a `layout` row, and a `jit.img` that covers the image size it names (iOS
/// remaps that many bytes of the embedded section).
pub fn image_problem(dir: &Path) -> Option<String> {
    let missing: Vec<&str> = IMAGE_FILES
        .into_iter()
        .filter(|n| !is_file(&dir.join(n)))
        .collect();
    if !missing.is_empty() {
        return Some(format!("{} lacks {}", dir.display(), missing.join(", ")));
    }
    let text = read_text(&dir.join("jit.tsv")).unwrap_or_default();
    let Some((rx, _, img)) = tsv_layout(&text) else {
        return Some(format!("{}/jit.tsv has no layout row", dir.display()));
    };
    let have = fs::metadata(dir.join("jit.img"))
        .map(|m| m.len())
        .unwrap_or(0);
    if have == 0 || align(have, PAGE) < img || img > rx {
        return Some(format!(
            "{}/jit.img is {have:#x} bytes, jit.tsv names an image of {img:#x} in a code memory of {rx:#x}",
            dir.display()
        ));
    }
    None
}

/// Does the rewritten module import nn::jit::CreateJitEnvironment (its dynamic string table names it)? Read in blocks: main can be 160 MB.
pub fn module_uses_jit(patched: &Path) -> bool {
    let Ok(mut f) = fs::File::open(patched) else {
        return false;
    };
    let keep = CREATE_SYMBOL.len() - 1;
    let mut buf = vec![0u8; 4 << 20];
    let mut carry = 0usize;
    loop {
        let n = match f.read(&mut buf[carry..]) {
            Ok(0) | Err(_) => return false,
            Ok(n) => n,
        };
        let data = &buf[..carry + n];
        if data.len() >= CREATE_SYMBOL.len()
            && data
                .windows(CREATE_SYMBOL.len())
                .any(|w| w[0] == CREATE_SYMBOL[0] && w == CREATE_SYMBOL)
        {
            return true;
        }
        let tail = data.len().min(keep);
        let start = data.len() - tail;
        buf.copy_within(start..start + tail, 0);
        carry = tail;
    }
}

/// The program uses nn::jit: its plugin is one of the NROs (`nro.tsv`) and main imports CreateJitEnvironment. The NRO check first: it costs nothing.
pub fn program_uses_jit(flat: &Path) -> bool {
    is_file(&flat.join("nro.tsv")) && module_uses_jit(&flat.join("main.patched.bin"))
}

/// The line for a program that uses nn::jit and has no image: nothing is missing, and what an image would add.
pub fn no_image_message(what: &str, tid: &str) -> String {
    format!(
        "nn::jit: {what} makes code while it runs (main imports nn::jit::CreateJitEnvironment) and has no image of it: on iOS the engine interprets that code. If that takes a noticeable part of a core, the engine captures the code in Documents/games/{tid}/jit/capture/ and the next build makes an image of it"
    )
}

/// Stage the image of program `tid` into `<flat>/jit/` for the assembler (`__TEXT,__dm<tag>_jit`) and the engine (`DM_JIT_SERVE`): built from its captures first when they are
/// newer ([`refresh_from_captures`]), checked ([`image_problem`]), copied. A stale `<flat>/jit/` goes first. Returns the staged folder.
pub fn stage_image(ctx: &Ctx, tid: &str, flat: &Path, what: &str) -> Option<PathBuf> {
    let dst = flat.join(JIT_DIR);
    crate::util::rmtree(&dst);
    let src = game_jit_dir(ctx, tid);
    if is_dir(&src) {
        let (kd, oc) = profile_words(ctx, tid);
        for l in refresh_from_captures(&src, &kd, &oc) {
            ctx.log(&l);
        }
    }
    let has_any = IMAGE_FILES.iter().any(|n| is_file(&src.join(n)));
    if !has_any {
        if program_uses_jit(flat) {
            ctx.log(&no_image_message(what, tid));
        }
        return None;
    }
    if let Some(why) = image_problem(&src) {
        ctx.log(&format!(
            "nn::jit: [RED] {what}: the image is not used: {why}"
        ));
        if program_uses_jit(flat) {
            ctx.log(&no_image_message(what, tid));
        }
        return None;
    }
    let copied = fs::create_dir_all(&dst).and_then(|()| {
        IMAGE_FILES
            .iter()
            .try_for_each(|n| fs::copy(src.join(n), dst.join(n)).map(|_| ()))
    });
    if let Err(e) = copied {
        ctx.log(&format!(
            "nn::jit: [RED] {what}: could not stage the image into {} ({e})",
            dst.display()
        ));
        crate::util::rmtree(&dst);
        return None;
    }
    let text = read_text(&dst.join("jit.tsv")).unwrap_or_default();
    let reqs = text.lines().filter(|l| l.starts_with("req\t")).count();
    let img = tsv_layout(&text).map(|l| l.2).unwrap_or(0);
    ctx.log(&format!(
        "nn::jit: {what}: image of {reqs} request(s), {img:#x} bytes, from {} staged in {} (embedded as __TEXT,__dm<tag>_jit; served with {SERVE_ENV})",
        src.display(),
        dst.display()
    ));
    Some(dst)
}

/// Before a re-assembly (`assemble::reassemble_from_flat`, which takes the rewritten modules as they are): the image of each program whose last runs left code for one, built and staged
/// again. A program whose captures wait is the only one touched. `flat`: the game's; the other programs of a collection are beside it (`flat_multi/p<index>`, `programs.tsv`).
pub fn restage_waiting(ctx: &Ctx, flat: &Path) {
    let extract = flat.parent().unwrap_or(flat);
    let mut programs = Vec::new();
    if let Some(tid) = ctx.title_id() {
        programs.push((tid, flat.to_path_buf(), "the game".to_string()));
    }
    let rows = read_text(&extract.join("programs.tsv")).unwrap_or_default();
    for l in rows.lines().filter(|l| !l.starts_with('#')) {
        let mut c = l.split('\t');
        let Some(n) = c.next().and_then(|n| n.trim().parse::<u16>().ok()) else {
            continue;
        };
        let tid = c.find_map(|f| profile_title(f.strip_prefix("DM_PROFILE=")?));
        if let (1.., Some(tid)) = (n, tid) {
            let dir = extract
                .join("flat_multi")
                .join(crate::assemble::program_tag(n));
            programs.push((tid, dir, format!("program {n}")));
        }
    }
    for (tid, dir, what) in programs {
        if is_dir(&dir) && device::waiting(&game_jit_dir(ctx, &tid)) {
            stage_image(ctx, &tid, &dir, &what);
        }
    }
}

/// The title id of the profile at `…/<title id>/game.tsv`.
fn profile_title(path: &str) -> Option<String> {
    let t = Path::new(path).parent()?.file_name()?.to_str()?;
    (t.len() == 16 && t.bytes().all(|b| b.is_ascii_hexdigit())).then(|| t.to_string())
}

// ---- the boot ------------------------------------------------------------------------------------------------------------------------

/// Is the per-game setting `jit_capture` on (`1`, `on`, `true`, `yes`) in `Documents/games/<id>/settings.tsv`?
pub fn capture_setting(ctx: &Ctx, tid: &str) -> bool {
    let Ok(text) = read_text(&ctx.docs.game_dir(tid).join("settings.tsv")) else {
        return false;
    };
    text.lines()
        .filter_map(|l| l.split_once('\t'))
        .rfind(|(k, _)| k.trim() == CAPTURE_SETTING)
        .is_some_and(|(_, v)| matches!(v.trim(), "1" | "on" | "true" | "yes"))
}

/// A new capture run's folder: `<jit>/capture/run-<UTC time>` (one folder per run: the host skips a request already in its folder, and a run that holds only its later requests
/// is left out of the image).
pub fn new_capture_run(jit_dir: &Path) -> std::io::Result<PathBuf> {
    let stamp = crate::util::utc_iso(crate::util::now_secs()).replace(':', "-");
    let root = jit_dir.join(CAPTURE_DIR);
    let mut p = root.join(format!("run-{stamp}"));
    let mut n = 1;
    while p.exists() {
        n += 1;
        p = root.join(format!("run-{stamp}-{n}"));
    }
    fs::create_dir_all(&p)?;
    Ok(p)
}

/// `prepare_boot`'s nn::jit step for the program that boots: `DM_JIT_SERVE=<flat>/jit` when the build staged an image (a program > 0 has it from its row of `programs.tsv`, boot.rs). On iOS
/// also `DM_JIT_CAPTURE`, the folder for what the image lacks: one for each image ([`device::folder_name`]), used again until a build has taken it in, so nothing is captured twice. On the
/// Mac the setting `jit_capture` sets `DM_JIT_CAPTURE=<a new capture run>` instead of the image (a served image never runs the plugin there, so it would capture nothing). A variable
/// already set (env.txt, a harness) wins. Returns the variable it set for the image or the Mac's capture.
pub fn set_jit_env(ctx: &Ctx) -> Option<(&'static str, String)> {
    let extract_out = ctx
        .cfg
        .get_nonempty("extract_out")
        .map(PathBuf::from)
        .unwrap_or_else(|| ctx.docs.extract());
    let program = ctx
        .env
        .get(crate::boot::DM_PROGRAM_ENV)
        .and_then(|v| v.trim().parse::<u16>().ok())
        .unwrap_or(0);
    let is_set = |k: &str| ctx.env.get(k).is_some_and(|v| !v.is_empty());
    let set = |k: &'static str, v: &Path, why: &str| {
        let v = v.to_string_lossy().into_owned();
        ctx.env.set(k, &v);
        ctx.log(&format!("game env: {k}={v} ({why})"));
        Some((k, v))
    };
    if program > 0 {
        let flat = extract_out
            .join("flat_multi")
            .join(crate::assemble::program_tag(program));
        // staged after its row was written (a re-assembly, `restage_waiting`)
        if !is_set(SERVE_ENV)
            && !is_set(CAPTURE_ENV)
            && is_file(&flat.join(JIT_DIR).join("jit.tsv"))
        {
            set(
                SERVE_ENV,
                &flat.join(JIT_DIR),
                "the program's nn::jit image",
            );
        }
        // its own profile's folder names it; without one of its own it has nothing here
        if let Some(tid) = ctx.env.get("DM_PROFILE").and_then(|p| profile_title(&p))
            && !is_set(CAPTURE_ENV)
        {
            set_device_capture(ctx, &tid, &flat, cfg!(target_os = "ios"));
        }
        return None;
    }
    let flat = extract_out.join("flat");
    let staged = flat.join(JIT_DIR);
    let tid = ctx.title_id();
    if is_set(SERVE_ENV) || is_set(CAPTURE_ENV) {
        return None; // env.txt or a harness chose
    }
    if let Some(tid) = &tid
        && !cfg!(target_os = "ios")
        && capture_setting(ctx, tid)
    {
        match new_capture_run(&game_jit_dir(ctx, tid)) {
            Ok(run) => {
                return set(
                    CAPTURE_ENV,
                    &run,
                    "the setting jit_capture: the plugin runs and every request is captured; the next build makes the image of two runs",
                );
            }
            Err(e) => ctx.log(&format!(
                "nn::jit: [RED] no capture folder in {} ({e})",
                game_jit_dir(ctx, tid).display()
            )),
        }
    }
    let served = is_file(&staged.join("jit.tsv"))
        .then(|| {
            set(
                SERVE_ENV,
                &staged,
                "the nn::jit image the build embedded: the CPU runs what it holds of the game's code",
            )
        })
        .flatten();
    if let Some(tid) = &tid {
        set_device_capture(ctx, tid, &flat, cfg!(target_os = "ios"));
    }
    served
}

/// iOS (`device`): `DM_JIT_CAPTURE` for a program that uses nn::jit, with what the engine keeps there said once in the log when the program has no image.
fn set_device_capture(ctx: &Ctx, tid: &str, flat: &Path, device: bool) {
    if !device || !program_uses_jit(flat) {
        return;
    }
    let image = flat.join(JIT_DIR).join("jit.tsv");
    let tsv = is_file(&image).then(|| read_text(&image).unwrap_or_default());
    if tsv.is_none() {
        ctx.log(&no_image_message("this program", tid));
    }
    let root = game_jit_dir(ctx, tid).join(CAPTURE_DIR);
    let _ = fs::create_dir_all(&root); // the engine makes the folder itself when it has something for it
    let dir = root.join(device::folder_name(tsv.as_deref()));
    ctx.env.set(CAPTURE_ENV, &dir.to_string_lossy());
    ctx.log(&format!("game env: {CAPTURE_ENV}={}", dir.display()));
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) const RX: u64 = 0x10_0000;
    pub(super) const RO: u64 = 0x4000;
    pub(super) const MAIN: u64 = 0x8000;
    pub(super) const BR_X16: u32 = 0xd61f_0200;
    pub(super) const RET: u32 = 0xd65f_03c0;

    pub(super) fn mov64(rd: u32, v: u64) -> Vec<u32> {
        let f = |s: u32| ((v >> s) & 0xffff) as u32;
        vec![
            0xd2e0_0000 | f(48) << 5 | rd,
            0xf2c0_0000 | f(32) << 5 | rd,
            0xf2a0_0000 | f(16) << 5 | rd,
            0xf280_0000 | f(0) << 5 | rd,
        ]
    }

    pub(super) fn b(disp: i64) -> u32 {
        0x1400_0000 | ((disp / 4) as u32) & 0x3ff_ffff
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn record(
        dir: &Path,
        cmd: u32,
        off: u64,
        words: &[u32],
        out: &[u8],
        regs: &[(&str, u64, u64)],
        data: &[u8],
        key: &str,
    ) {
        let code = pack(words);
        let mut d32 = data.to_vec();
        d32.resize(32, 0);
        let mut blob = b"DMJ5".to_vec();
        blob.extend(cmd.to_le_bytes());
        for v in [off, RX - off, 0, data.len() as u64] {
            blob.extend(v.to_le_bytes());
        }
        blob.extend([0u8; 32]);
        blob.extend(&d32);
        blob.extend(&d32);
        blob.extend((out.len() as u64).to_le_bytes());
        blob.extend(0i32.to_le_bytes());
        for v in [off, code.len() as u64, 0, 0] {
            blob.extend(v.to_le_bytes());
        }
        blob.extend((regs.len() as u32).to_le_bytes());
        for (name, base, size) in regs {
            let mut n = name.as_bytes().to_vec();
            n.resize(16, 0);
            blob.extend(n);
            for v in [*base, *size, 0] {
                blob.extend(v.to_le_bytes());
            }
        }
        blob.extend(&code);
        blob.extend(out);
        fs::write(dir.join(format!("{key}.jit")), blob).unwrap();
    }

    pub(super) fn decode_adrp_add(img: &[u8], pos: usize) -> i128 {
        let adrp = u32::from_le_bytes(img[pos..pos + 4].try_into().unwrap());
        let add = u32::from_le_bytes(img[pos + 4..pos + 8].try_into().unwrap());
        assert!(adrp & 0x9f00_0000 == 0x9000_0000 && add & 0xffc0_0000 == 0x9100_0000);
        let mut imm = i128::from((adrp >> 29) & 3 | ((adrp >> 5) & 0x7_ffff) << 2);
        if imm & (1 << 20) != 0 {
            imm -= 1 << 21;
        }
        ((((pos as i128) >> 12) + imm) << 12) + i128::from((add >> 10) & 0xfff)
    }

    pub(super) fn u32_at(img: &[u8], p: usize) -> u32 {
        u32::from_le_bytes(img[p..p + 4].try_into().unwrap())
    }

    pub(super) fn two_u32(a: u32, b: u32) -> Vec<u8> {
        [a.to_le_bytes(), b.to_le_bytes()].concat()
    }

    pub(super) struct Tmp(pub(super) PathBuf);
    impl Tmp {
        pub(super) fn new(name: &str) -> Tmp {
            let p = std::env::temp_dir().join(format!(
                "ibuilder-jit-{name}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = fs::remove_dir_all(&p);
            fs::create_dir_all(&p).unwrap();
            Tmp(p)
        }
        fn session(&self, name: &str, main_base: u64, rx_base: u64, dyn_pc: u32) -> PathBuf {
            session_in(&self.0, name, main_base, rx_base, dyn_pc)
        }
    }

    /// test_jit_capture.py `session`: a run with its boot request at 0 and a request met in play at 0x100.
    pub(super) fn session_in(
        root: &Path,
        name: &str,
        main_base: u64,
        rx_base: u64,
        dyn_pc: u32,
    ) -> PathBuf {
        {
            let d = root.join(name);
            fs::create_dir_all(&d).unwrap();
            let regs = [
                ("main", main_base, MAIN),
                ("jit_rx", rx_base, RX),
                ("jit_ro", 0x70_0000_0000, RO),
                ("jit_tmem", 0x71_0000_0000, 0x4000),
            ];
            let mut boot = mov64(16, main_base + 0x1234);
            boot.extend([BR_X16, RET, RET, RET]);
            let out = [7u64.to_le_bytes(), (rx_base + 0x1c).to_le_bytes()].concat();
            record(&d, 1, 0, &boot, &out, &regs, b"", "boot");
            let mut dynw = mov64(17, rx_base + 0x10);
            dynw.extend([b(-0x100 - 16), b(8), RET, RET]);
            record(
                &d,
                4,
                0x100,
                &dynw,
                &two_u32(3, 0),
                &regs,
                &two_u32(dyn_pc, 1),
                &format!("dyn{dyn_pc:x}"),
            );
            d
        }
    }
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    pub(super) type KeyAndOutMaps = (BTreeMap<u32, [u8; 32]>, BTreeMap<u32, (u64, u64, u64)>);

    pub(super) fn none() -> KeyAndOutMaps {
        (BTreeMap::new(), BTreeMap::new())
    }

    /// test_jit_capture.py `test_image`
    #[test]
    fn image() {
        let t = Tmp::new("image");
        let a = t.session("a", 0x10_0000_0000, 0x20_0000_0000, 0x8000_1000);
        let b_ = t.session("b", 0x10_0400_0000, 0x20_0800_0000, 0x8000_2000);
        let out = t.0.join("img");
        let (m, o) = none();
        let built = build(&[a, b_], Some(&out), &m, &o).unwrap();
        assert!(built.disagree.is_empty(), "{built:?}");
        let img = fs::read(out.join("jit.img")).unwrap();
        let tsv = fs::read_to_string(out.join("jit.tsv")).unwrap();
        let rows: Vec<Vec<&str>> = tsv.lines().map(|l| l.split('\t').collect()).collect();
        let hex = |s: &str| u64::from_str_radix(s.trim_start_matches("0x"), 16).unwrap();
        let main = rows
            .iter()
            .find(|r| r[0] == "mod" && r[1] == "main")
            .unwrap();
        assert_eq!(hex(main[2]), RX); // the module right after the code memory, 16 KB aligned
        let reqs: Vec<&Vec<&str>> = rows.iter().filter(|r| r[0] == "req").collect();
        let boot = reqs.iter().find(|r| r[2] == "1").unwrap();
        assert_eq!(hex(boot[3]), 0); // in both captures at 0: kept
        assert_eq!(decode_adrp_add(&img, 0), i128::from(RX) + 0x1234);
        assert_eq!((u32_at(&img, 8), u32_at(&img, 12)), (NOP, NOP));
        assert_eq!(boot[10], "8=jit_rx+1c"); // the pointer that differs by the code memory's base, as an image offset
        let mut dynp: Vec<u64> = reqs
            .iter()
            .filter(|r| r[2] == "4")
            .map(|r| hex(r[3]))
            .collect();
        dynp.sort();
        // Each was met in one capture only, so both move after the code every capture placed alike (the boot request), each to an offset of its own
        assert!(!dynp.contains(&0x100));
        assert!(dynp[0] >= 32 && dynp[1] >= dynp[0] + 32);
        for p in dynp {
            let p = p as usize;
            assert_eq!(decode_adrp_add(&img, p), 0x10); // the address of the boot code, wherever the request sits
            let w = u32_at(&img, p + 16);
            let disp = ((i64::from(w & 0x3ff_ffff) ^ 0x200_0000) - 0x200_0000) * 4;
            assert_eq!(p as i64 + 16 + disp, 0, "the branch back to the boot code");
            assert_eq!(
                u32_at(&img, p + 20),
                b(8),
                "a branch inside the request is unchanged"
            );
        }
        assert_eq!(img.len() as u64 % PAGE, 0);
        assert!(tsv.starts_with("# nn::jit image (dm/tools/jit_capture.py) from 2 captures\nlayout\t0x100000\t0x4000\t0x4000\n"), "{tsv}");
        assert_eq!(
            tsv_layout(&tsv),
            Some((RX, RO, 0x4000)),
            "the layout row the engine reads"
        );
        assert!(image_problem(&out).is_none());
        assert!(built.summary.starts_with("3 requests from 2 captures: {1: 1, 4: 2} by command; image 0.0 MB; 3 address sequences made PC-relative, 0 constants left, 2 branches moved, 1 output relocations; 1 requests seen in more than one capture, 0 of them different after relocation"), "{}", built.summary);
    }

    /// test_jit_capture.py `test_session_without_its_boot`
    #[test]
    fn session_without_its_boot() {
        let t = Tmp::new("noboot");
        let a = t.session("a", 0x10_0000_0000, 0x20_0000_0000, 0x8000_1000);
        let b_ = t.session("b", 0x10_0400_0000, 0x20_0800_0000, 0x8000_2000);
        let c = t.0.join("c");
        fs::create_dir_all(&c).unwrap();
        let rx = 0x20_1000_0000u64;
        let regs = [
            ("main", 0x10_0800_0000, MAIN),
            ("jit_rx", rx, RX),
            ("jit_ro", 0x70_0000_0000, RO),
            ("jit_tmem", 0x71_0000_0000, 0x4000),
        ];
        let mut w = mov64(17, rx + 0x10);
        w.extend([b(-0x100 - 16), RET]);
        record(
            &c,
            4,
            0x100,
            &w,
            &two_u32(3, 0),
            &regs,
            &two_u32(0x8000_3000, 1),
            "dyn80003000",
        );
        let (whole, part) = (t.0.join("whole"), t.0.join("part"));
        let (m, o) = none();
        build(&[a.clone(), b_.clone()], Some(&whole), &m, &o).unwrap();
        let built = build(&[a, b_, c], Some(&part), &m, &o).unwrap();
        assert!(built.disagree.is_empty());
        assert!(
            built
                .red
                .iter()
                .any(|l| l.contains(&format!("capture session {rx:#x} left out"))),
            "{:?}",
            built.red
        );
        for f in IMAGE_FILES {
            assert_eq!(
                fs::read(part.join(f)).unwrap(),
                fs::read(whole.join(f)).unwrap(),
                "{f}"
            );
        }
    }

    /// test_jit_capture.py `test_output_needs_second_capture`
    #[test]
    fn output_needs_second_capture() {
        let t = Tmp::new("once");
        let a = t.session("a", 0x10_0000_0000, 0x20_0000_0000, 0x8000_1000);
        let (m, o) = none();
        let e = build(&[a], Some(&t.0.join("img")), &m, &o).unwrap_err();
        assert!(e.contains("captured once"), "{e}"); // the boot output's pointer cannot be told from data in one capture
        assert!(!t.0.join("img").exists(), "nothing written");
    }

    /// test_jit_capture.py `test_key_bytes`
    #[test]
    fn key_bytes() {
        let mut raw = Vec::new();
        raw.extend(0x802b_bb5cu32.to_le_bytes());
        raw.extend(1u32.to_le_bytes());
        raw.extend(0x1234u64.to_le_bytes());
        raw.extend(0xd8_ed00u64.to_le_bytes());
        raw.extend(0x4000u32.to_le_bytes());
        raw.extend(1u32.to_le_bytes());
        let r = Capture {
            key: String::new(),
            cmd: 4,
            c0: (0, 0),
            data: [0xff; 32],
            dsize: 32,
            insha: core::array::from_fn(|i| i as u8),
            raw: raw.clone().try_into().unwrap(),
            ret: 0,
            o0: (0, 0),
            o1: (0, 0),
            regs: Vec::new(),
            code: Vec::new(),
            ro: Vec::new(),
            out: Vec::new(),
            session: 0,
        };
        let mut mask = [0u8; 32];
        mask[..8].fill(0xff);
        mask[24..28].fill(0xff);
        let masks = BTreeMap::from([(4u32, mask)]);
        let k = rekey(&r, &masks);
        let mut want_data = Vec::new();
        want_data.extend(0x802b_bb5cu32.to_le_bytes());
        want_data.extend(1u32.to_le_bytes());
        want_data.extend([0u8; 16]);
        want_data.extend(0x4000u32.to_le_bytes());
        want_data.extend(0u32.to_le_bytes());
        let mut h = Sha256::new();
        h.update(4u64.to_le_bytes());
        h.update(32u64.to_le_bytes());
        h.update(&want_data);
        h.update(r.insha);
        let want: String = h.finalize()[..16]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(k, want);
        let mut r2 = r.clone();
        r2.raw[28..].copy_from_slice(&[7, 0, 0, 0]); // other padding: the same request
        assert_eq!(rekey(&r2, &masks), k);
        assert_ne!(rekey(&r, &BTreeMap::new()), k); // without request bytes: the value-masked data
    }

    /// test_jit_capture.py `test_span_mask`: ranges are inclusive, and a span of one byte has no dash
    #[test]
    fn span_masks_and_profile_keys() {
        let mut want = [0u8; 32];
        want[..8].fill(0xff);
        want[24..28].fill(0xff);
        assert_eq!(span_mask("0-7,24-27").unwrap(), want);
        let mut one = [0u8; 32];
        one[30] = 0xff;
        assert_eq!(span_mask("30").unwrap(), one);
        let mut ends = [0u8; 32];
        ends[0] = 0xff;
        ends[31] = 0xff;
        assert_eq!(span_mask("0x1f,0-0").unwrap(), ends);
        assert!(span_mask("32").is_err());
        // Super Mario 64's rows (dm/games/010049900F546001/game.tsv)
        let m = key_masks(&["4:0-7,24-27".to_string()]).unwrap();
        assert_eq!(m.get(&4), Some(&want));
        let o = out_codes(&["4:entries=4,count=0x20004,size=0x20000".to_string()]).unwrap();
        assert_eq!(o.get(&4), Some(&(4, 0x20004, 0x20000)));
        assert!(out_codes(&["4:entries=4".to_string()]).is_err());
        assert!(key_masks(&["4".to_string()]).is_err());
    }

    /// The profile's rows go into jit.tsv as the engine reads them (keydata / outcode), and a capture file of another format is refused.
    #[test]
    fn profile_rows_and_bad_files() {
        let t = Tmp::new("rows");
        let a = t.session("a", 0x10_0000_0000, 0x20_0000_0000, 0x8000_1000);
        let b_ = t.session("b", 0x10_0400_0000, 0x20_0800_0000, 0x8000_2000);
        let out = t.0.join("img");
        let m = key_masks(&["4:0-7".to_string()]).unwrap();
        let o = out_codes(&["4:entries=4,count=0x20004,size=0x20000".to_string()]).unwrap();
        build(&[a.clone(), b_], Some(&out), &m, &o).unwrap();
        let tsv = fs::read_to_string(out.join("jit.tsv")).unwrap();
        assert!(
            tsv.contains(&format!(
                "\nkeydata\t4\tffffffffffffffff{}\n",
                "00".repeat(24)
            )),
            "{tsv}"
        );
        assert!(
            tsv.contains("\noutcode\t4\t0x4\t0x20004\t0x20000\n"),
            "{tsv}"
        );
        fs::write(a.join("bad.jit"), b"DMJ4....").unwrap();
        let e = build(std::slice::from_ref(&a), None, &m, &o).unwrap_err();
        assert!(e.contains("not a capture of this format"), "{e}");
        fs::write(a.join("bad.jit"), b"DMJ5\x01\0\0\0").unwrap();
        assert!(build(&[a], None, &m, &o).unwrap_err().contains("truncated"));
    }

    /// The build's side: captures in Documents/games/<id>/jit/capture/<run>/ make the image there, once (until a capture is newer); a short jit.img is refused; a module that imports
    /// CreateJitEnvironment is found across the reader's blocks.
    #[test]
    fn refresh_checks_and_import() {
        let t = Tmp::new("refresh");
        let jit = t.0.join("jit");
        assert!(refresh_from_captures(&jit, &[], &[]).is_empty());
        let runs = jit.join(CAPTURE_DIR);
        fs::create_dir_all(jit.join("notes")).unwrap(); // a folder outside capture/ is not a run
        fs::create_dir_all(runs.join("empty")).unwrap(); // nor one without captures
        session_in(&runs, "run-1", 0x10_0000_0000, 0x20_0000_0000, 0x8000_1000);
        session_in(&runs, "run-2", 0x10_0400_0000, 0x20_0800_0000, 0x8000_2000);
        assert_eq!(capture_runs(&jit).len(), 2);
        let log = refresh_from_captures(&jit, &[], &[]);
        assert!(
            log.iter().any(|l| l.contains("3 requests from 2 captures")),
            "{log:?}"
        );
        assert!(image_problem(&jit).is_none());
        // another profile word: built again, once
        let key = ["4:0-7".to_string()];
        let rebuilt = |k: &[String]| {
            refresh_from_captures(&jit, k, &[])
                .iter()
                .any(|l| l.contains("building the image"))
        };
        assert!(!rebuilt(&[]), "up to date");
        assert!(rebuilt(&key));
        assert!(!rebuilt(&key));
        assert!(rebuilt(&[]));
        fs::rename(runs.join("run-2"), t.0.join("run-2")).unwrap();
        // one run alone makes no image: the one there stays, and is still that of the two runs once the other is back
        let alone = refresh_from_captures(&jit, &[], &[]);
        assert!(
            alone.iter().any(|l| l.contains("make no image")),
            "{alone:?}"
        );
        assert!(image_problem(&jit).is_none());
        fs::rename(t.0.join("run-2"), runs.join("run-2")).unwrap();
        assert!(!rebuilt(&[]));
        session_in(&runs, "run-3", 0x10_0800_0000, 0x20_1000_0000, 0x8000_3000);
        assert!(rebuilt(&[]));
        assert!(!rebuilt(&[]));
        // the warnings of the build that made the image come back with it
        let mut from = fs::read_to_string(jit.join(IMAGE_FROM)).unwrap();
        from.push_str("nn::jit: [RED] x\n");
        fs::write(jit.join(IMAGE_FROM), from).unwrap();
        let kept = refresh_from_captures(&jit, &[], &[]);
        assert_eq!(kept.last().unwrap(), "nn::jit: [RED] x");
        fs::write(jit.join("jit.img"), [0u8; 16]).unwrap();
        fs::write(jit.join("jit.tsv"), "layout\t0x100000\t0x4000\t0x8000\n").unwrap();
        assert!(
            image_problem(&jit)
                .unwrap()
                .contains("jit.img is 0x10 bytes")
        );
        fs::remove_file(jit.join("jit.out")).unwrap();
        assert!(image_problem(&jit).unwrap().contains("lacks jit.out"));

        let main = t.0.join("main.patched.bin");
        let mut bytes = vec![0x41u8; (4 << 20) - 10];
        bytes.extend_from_slice(CREATE_SYMBOL);
        bytes.extend_from_slice(&[0; 64]);
        fs::write(&main, &bytes).unwrap();
        assert!(module_uses_jit(&main));
        assert!(!program_uses_jit(&t.0), "no nro.tsv: no plugin");
        fs::write(t.0.join("nro.tsv"), "# name\n").unwrap();
        assert!(program_uses_jit(&t.0));
        fs::write(&main, vec![0x41u8; 1000]).unwrap();
        assert!(!module_uses_jit(&main));
    }

    /// A program of a collection that uses nn::jit: on the device its captures go to its own game's folder, one for each image; its image is staged again when captures wait, and found at the
    /// boot though its row of programs.tsv has none.
    #[test]
    fn a_program_on_the_device() {
        let t = Tmp::new("program");
        let (docs, bundle) = (t.0.join("Documents"), t.0.join("App.app"));
        let env = std::sync::Arc::new(crate::env::MapEnv::new());
        let ctx = Ctx::builder(&docs).bundle(&bundle).env(env.clone()).build();
        let flat = docs.join("extract/flat");
        let p1 = docs.join("extract/flat_multi/p1");
        fs::create_dir_all(&flat).unwrap();
        fs::create_dir_all(&p1).unwrap();
        fs::write(p1.join("nro.tsv"), "# name\n").unwrap();
        fs::write(p1.join("main.patched.bin"), CREATE_SYMBOL).unwrap();
        let prof = "/app/dm/games/010049900F546001/game.tsv";
        fs::write(
            docs.join("extract/programs.tsv"),
            format!("# program\n0\texe=/h\n1\texe=/h\tDM_PROFILE={prof}\n"),
        )
        .unwrap();
        let caps = game_jit_dir(&ctx, "010049900F546001").join(CAPTURE_DIR);
        ctx.env.set(crate::boot::DM_PROGRAM_ENV, "1");
        ctx.env.set("DM_PROFILE", prof);
        set_device_capture(&ctx, "010049900F546001", &p1, false);
        assert!(
            ctx.env.get(CAPTURE_ENV).is_none(),
            "the Mac host captures only when asked to"
        );
        set_device_capture(&ctx, "010049900F546001", &p1, true);
        let first = caps.join("play-new").to_string_lossy().into_owned();
        assert_eq!(ctx.env.get(CAPTURE_ENV), Some(first));
        set_device_capture(&ctx, "0100000000000000", &flat, true); // no plugin: nothing changes
        assert!(!game_jit_dir(&ctx, "0100000000000000").exists());

        restage_waiting(&ctx, &flat);
        assert!(!p1.join(JIT_DIR).exists(), "nothing waits");
        device::tests::whole_run(&caps, "play-new", 0x10_0000_0000, 0x20_0000_0000, 0x100);
        restage_waiting(&ctx, &flat);
        assert!(image_problem(&p1.join(JIT_DIR)).is_none());
        assert!(!flat.join(JIT_DIR).exists());
        ctx.env.set(CAPTURE_ENV, "");
        assert_eq!(set_jit_env(&ctx), None);
        let served = p1.join(JIT_DIR).to_string_lossy().into_owned();
        assert_eq!(ctx.env.get(SERVE_ENV), Some(served));
        set_device_capture(&ctx, "010049900F546001", &p1, true);
        let next = ctx.env.get(CAPTURE_ENV).unwrap();
        assert!(
            next.contains("/capture/play-") && !next.ends_with("play-new"),
            "{next}"
        );
        assert_eq!(profile_title("/x/profile.tsv"), None);
    }
}
