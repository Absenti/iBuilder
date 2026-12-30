//! The compiled form of a reader: a tree whose nodes are typed by construction (an [`Int`] cannot give bytes), so the interpreter has no type to check and nothing to verify.

use crate::lex::Fmt;

/// an integer in a file: its size, its order, its sign
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Width {
    pub bytes: u8,
    pub big: bool,
    pub signed: bool,
}

/// The decoders of the app a reader may call. The interpreter only names them: the caller ([`crate::Host`]) has them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Codec {
    /// raw deflate
    Deflate,
    Zlib,
    Gzip,
    Zstd,
    /// one LZ4 block, without a frame
    Lz4,
    /// LZ4 frames
    Lz4Frame,
    /// raw LZMA1 after its five property bytes
    Lzma,
    Xz,
    /// LZO1X
    Lzo,
    Oodle,
    /// one LZ5 2.0 block
    Lz5,
    Brotli,
    /// one raw Snappy block
    Snappy,
    Yaz0,
    Lz2k,
    /// Okumura's LZSS: 8 flags a byte, a window of 4 KB full of spaces
    Lzss,
}

impl Codec {
    pub const ALL: [(&'static str, Codec); 16] = [
        ("deflate", Codec::Deflate),
        ("zlib", Codec::Zlib),
        ("gzip", Codec::Gzip),
        ("zstd", Codec::Zstd),
        ("lz4", Codec::Lz4),
        ("lz4frame", Codec::Lz4Frame),
        ("lzma", Codec::Lzma),
        ("xz", Codec::Xz),
        ("lzo", Codec::Lzo),
        ("oodle", Codec::Oodle),
        ("lz5", Codec::Lz5),
        ("brotli", Codec::Brotli),
        ("snappy", Codec::Snappy),
        ("yaz0", Codec::Yaz0),
        ("lz2k", Codec::Lz2k),
        ("lzss", Codec::Lzss),
    ];
    pub fn name(self) -> &'static str {
        Codec::ALL
            .iter()
            .find(|(_, c)| *c == self)
            .map_or("?", |(n, _)| n)
    }
}

