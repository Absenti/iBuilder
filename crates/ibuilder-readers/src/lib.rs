//! `ibuilder-readers`: format readers that are data.
//!
//! The shader split (`ibuilder-shadersplit`) opens a container by its layout: one reader per format, written in Rust, shipped in the app. iOS does not let an app load code it was not
//! signed with, so a reader that comes later cannot be code: it is a text in a small typed language, compiled here to a tree and interpreted over the file. It finds members
//! and shaders; it translates nothing. docs/OTA-READERS.md is the language's page.
//!
//! * [`Reader::parse`] compiles and checks a reader's text: names, types and arities are resolved there.
//! * [`Reader::matches`] says whether a file is one of its own, [`Reader::may_read`] whether a kind of file a split noted could be.
//! * [`Reader::run`] interprets it. What it finds goes to the [`Host`], which also has the app's decoders: this crate decodes nothing and knows no shader.
//!
//! No `unsafe`, no file, no network, no process. The budgets are [`Limits`].

#![forbid(unsafe_code)]

mod lex;
mod parse;
mod tree;
mod vm;

pub use lex::SyntaxError;
pub use parse::{LEVEL, MAX_TEXT};
pub use tree::{Codec, Size};

use tree::{Program, Test};

/// The revision of the interpreter. Bump it when the same reader may find something else in the same file: it is part of every reader's digest, so the games read by one are read again.
pub const INTERPRETER: u32 = 1;

/// A file a reader may look at
pub trait Input {
    fn len(&self) -> u64;
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// like `pread`: fills what it can of `buf` from `off`, and says how much
    fn read_at(&self, off: u64, buf: &mut [u8]) -> Result<usize, String>;
}

impl Input for &[u8] {
    fn len(&self) -> u64 {
        <[u8]>::len(self) as u64
    }
    fn read_at(&self, off: u64, buf: &mut [u8]) -> Result<usize, String> {
        let a = usize::try_from(off)
            .unwrap_or(usize::MAX)
            .min(<[u8]>::len(self));
        let n = buf.len().min(<[u8]>::len(self) - a);
        buf[..n].copy_from_slice(&self[a..a + n]);
        Ok(n)
    }
}

/// What a decode gave
#[derive(Clone, Debug, Default)]
pub struct Unpacked {
    pub data: Vec<u8>,
    /// bytes of input the stream took
    pub used: usize,
}

/// What a member gave
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Scanned {
    pub shaders: u64,
    /// the work of the readers run on it in turn
    pub work: u64,
    /// the bytes their decodes gave
    pub unpacked: u64,
    /// the members, shaders and lines of log they gave, and the shaders found without them
    pub found: u64,
    /// one of them refused it: said to the reader that asked (`try` catches it) once what they spent is counted as its own
    pub refused: Option<String>,
}

/// What a reader can ask of the app, and where what it finds goes
pub trait Host {
    /// `codec` over `data`. It must not give more than `n` bytes, nor hold much more while it works; `how` says what that size is.
    fn unpack(
        &mut self,
        codec: Codec,
        data: &[u8],
        n: usize,
        how: Size,
    ) -> Result<Unpacked, String>;
    /// AES decryption with a key of 16 or 32 bytes: CBC when there is an initialisation vector, ECB otherwise
    fn aes(&mut self, data: &[u8], key: &[u8], iv: Option<&Vec<u8>>) -> Result<Vec<u8>, String>;
    /// The stage of a control section and its code area: 1 vertex, 2 pixel, 3 geometry, 4 hull, 5 domain, 6 compute, 7 task, 8 mesh, 9 ray tracing; 0 when they are not one shader
    fn stage(&mut self, ctl: &[u8], code: &[u8]) -> u8;
    /// One shader. `pair`: the shaders of the same name are the stages of one program.
    fn shader(&mut self, name: &str, pair: bool, ctl: &[u8], code: &[u8]) -> Result<(), String>;
    /// One member, to be read by the app's own readers. `left`: what a reader run on it in turn may spend.
    fn scan(&mut self, name: &str, data: &[u8], left: &Limits) -> Result<Scanned, Why>;
    fn log(&mut self, line: &str);
    /// has the build been stopped?
    fn stop(&self) -> bool {
        false
    }
}