/// What the size given to a decoder is
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Size {
    /// `unpack`: the size of the whole output
    Exact,
    /// `unpack_max`: the most a whole stream may give
    AtMost,
    /// `unpack_head`: only these first bytes are wanted, or fewer when there are no more; the rest of the stream is not looked at
    Head,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Op {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Shl,
    Shr,
    And,
    Or,
    Xor,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Min,
    Max,
    /// `align(v, n)`: v rounded up to a multiple of n
    Align,
}

pub(crate) type BInt = Box<Int>;
pub(crate) type BBytes = Box<Bytes>;

#[derive(Clone, Debug)]
pub(crate) enum Int {
    Const(i64),
    Var(u16),
    Op(Op, BInt, BInt),
    /// a variable and a constant: half of what a loop computes
    OpVar(Op, u16, i64),
    Neg(BInt),
    Not(BInt),
    /// `&&` and `||` do not look at the second side when the first decides
    AndThen(BInt, BInt),
    OrElse(BInt, BInt),
    Len(BBytes),
    LenBuf(u16),
    /// an integer at an offset of bytes in a variable (nearly every read), of any bytes, of a buffer being written
    ReadVar(Width, u16, BInt),
    Read(Width, BBytes, BInt),
    ReadBuf(Width, u16, BInt),
    Same(BBytes, BBytes),
    Starts(BBytes, BBytes),
    Ends(BBytes, BBytes),
    /// `find(d, needle, from)`: the offset, or -1
    Find(BBytes, BBytes, Option<BInt>),
    /// `has(d, off, n)`
    Has(BBytes, BInt, BInt),
    /// `stage(ctl, code)`
    Stage(BBytes, BBytes),
    /// `number(b)`: decimal digits, or -1
    Number(BBytes),
    Crc32(BBytes),
    Fnv1a(BBytes),
    /// `used()`: the bytes of input the last `unpack` took
    Used,
    Call(u16, Vec<Arg>),
}

#[derive(Clone, Debug)]
pub(crate) enum End {
    /// `d[a..]`
    Open,
    /// `d[a..b]`
    At(BInt),
    /// `d[a..+n]`
    Len(BInt),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Crypt {
    Xor,
    AesEcb,
    AesCbc,
}

#[derive(Clone, Debug)]
pub(crate) enum Bytes {
    Const(u32),
    /// the file (0), or one beside it: any function sees them
    File(u16),
    Var(u16),
    Slice(BBytes, BInt, End),
    /// `clip(d, off, n)`: what there is of these n bytes
    Clip(BBytes, BInt, BInt),
    /// `load(d)`: in memory at once
    Load(BBytes),
    /// `zstr(d, off)`: up to the NUL, which must be there
    Zstr(BBytes, BInt),
    Lower(BBytes),
    Text(Vec<Part>),
    /// `unpack(codecs, d, n)` and its two forms ([`Size`])
    Unpack {
        codecs: Vec<Codec>,
        from: BBytes,
        size: BInt,
        how: Size,
    },
    /// data, key, initialisation vector
    Crypt(Crypt, BBytes, BBytes, Option<BBytes>),
    /// `done(o)`: the buffer's bytes; the buffer is empty after it
    Done(u16),
    Call(u16, Vec<Arg>),
}

#[derive(Clone, Debug)]
pub(crate) enum Part {
    Lit(Vec<u8>),
    Int(Int, Fmt),
    Bytes(Bytes, Fmt),
}

#[derive(Clone, Debug)]
pub(crate) enum Arg {
    Int(Int),
    Bytes(Bytes),
}

#[derive(Clone, Debug)]
pub(crate) struct Stmt {
    pub line: u32,
    /// what it costs besides the blocks in it: its nodes
    pub cost: u32,
    pub kind: Do,
}

pub(crate) type Block = Vec<Stmt>;

#[derive(Clone, Debug)]
pub(crate) enum Do {
    Int(u16, Int),
    Bytes(u16, Bytes),
    /// `let o = buf(max)`
    Buf(u16, Int),
    If(Int, Block, Block),
    While(Int, Block),
    For {
        var: u16,
        from: Int,
        to: Int,
        body: Block,
        parallel: bool,
    },
    Break,
    Continue,
    /// the reader is finished
    Stop,
    /// the file is not one of this reader's
    Skip,
    Need(Int, Option<Bytes>),
    Fail(Bytes),
    Log(Bytes),
    Try(Block, Block),
    Return(Option<Arg>),
    Call(u16, Vec<Arg>),
    /// `scan d as name [required]`
    Scan(Bytes, Bytes, bool),
    /// `shader ctl, code as name [pair]`
    Shader {
        ctl: Bytes,
        code: Bytes,
        name: Bytes,
        pair: bool,
    },
    Push(u16, Int),
    PutInt(u16, Width, Int),
    /// `o[i] = v`
    Set(u16, Int, Int),
    Append(u16, Bytes),
    Fill(u16, Int, Int),
    /// `copy(o, distance, n)`: n bytes from `distance` back, one at a time as an LZ does
    Copy(u16, Int, Int),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Ty {
    Int,
    Bytes,
}

#[derive(Clone, Debug)]
pub(crate) struct Func {
    pub params: Vec<Ty>,
    pub body: Block,
    /// how many variables of each kind a call needs: numbers, bytes, buffers
    pub slots: [u16; 3],
    /// the deepest nesting of its statements and expressions: what a call takes of the depth limit
    pub depth: u32,
    pub emits: bool,
}

/// One test of a file, before the reader runs
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Test {
    /// these bytes at this offset (negative: from the end)
    Magic(i64, Vec<u8>),
    /// the end of the name, lower case
    Ext(String),
    /// the whole file name, lower case
    Name(String),
    MinSize(u64),
}

/// `beside dat ".dat"`: a file of the same folder, by its extension (after the file's own stem) or its whole name
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Beside {
    pub file: String,
}

#[derive(Clone, Debug)]
pub(crate) struct Program {
    pub name: String,
    pub revision: u32,
    pub title: String,
    /// any of these, each all of its tests
    pub matches: Vec<Vec<Test>>,
    pub beside: Vec<Beside>,
    pub consts: Vec<std::sync::Arc<[u8]>>,
    pub funcs: Vec<Func>,
    /// the reader's own statements, as a function without parameters
    pub main: Func,
    pub parallel: bool,
    /// is there a `scan` in it?
    pub scans: bool,
}