/// What one run may spend
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Limits {
    /// steps: about one per node of the tree walked, and one per 16 to 256 bytes handled natively
    pub work: u64,
    /// bytes held at once
    pub memory: u64,
    /// bytes of one buffer
    pub buffer: u64,
    /// bytes all the decodes give together
    pub unpacked: u64,
    /// members, shaders and lines of log
    pub found: u64,
    /// nesting of the statements, the expressions and the calls in progress
    pub depth: u32,
}

impl Limits {
    /// For a file of `len` bytes. The work grows with the file, because a reader may decode it a byte at a time; a reader that loops for nothing on a small file ends within a second or so.
    pub fn for_file(len: u64) -> Limits {
        Limits {
            work: (100 << 20) + len.saturating_mul(200).min(20 << 30),
            memory: 384 << 20,
            buffer: 256 << 20,
            unpacked: (256u64 << 20).max(len.saturating_mul(32)).min(64 << 30),
            found: 2_000_000,
            depth: 256,
        }
    }
}

/// Why a run ended before its end
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Why {
    /// the reader refuses the file, or read outside it: what `try` catches
    Reader(String),
    /// a budget is spent
    Budget(&'static str),
    /// the build was stopped
    Stopped,
    /// `stop` (true) or `skip` (false) inside a function: seen by [`Reader::run`] only
    #[doc(hidden)]
    End(bool),
}

/// An error and the line of the reader it came from
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunError {
    pub line: u32,
    pub why: Why,
    /// what the run had spent by then
    pub work: u64,
    pub unpacked: u64,
    pub found: u64,
}

impl std::fmt::Display for RunError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let m = match &self.why {
            Why::Reader(m) => m.as_str(),
            Why::Budget(m) => m,
            Why::Stopped => "stopped",
            Why::End(_) => "ended",
        };
        write!(f, "line {}: {m}", self.line)
    }
}
impl std::error::Error for RunError {}

/// A run that ended well
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Done {
    /// false: the reader said `skip`, the file is not one of its own
    pub mine: bool,
    /// members, shaders and lines of log given
    pub found: u64,
    pub work: u64,
    /// bytes the decodes gave
    pub unpacked: u64,
}

/// A compiled reader
#[derive(Clone, Debug)]
pub struct Reader {
    prog: Program,
    digest: String,
    text: String,
}

impl Reader {
    pub fn parse(text: &str) -> Result<Reader, SyntaxError> {
        use sha2::{Digest, Sha256};
        let (prog, canon) = parse::compile(text)?;
        let mut h = Sha256::new();
        h.update(format!("ibreader {INTERPRETER}\n"));
        h.update(canon);
        let digest = h.finalize()[..6]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        Ok(Reader {
            prog,
            digest,
            text: text.to_string(),
        })
    }

    pub fn name(&self) -> &str {
        &self.prog.name
    }
    pub fn revision(&self) -> u32 {
        self.prog.revision
    }
    pub fn title(&self) -> &str {
        &self.prog.title
    }
    pub fn text(&self) -> &str {
        &self.text
    }
    /// 12 hexadecimal digits of what the reader does: its text without comments or blanks, and the interpreter's revision. A library keeps it: another one means « read the game again ».
    pub fn digest(&self) -> &str {
        &self.digest
    }
    /// `name@digest`: the reader in a library's record
    pub fn id(&self) -> String {
        format!("{}@{}", self.prog.name, self.digest)
    }
    /// Can its last loop be shared between several runs ([`Reader::run`]'s `part`)?
    pub fn parallel(&self) -> bool {
        self.prog.parallel
    }
    /// Can it give members, which other readers may read in turn?
    pub fn scans(&self) -> bool {
        self.prog.scans
    }

    /// The path of each file the reader wants beside `rel`, in the same folder
    pub fn beside(&self, rel: &str) -> Vec<String> {
        let (dir, base) = match rel.rfind('/') {
            Some(i) => rel.split_at(i + 1),
            None => ("", rel),
        };
        let stem = match base.rfind('.') {
            Some(i) if i > 0 => &base[..i],
            _ => base,
        };
        self.prog
            .beside
            .iter()
            .map(|b| {
                if b.file.starts_with('.') {
                    format!("{dir}{stem}{}", b.file)
                } else {
                    format!("{dir}{}", b.file)
                }
            })
            .collect()
    }

    /// Is this file one the reader opens, by its name and its first (or last) bytes? A file that cannot be read is not.
    pub fn matches(&self, rel: &str, file: &dyn Input) -> bool {
        let base = rel.rsplit('/').next().unwrap_or(rel).to_ascii_lowercase();
        let len = file.len();
        let magic = |at: i64, m: &[u8]| {
            let n = m.len() as u64;
            let off = if at >= 0 {
                at as u64
            } else {
                match len.checked_sub(at.unsigned_abs()) {
                    Some(o) => o,
                    None => return false,
                }
            };
            if off.checked_add(n).is_none_or(|e| e > len) {
                return false;
            }
            let mut b = vec![0u8; m.len()];
            let mut got = 0;
            while got < b.len() {
                match file.read_at(off + got as u64, &mut b[got..]) {
                    Ok(k) if k > 0 => got += k,
                    _ => return false,
                }
            }
            b == m
        };
        self.prog.matches.iter().any(|all| {
            // the name first: it costs no read
            all.iter().all(|t| match t {
                Test::Ext(e) => base.ends_with(e.as_str()),
                Test::Name(n) => base == *n,
                Test::MinSize(n) => len >= *n,
                Test::Magic(..) => true,
            }) && all.iter().all(|t| match t {
                Test::Magic(at, m) => magic(*at, m),
                _ => true,
            })
        })
    }

    /// Could a file of this kind be one of the reader's? `ext`: its extension with the dot, lower case, or nothing. `magic`: its first bytes in hexadecimal (at most four), `*` when they
    /// are not known. A « yes » is only a « maybe »: [`Reader::matches`] decides on the file.
    pub fn may_read(&self, ext: &str, magic: &str) -> bool {
        self.prog.matches.iter().any(|all| {
            all.iter().all(|t| match t {
                Test::Ext(e) => !ext.is_empty() && e.ends_with(ext),
                Test::Name(n) => ext == n.rfind('.').filter(|&i| i > 0).map_or("", |i| &n[i..]),
                Test::MinSize(_) => true,
                Test::Magic(0, m) if magic != "*" => {
                    let hex: String = m.iter().take(4).map(|b| format!("{b:02x}")).collect();
                    // a file shorter than four bytes keeps what it has: too few for a longer magic
                    magic.starts_with(&hex)
                }
                Test::Magic(..) => true,
            })
        })
    }

    /// Runs the reader on a file (`files[0]`) and the ones it wants beside it, in [`Reader::beside`]'s order. `part`: this run's share of the reader's `parallel` loop, `(0, 1)` for all of it.
    pub fn run(
        &self,
        files: &[&dyn Input],
        host: &mut dyn Host,
        limits: &Limits,
        part: (u32, u32),
    ) -> Result<Done, RunError> {
        if files.len() != 1 + self.prog.beside.len() {
            return Err(RunError {
                line: 0,
                why: Why::Reader("a file beside this one is missing".into()),
                work: 0,
                unpacked: 0,
                found: 0,
            });
        }
        // the interpreter counts in i64
        if files.iter().any(|f| f.len() > i64::MAX as u64) {
            return Err(RunError {
                line: 0,
                why: Why::Reader("a file too big to address".into()),
                work: 0,
                unpacked: 0,
                found: 0,
            });
        }
        vm::Vm::new(&self.prog, files, host, limits, part).run()
    }
}
