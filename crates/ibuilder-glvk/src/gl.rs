//! `gl_shaders.py`: an OpenGL game's GLSL shaders -> MSL + the GL layer's table (`gl/gl_shaders.tsv`, ABI 5), byte-identical to the Python's.
//!
//! The host's GL layer (`dm/gfx/gl/hle_gl.m`) finds a shader again by `sha256(the GLSL source up to its first NUL)[:16]` and its stage; the Metal function is
//! `gl_<key>_v` / `gl_<key>_f`. Per shader: the GLSL is preprocessed under its own version (`glslangValidator -E`), promoted when it is GLSL ES 1.00 or legacy desktop GLSL, fixed up for what
//! NVIDIA's compiler takes and glslang does not, compiled to SPIR-V (`-V -R --aml --amb -q`: relaxed Vulkan rules gather the loose uniforms into
//! `gl_DefaultUniformBlock`; the `-q` reflection names the active uniforms), its bound variables renamed in the SPIR-V, translated by SPIRV-Cross (one Tier 1 argument
//! buffer per stage), and its varyings renamed by name. The table row lists the vertex inputs, uniform members, argument IDs, named blocks and their members, samplers
//! and fragment outputs, and says whether the function takes the clip-distance mask (`c:1`) or the depth-output constant (`d:1`).
//!
//! Sources, in every input path: MVGL archives (`<material>_vp.shad` / `_fp.shad`), `.vert` / `.frag` files, `.glsl` files that define `main`, libGDX `.vs` + `.fs`
//! pairs, the GLSL ES pairs of a GameMaker `game.win` (its `SHDR` records), and, for a file root that is an NSO, every `#version` string of its read-only segment that defines `main`.
//!
//! Not ported: the Mac capture host's `--capture-shader` mode, and the Metal compile (the MSL text is the output, [`Layer::msl`]).
//!
//! Python semantics this port does not reproduce: Python's Unicode `\w` (it counts `²³¹¼½¾` and other numeric characters as word characters, Rust marks and
//! connector punctuation) and `\b`; `\s` is Python's (with `\x1c`-`\x1f`). The sources are latin1 text; GLSL is ASCII in practice. Two variables whose bindings are
//! renamed iterate in ascending id order (the Python iterates a `set` of ints). glslang's stdout is decoded lossily where the Python raises on invalid UTF-8.

use crate::mvgl::Archive;
use crate::tools::{Tool, run};
use crate::walk::{self, Root};
use crate::{Api, Fatal, Layer, LayerTools, py, red, spv};
use ibuilder_shadersplit::source::Source;
use rayon::prelude::*;
use regex::Regex;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

/// The table's first line: the host refuses a table of another ABI
pub const TABLE_ABI: &str = "# GL shader ABI 5";
/// The longest sampler array the host binds (gl_shaders.py: `0 < n <= 96`)
const MAX_SAMPLER_ARRAY: u64 = 96;
const VEC_TYPES: [&str; 22] = [
    "float", "vec2", "vec3", "vec4", "int", "ivec2", "ivec3", "ivec4", "uint", "uvec2", "uvec3",
    "uvec4", "bool", "mat2", "mat3", "mat4", "mat2x3", "mat2x4", "mat3x2", "mat3x4", "mat4x2",
    "mat4x3",
];
const COMMENT: &str = "# GL shaders (dm/gfx/tools/gl_shaders.py): key = sha256(GLSL source)[:16], Metal function gl_<key>_v / gl_<key>_f; a: vertex inputs, u: default uniform block members (offset:type:count:stride), r: argument buffer (slot:count), b: the block (id:size), n: named blocks (name=id:size), m: their members (name=block id:offset:type:count:array stride:matrix stride:row major), t: combined samplers (texture-id:sampler-id:type), o: fragment outputs, d: optional fragment depth";
/// `METAL_CLASH`: SPIRV-Cross keeps a shader's own function name; these make a call ambiguous with a Metal function or sampling option type
const METAL_CLASH: [&str; 7] = [
    "select",
    "bias",
    "level",
    "gradient2d",
    "gradient3d",
    "gradientcube",
    "min_lod_clamp",
];
/// `NEWER_BUILTINS`: built-ins of GLSL 1.30 to 1.40 a GLSL 1.10 to 1.30 shader may define itself (30XX: `trunc`), which clash once it is promoted to 4.50
const NEWER_BUILTINS: [&str; 15] = [
    "trunc",
    "round",
    "roundEven",
    "isnan",
    "isinf",
    "sinh",
    "cosh",
    "tanh",
    "asinh",
    "acosh",
    "atanh",
    "determinant",
    "inverse",
    "floatBitsToInt",
    "intBitsToFloat",
];

/// Python's `\s` in a `str` pattern
macro_rules! s {
    () => {
        r"[\s\x1C-\x1F]"
    };
}

fn rx(p: &str) -> Regex {
    Regex::new(p).unwrap_or_else(|e| panic!("{p}: {e}"))
}

fn brx(p: &str) -> regex::bytes::Regex {
    regex::bytes::Regex::new(p).unwrap_or_else(|e| panic!("{p}: {e}"))
}

macro_rules! lazy {
    ($name:ident, $p:expr) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| rx($p));
    };
}

static GL_ENTRY: LazyLock<regex::bytes::Regex> = LazyLock::new(|| brx(r"(?-u)\bvoid\s+main\s*\("));
static GL_COMMENTS: LazyLock<regex::bytes::Regex> =
    LazyLock::new(|| brx(r"(?s-u)/\*.*?\*/|//[^\r\n]*"));
static GL_MAIN_DEF: LazyLock<regex::bytes::Regex> =
    LazyLock::new(|| brx(r"(?-u)\bvoid\s+main\s*\(\s*(?:void\s*)?\)\s*\{"));
static CONTROL: LazyLock<regex::bytes::Regex> =
    LazyLock::new(|| brx(r"(?-u)[\x00-\x08\x0e-\x1f\x7f]"));

lazy!(
    BUILTIN_DECL,
    concat!(
        r"(?m)^[ \t]*(?:invariant",
        s!(),
        r"+)?(?:in|out)",
        s!(),
        r"+(?:highp",
        s!(),
        r"+|mediump",
        s!(),
        r"+|lowp",
        s!(),
        r"+)?(?:vec4|float)",
        s!(),
        r"+gl_(?:Position|FragCoord|FragDepth|PointSize)",
        s!(),
        r"*;"
    )
);
lazy!(
    OFFSET_CALL,
    concat!(
        r"\b(textureOffset|textureLodOffset|textureGradOffset|texelFetchOffset|textureProjOffset|textureProjLodOffset|textureProjGradOffset)",
        s!(),
        r"*\("
    )
);
lazy!(
    CONST_DECL,
    concat!(
        r"\bconst",
        s!(),
        r"+(?:(?:highp|mediump|lowp)",
        s!(),
        r"+)?\w+",
        s!(),
        r"+([^;{}]+);"
    )
);
lazy!(
    NON_CONST_DECL,
    concat!(
        r"\b(?:(?:highp|mediump|lowp)",
        s!(),
        r"+)?(?:[iu]?vec[234]|int|uint|float|bool)",
        s!(),
        r"+([^;{}()]+)"
    )
);
lazy!(
    CONST_ITEM,
    concat!(r"(?s)^", s!(), r"*([A-Za-z_]\w*)", s!(), r"*=(.+)$")
);
lazy!(VECN, r"\b[iu]?vec[234]\b");
lazy!(IDENT, r"\b[A-Za-z_]\w*");
lazy!(WORD, r"\b\w+\b");
lazy!(
    PRECISION,
    concat!(
        r"\bprecision",
        s!(),
        r"+(?:lowp|mediump|highp)",
        s!(),
        r"+\w+",
        s!(),
        r"*;"
    )
);
lazy!(
    RECT_PRECISION,
    concat!(
        r"\bprecision",
        s!(),
        r"+(?:lowp|mediump|highp)",
        s!(),
        r"+sampler2DRect",
        s!(),
        r"*;"
    )
);
lazy!(RECT, r"\bsampler2DRect\b");
lazy!(QUALIFIER, r"\b(?:lowp|mediump|highp)\b[ \t]*");
lazy!(ATTRIBUTE, r"\battribute\b");
lazy!(VARYING, r"\bvarying\b");
// gl_shaders.py translate: the version line, and what follows its number
lazy!(
    VERSION,
    r"(?m)^[ \t]*#[ \t]*version[ \t]+(\d+)([^\r\n]*)\r?\n?"
);
lazy!(VERSION_LINE, r"\A#version[^\r\n]*\r?\n?");
lazy!(VERSION_EOL, r"\A(#version[^\r\n]*\r?\n)");
lazy!(ES_VERSION, r"\A#version[ \t]+\d+[ \t]+es\b");
lazy!(
    ANY_VERSION,
    concat!(
        r"(?m)^",
        s!(),
        r"*#",
        s!(),
        r"*version",
        s!(),
        r"+(\d+)([^\r\n]*)"
    )
);
lazy!(ES_PROFILE, r"\A[ \t]+es\b");
lazy!(FRAG_COLOR, r"\bgl_FragColor\b");
lazy!(MIX_CALL, concat!(r"\bmix(", s!(), r"*\()"));
// a floating literal with a replicated component, `0.0.rrrr` (the Python's lookbehind is checked in `es_float_literal_swizzles`)
lazy!(
    FLOAT_LITERAL_SWIZZLE,
    concat!(
        r"((?:\d+\.\d*|\.\d+)(?:[eE][+-]?\d+)?|\d+[eE][+-]?\d+)",
        s!(),
        r"*\.",
        s!(),
        r"*(x{1,4}|r{1,4}|s{1,4})\b"
    )
);
lazy!(
    OLD_SHADOW,
    concat!(
        r"\b(shadow2D|shadow2DProj|shadow2DLod|shadow2DProjLod)",
        s!(),
        r"*\("
    )
);
lazy!(
    BLOCK_LAYOUT,
    concat!(
        r"(?:\blayout",
        s!(),
        r"*\(([^;{}]*?)\)",
        s!(),
        r"*uniform\b|\buniform",
        s!(),
        r"+layout",
        s!(),
        r"*\(([^;{}]*?)\))",
        s!(),
        r"+(\w+)",
        s!(),
        r"*\{"
    )
);
lazy!(HAS_BINDING, concat!(r"\bbinding", s!(), r"*="));
lazy!(INDEX, r"\[\d+\]");
lazy!(
    CLIP_DISTANCE,
    concat!(
        r"\bfloat (\w+)(?:",
        s!(),
        r"*\[",
        s!(),
        r"*(\d+)",
        s!(),
        r"*\])?",
        s!(),
        r"*\[\[clip_distance\]\](?:",
        s!(),
        r"*\[",
        s!(),
        r"*(\d+)",
        s!(),
        r"*\])?;"
    )
);
lazy!(RETURN, r"(?m)^([ \t]*)return (\w+);");
lazy!(DEPTH_OUTPUT, r"\[\[depth\((any|greater|less)\)\]\]");
lazy!(NO_PROFILE, r"^[ \t]*(?:$|//|/\*)");
lazy!(ES300, r"\A#version[ \t]+300[ \t]+es\b");
lazy!(
    SAMPLER_DECL,
    concat!(
        r"(?:\blayout",
        s!(),
        r"*\(([^)]*)\)",
        s!(),
        r"*uniform\b|\buniform",
        s!(),
        r"+layout",
        s!(),
        r"*\(([^)]*)\))",
        s!(),
        r"+(?:(?:lowp|mediump|highp)",
        s!(),
        r"+)?[iu]?sampler\w+",
        s!(),
        r"+([^;]+);"
    )
);
lazy!(
    BINDING,
    concat!(
        r"\bbinding",
        s!(),
        r"*=",
        s!(),
        r"*(0[xX][0-9a-fA-F]+|\d+)\b"
    )
);
lazy!(DECL_NAME, concat!(r"^", s!(), r"*([A-Za-z_]\w*)"));
lazy!(
    BOOL_UNIFORM,
    concat!(
        r"\buniform",
        s!(),
        r"+(?:(?:lowp|mediump|highp)",
        s!(),
        r"+)?bool",
        s!(),
        r"+(\w+)",
        s!(),
        r"*;"
    )
);
lazy!(
    USER_LOCN,
    concat!(r"(\b(\w+)", s!(), r"+\[\[)user\(locn\d+\)")
);
lazy!(PRECISE, r"\bfast::(min|max|clamp)\(");
lazy!(ARG_ID, concat!(r"\b(\w+)", s!(), r"+\[\[id\((\d+)\)\]\]"));
lazy!(
    DEFAULT_BLOCK,
    r"(?m)^gl_DefaultUniformBlock: [^\n]*\bindex (\d+),"
);
lazy!(
    UNIFORM_ROW,
    r"(?m)^([^\s\x1C-\x1F]+): [^\n]*\bindex (-?\d+),"
);
lazy!(
    UNIFORM_TYPE,
    r"(?m)^([^\s\x1C-\x1F]+): [^\n]*\btype ([0-9a-f]+),"
);

static OLD_TEX: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
    [
        ("texture(?:2D|Cube)Lod(?:EXT)?", "textureLod("),
        ("texture3DLod", "textureLod("),
        ("texture2DProj", "textureProj("),
        ("texture3DProj", "textureProj("),
        ("texture2D", "texture("),
        ("texture3D", "texture("),
        ("textureCube", "texture("),
    ]
    .into_iter()
    .map(|(a, b)| (rx(&format!(r"\b{a}{}*\(", s!())), b))
    .collect()
});

fn fatal(msg: impl std::fmt::Display) -> Fatal {
    Fatal(msg.to_string())
}

/// `text_of(b)`: the bytes up to the first NUL
pub fn text_of(b: &[u8]) -> &[u8] {
    match b.iter().position(|&c| c == 0) {
        Some(z) => &b[..z],
        None => b,
    }
}

fn hex16(b: &[u8]) -> String {
    Sha256::digest(b)
        .iter()
        .take(8)
        .map(|x| format!("{x:02x}"))
        .collect()
}

/// `s[:n]` on characters
fn chars(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// `str.split()`
fn split_ws(s: &str) -> Vec<&str> {
    s.split(py::isspace).filter(|w| !w.is_empty()).collect()
}

// ---- sources ------------------------------------------------------------------------------------------------------------------------------

/// `nso_strings(path)`: the `#version <digit>` strings of the module's read-only segment that start the segment or follow a NUL and define `main`
pub fn nso_strings(data: &[u8], path: &str) -> Result<Vec<Vec<u8>>, Fatal> {
    let m = ibuilder_nso::load(data, path).map_err(|e| Fatal(format!("[RED] {}", e.0)))?;
    let (mo, sz) = m.segments[1];
    let img = m
        .image
        .get(mo as usize..mo as usize + sz as usize)
        .unwrap_or(&[]);
    let mut out = Vec::new();
    let pat = b"#version ";
    let mut p = 0usize;
    while p + pat.len() < img.len() {
        if (p == 0 || img[p - 1] == 0)
            && img[p..].starts_with(pat)
            && img[p + pat.len()].is_ascii_digit()
        {
            let end = (p + 0x10000).min(img.len());
            let t = text_of(&img[p..end]);
            if GL_ENTRY.is_match(t) {
                out.push(t.to_vec());
            }
            p += pat.len() + 1;
        } else {
            p += 1;
        }
    }
    Ok(out)
}

/// `is_standalone_glsl(source)`: text GLSL that defines `main()` (not a snippet, not binary)
pub fn is_standalone_glsl(source: &[u8]) -> bool {
    !source.is_empty()
        && !CONTROL.is_match(source)
        && GL_MAIN_DEF.is_match(&GL_COMMENTS.replace_all(source, &b" "[..]))
}

/// `os.path.splitext(name)[1]`
fn splitext(name: &str) -> &str {
    let stem = name.trim_start_matches('.');
    match stem.rfind('.') {
        Some(i) => &stem[i..],
        None => "",
    }
}

fn pair_stage(name: &str) -> Option<&'static str> {
    match splitext(name).to_lowercase().as_str() {
        ".vs" => Some("vert"),
        ".fs" => Some("frag"),
        _ => None,
    }
}

fn io_err(what: &str, e: std::io::Error) -> Fatal {
    Fatal(format!("[RED] {what}: {e}"))
}

/// `paired_sources(folder, names)`: the standalone vertex and fragment sources of one folder, when it holds both
fn paired_sources(files: &[walk::File]) -> Result<HashMap<String, (Vec<u8>, &'static str)>, Fatal> {
    let cand: Vec<(&walk::File, &'static str)> = files
        .iter()
        .filter_map(|f| pair_stage(&f.name).map(|s| (f, s)))
        .collect();
    let kinds: HashSet<&str> = cand.iter().map(|c| c.1).collect();
    if kinds.len() != 2 {
        return Ok(HashMap::new());
    }
    let mut found = HashMap::new();
    for (f, st) in cand {
        let b = f.read().map_err(|e| io_err(&f.rel, e))?;
        let src = text_of(&b);
        if is_standalone_glsl(src) {
            found.insert(f.name.clone(), (src.to_vec(), st));
        }
    }
    let kinds: HashSet<&str> = found.values().map(|v| v.1).collect();
    Ok(if kinds.len() == 2 {
        found
    } else {
        HashMap::new()
    })
}

/// The GLSL text a GameMaker string holds at `offset`: its length is the word before it, and its first NUL ends it exactly (`None`: not such a string)
fn gamemaker_text(s: &dyn Source, offset: u64, end: u64) -> std::io::Result<Option<Vec<u8>>> {
    if !(12..end).contains(&offset) {
        return Ok(None);
    }
    let Some(len) = word_at(s, offset - 4)? else {
        return Ok(None);
    };
    let stop = offset + len as u64;
    if stop >= end {
        return Ok(None);
    }
    // in pieces: a damaged length must not read the whole data file at once
    let mut out = Vec::new();
    while offset + (out.len() as u64) <= stop {
        let at = offset + out.len() as u64;
        let b = s.read(at, (stop + 1 - at).min(0x10000) as usize)?;
        if b.is_empty() {
            return Ok(None);
        }
        let z = b.iter().position(|&c| c == 0);
        out.extend_from_slice(&b[..z.unwrap_or(b.len())]);
        if z.is_some() {
            return Ok((offset + out.len() as u64 == stop).then_some(out));
        }
    }
    Ok(None)
}

fn word_at(s: &dyn Source, at: u64) -> std::io::Result<Option<u32>> {
    Ok(s.read(at, 4)?
        .first_chunk::<4>()
        .map(|b| u32::from_le_bytes(*b)))
}

/// `gamemaker_sources(path)`: the GLSL ES pair GameMaker's Switch runner compiles for each custom shader of a `game.win`: `(source, stage, record index)`. Nothing
/// for a data file of another platform (no `[LLVM-Switch]` in the `options.ini` beside it) or a damaged one.
pub fn gamemaker_sources(
    s: &dyn Source,
    options: Option<&[u8]>,
) -> std::io::Result<Vec<(Vec<u8>, &'static str, u64)>> {
    let mut out = Vec::new();
    let tag = b"[LLVM-Switch]";
    if !options.is_some_and(|o| o.windows(tag.len()).any(|w| w == tag)) {
        return Ok(out);
    }
    let head = s.read(0, 16)?;
    if head.len() < 16 || head[..4] != *b"FORM" || head[8..12] != *b"GEN8" {
        return Ok(out);
    }
    let end = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as u64 + 8;
    if end < 16 || end > s.len() {
        return Ok(out);
    }
    let mut pos = 8u64;
    let (start, stop) = loop {
        if pos + 8 > end {
            return Ok(out);
        }
        let h = s.read(pos, 8)?;
        if h.len() < 8 {
            return Ok(out);
        }
        let start = pos + 8;
        let stop = start + u32::from_le_bytes([h[4], h[5], h[6], h[7]]) as u64;
        if stop > end {
            return Ok(out);
        }
        if h[..4] == *b"SHDR" {
            break (start, stop);
        }
        pos = stop;
    };
    if stop - start < 4 {
        return Ok(out);
    }
    let Some(count) = word_at(s, start)? else {
        return Ok(out);
    };
    let table_end = start + 4 + 4 * count as u64;
    if table_end > stop {
        return Ok(out);
    }
    for i in 0..count as u64 {
        let Some(record) = word_at(s, start + 4 + 4 * i)?.map(u64::from) else {
            break;
        };
        if record < table_end || record + 16 > stop {
            continue;
        }
        for (field, stage) in [(8, "vert"), (12, "frag")] {
            let Some(offset) = word_at(s, record + field)? else {
                continue;
            };
            if let Some(text) = gamemaker_text(s, offset as u64, end)?
                && is_standalone_glsl(&text)
            {
                out.push((text, stage, i));
            }
        }
    }
    Ok(out)
}

/// One shader source: its bytes, the stage its name says (`None`: try both), where it came from
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub src: Vec<u8>,
    pub stage: Option<&'static str>,
    pub at: String,
}

/// `sources(roots)`
pub fn sources(roots: &[PathBuf]) -> Result<Vec<Item>, Fatal> {
    let mut out = Vec::new();
    for r in roots {
        match walk::root(r)? {
            Root::Missing => {}
            Root::File(p) => {
                let d = std::fs::read(&p).map_err(|e| io_err(&p.display().to_string(), e))?;
                if d.get(..4) == Some(b"NSO0") {
                    let base = p
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    for (k, s) in nso_strings(&d, &p.display().to_string())?
                        .into_iter()
                        .enumerate()
                    {
                        out.push(Item {
                            src: s,
                            stage: None,
                            at: format!("{base}#{k}"),
                        });
                    }
                }
            }
            Root::Tree(dirs) => {
                for d in &dirs {
                    let paired = paired_sources(&d.files)?;
                    for f in &d.files {
                        let low = f.name.to_lowercase();
                        if low.ends_with(".mvgl") {
                            let src = f.loc.open().map_err(|e| io_err(&f.rel, e))?;
                            let a = match Archive::open(Box::new(src), &f.rel) {
                                Ok(a) => a,
                                Err(e) if e.value => continue, // the sound archives are CRI AFS2 under the same extension
                                Err(e) => return Err(Fatal(format!("[RED] {}", e.msg))),
                            };
                            for nm in a.files.keys() {
                                if !nm.ends_with(".shad") {
                                    continue;
                                }
                                let st = if nm.ends_with("_vp.shad") {
                                    Some("vert")
                                } else if nm.ends_with("_fp.shad") {
                                    Some("frag")
                                } else {
                                    None
                                };
                                let b = a
                                    .read(nm)
                                    .map_err(|e| Fatal(format!("[RED] {}: {}", f.rel, e.msg)))?;
                                out.push(Item {
                                    src: text_of(&b).to_vec(),
                                    stage: st,
                                    at: format!("/{}:{nm}", f.rel),
                                });
                            }
                        } else if low == "game.win" {
                            let options = match d.files.iter().find(|o| o.name == "options.ini") {
                                Some(o) => Some(o.head(4096).map_err(|e| io_err(&o.rel, e))?),
                                None => None,
                            };
                            let src = f.loc.open().map_err(|e| io_err(&f.rel, e))?;
                            for (src, st, i) in gamemaker_sources(&src, options.as_deref())
                                .map_err(|e| io_err(&f.rel, e))?
                            {
                                out.push(Item {
                                    src,
                                    stage: Some(st),
                                    at: format!("/{}:SHDR#{i}", f.rel),
                                });
                            }
                        } else if low.ends_with(".vert")
                            || low.ends_with(".frag")
                            || low.ends_with(".glsl")
                        {
                            let b = f.read().map_err(|e| io_err(&f.rel, e))?;
                            let src = text_of(&b);
                            let ext = low.rsplit_once('.').map(|x| x.1).unwrap_or("");
                            if ext == "glsl" && !is_standalone_glsl(src) {
                                continue;
                            }
                            out.push(Item {
                                src: src.to_vec(),
                                stage: match ext {
                                    "vert" => Some("vert"),
                                    "frag" => Some("frag"),
                                    _ => None,
                                },
                                at: format!("/{}", f.rel),
                            });
                        } else if let Some((src, st)) = paired.get(&f.name) {
                            out.push(Item {
                                src: src.clone(),
                                stage: Some(st),
                                at: format!("/{}", f.rel),
                            });
                        }
                    }
                }
            }
        }
    }
    Ok(out)
}

// ---- the source rewrites -------------------------------------------------------------------------------------------------------------------

fn sub(re: &Regex, t: &str, rep: &str) -> String {
    re.replace_all(t, regex::NoExpand(rep)).into_owned()
}

/// `call_args(t, i)`: the arguments of the call whose `(` is at byte `i`, and the index after its `)`; `None` is the Python's `ValueError('unbalanced parentheses')`
pub fn call_args(t: &str, i: usize) -> Option<(Vec<&str>, usize)> {
    let b = t.as_bytes();
    let (mut depth, mut args, mut start) = (0i64, Vec::new(), i + 1);
    for k in i..b.len() {
        match b[k] {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    args.push(&t[start..k]);
                    return Some((args, k + 1));
                }
            }
            b',' if depth == 1 => {
                args.push(&t[start..k]);
                start = k + 1;
            }
            _ => {}
        }
    }
    None
}

fn skip_space(t: &str) -> &str {
    t.trim_start_matches(py::isspace)
}

/// `own_name(t, decl, name, new, out)`
fn own_name(t: &str, decl: &Regex, name: &str, new: &str, out: &str) -> String {
    if !decl.is_match(t) {
        return t.to_string();
    }
    let t = sub(decl, t, out);
    sub(&rx(&format!(r"\b{}\b", regex::escape(name))), &t, new)
}

/// `add_glsl_declaration(t, declaration)`: `declaration` on lines of its own after the version line and the directives that follow it
fn add_glsl_declaration(t: &str, declaration: &str) -> String {
    let mut lines = py::splitlines_keepends(t);
    let mut at = 0;
    while at < lines.len() {
        let l = py::lstrip(lines[at]);
        if !l.is_empty()
            && !["#version", "#extension", "#line", "#pragma"]
                .iter()
                .any(|p| l.starts_with(p))
        {
            break;
        }
        at += 1;
    }
    let declaration = format!("{declaration}\n");
    lines.insert(at, &declaration);
    lines.concat()
}

/// `decl` as lines after the first line of `t` and the blank, `#extension` and `#line` lines under it (`legacy_desktop_io`, `strip_legacy_precision`, ...)
fn insert_after_header(t: &str, decl: &[&str]) -> String {
    let lines = py::splitlines(t);
    let mut at = 1;
    while at < lines.len() {
        let l = py::lstrip(lines[at]);
        if !l.is_empty() && !l.starts_with("#extension") && !l.starts_with("#line") {
            break;
        }
        at += 1;
    }
    let at = at.min(lines.len());
    let mut s = [&lines[..at], decl, &lines[at..]].concat().join("\n");
    if t.ends_with('\n') {
        s.push('\n');
    }
    s
}

/// `lower_shadow_tex(t)`: GLSL 1.10 / 1.20's `shadow2D*` calls (they return `vec4(r, r, r, 1.0)`) as `texture*` calls
pub fn lower_shadow_tex(t: &str) -> Result<String, Fatal> {
    let mut t = t.to_string();
    while let Some(c) = OLD_SHADOW.captures(&t) {
        let m = c.get(0).unwrap();
        let new = match &c[1] {
            "shadow2D" => "texture",
            "shadow2DProj" => "textureProj",
            "shadow2DLod" => "textureLod",
            _ => "textureProjLod",
        };
        let (args, end) = call_args(&t, m.end() - 1).ok_or_else(unbalanced)?;
        t = format!(
            "{}vec4(vec3({new}({})), 1.0){}",
            &t[..m.start()],
            args.join(", "),
            &t[end..]
        );
    }
    Ok(t)
}

fn unbalanced() -> Fatal {
    fatal("ValueError: unbalanced parentheses")
}

/// `es_float_literal_swizzles(t)`: NVIDIA takes a replicated floating literal in GLSL ES (`0.0.rrrr`)
pub fn es_float_literal_swizzles(t: &str) -> String {
    let mut out = String::with_capacity(t.len());
    let (mut i, mut from) = (0usize, 0usize);
    while let Some(c) = FLOAT_LITERAL_SWIZZLE.captures_at(t, from) {
        let m = c.get(0).unwrap();
        // the Python's `(?<![\w.])`: not in the middle of a number or a name
        if t[..m.start()]
            .chars()
            .next_back()
            .is_some_and(|p| p == '.' || p == '_' || p.is_alphanumeric())
        {
            from = m.start() + 1;
            continue;
        }
        out.push_str(&t[i..m.start()]);
        match c[2].len() {
            1 => out.push_str(&format!("({})", &c[1])),
            n => out.push_str(&format!("vec{n}({})", &c[1])),
        }
        i = m.end();
        from = i;
    }
    out.push_str(&t[i..]);
    out
}

/// `empty_declarations(t)`: no empty declaration (`;`) at file scope: after a function body's `}`, doubled (`;;`), or alone after a directive
pub fn empty_declarations(t: &str) -> String {
    let mut out = String::with_capacity(t.len());
    let (mut depth, mut body, mut decl_start) = (0i64, false, true);
    let (mut last, mut line_start) = (' ', true);
    let (mut i, mut k) = (0usize, 0usize);
    while let Some(c) = t[k..].chars().next() {
        if line_start && c == '#' {
            k = t[k..].find('\n').map_or(t.len(), |n| k + n + 1);
            continue;
        }
        if depth == 0 {
            match c {
                ';' if decl_start => {
                    out.push_str(&t[i..k]);
                    k += 1;
                    i = k;
                    continue;
                }
                ';' => (decl_start, last, line_start) = (true, ';', false),
                '{' => {
                    body = last == ')';
                    (depth, decl_start, last, line_start) = (1, false, '{', false);
                }
                '\n' => line_start = true,
                ' ' | '\t' | '\r' => {}
                c if py::isspace(c) => line_start = false,
                c => (decl_start, last, line_start) = (false, c, false),
            }
        } else {
            if c == '{' {
                depth += 1;
            } else if c == '}' {
                depth -= 1;
                if depth == 0 {
                    (decl_start, last) = (body, '}');
                }
            }
            line_start = match c {
                '\n' => true,
                ' ' | '\t' | '\r' => line_start,
                _ => false,
            };
        }
        k += c.len_utf8();
    }
    out.push_str(&t[i..]);
    out
}

/// `rename_user_functions(t, names)`: the shader's own functions among `names` (declarations, definitions and calls) renamed to free `dm_` names
pub fn rename_user_functions(t: &str, names: &[&str]) -> String {
    let mut t = t.to_string();
    let mut used: Option<HashSet<String>> = None;
    for name in names {
        if !t.contains(name) {
            continue;
        }
        let decl = rx(&format!(
            r"(?m)^[ \t]*((?:(?:highp|mediump|lowp){s}+)?[A-Za-z_]\w*){s}+{name}{s}*\([^;{{}}]*\){s}*[{{;]",
            s = s!()
        ));
        // the Python's negative lookahead: `return bias(x);` is a call, not a declaration
        let mut at = 0;
        let declared = loop {
            let Some(c) = decl.captures_at(&t, at) else {
                break false;
            };
            if ![
                "return", "else", "case", "do", "if", "for", "while", "switch",
            ]
            .contains(&&c[1])
            {
                break true;
            }
            at = c.get(0).unwrap().start() + 1;
        };
        if !declared {
            continue;
        }
        let used = used
            .get_or_insert_with(|| WORD.find_iter(&t).map(|m| m.as_str().to_string()).collect());
        let mut new = format!("dm_{name}");
        let mut i = 0;
        while used.contains(&new) {
            i += 1;
            new = format!("dm_{name}_{i}");
        }
        used.insert(new.clone());
        let mut out = String::with_capacity(t.len());
        let mut from = 0;
        for m in rx(&format!(r"\b{name}\b")).find_iter(&t) {
            if !t[..m.start()].ends_with('.') && skip_space(&t[m.end()..]).starts_with('(') {
                out.push_str(&t[from..m.start()]);
                out.push_str(&new);
                from = m.end();
            }
        }
        out.push_str(&t[from..]);
        t = out;
    }
    t
}

/// `rename_identifier(t, name, base, renamed, keep_calls)`: the identifier renamed to a free name (a call to it kept with `keep_calls`)
pub fn rename_identifier(
    t: &str,
    name: &str,
    base: &str,
    renamed: &mut HashMap<String, String>,
    keep_calls: bool,
) -> String {
    let re = rx(&format!(r"\b{}\b", regex::escape(name)));
    let hits: Vec<(usize, usize)> = re
        .find_iter(t)
        .filter(|m| !keep_calls || !skip_space(&t[m.end()..]).starts_with('('))
        .map(|m| (m.start(), m.end()))
        .collect();
    if hits.is_empty() {
        return t.to_string();
    }
    let used: HashSet<&str> = WORD.find_iter(t).map(|m| m.as_str()).collect();
    let mut new = base.to_string();
    let mut i = 0;
    while used.contains(new.as_str()) {
        i += 1;
        new = format!("{base}_{i}");
    }
    renamed.insert(new.clone(), name.to_string());
    let mut out = String::with_capacity(t.len());
    let mut at = 0;
    for (a, b) in hits {
        out.push_str(&t[at..a]);
        out.push_str(&new);
        at = b;
    }
    out.push_str(&t[at..]);
    out
}

/// `fixups(t, stage, renamed, desktop_legacy)`: on the preprocessed text, what NVIDIA's compiler takes and glslang does not. `Err` is the Python's uncaught `ValueError`.
pub fn fixups(
    t: &str,
    stage: &str,
    renamed: &mut HashMap<String, String>,
    desktop_legacy: bool,
) -> Result<String, Fatal> {
    static FRONT: LazyLock<Regex> = LazyLock::new(|| {
        rx(concat!(
            r"(?m)^[ \t]*out",
            s!(),
            r"+vec4",
            s!(),
            r"+gl_FrontColor",
            s!(),
            r"*;"
        ))
    });
    static COLOR: LazyLock<Regex> = LazyLock::new(|| {
        rx(concat!(
            r"(?m)^[ \t]*in",
            s!(),
            r"+vec4",
            s!(),
            r"+gl_Color",
            s!(),
            r"*;"
        ))
    });
    static FRAG: LazyLock<Regex> = LazyLock::new(|| {
        rx(concat!(
            r"(?m)^[ \t]*out",
            s!(),
            r"+vec4",
            s!(),
            r"+gl_FragColor",
            s!(),
            r"*;"
        ))
    });
    let mut t = lower_shadow_tex(&empty_declarations(t))?;
    for (a, b) in OLD_TEX.iter() {
        t = sub(a, &t, b);
    }
    t = rename_user_functions(&t, &METAL_CLASH);
    if desktop_legacy {
        t = rename_user_functions(&t, &NEWER_BUILTINS);
    }
    t = sub(&BUILTIN_DECL, &t, "");
    t = rename_identifier(&t, "sampler", "dm_sampler", renamed, false);
    if stage == "vert" {
        t = own_name(
            &t,
            &FRONT,
            "gl_FrontColor",
            "dm_Color",
            "out vec4 dm_Color;",
        );
    } else {
        t = own_name(&t, &COLOR, "gl_Color", "dm_Color", "in vec4 dm_Color;");
        t = own_name(
            &t,
            &FRAG,
            "gl_FragColor",
            "dm_FragColor",
            "out vec4 dm_FragColor;",
        );
    }
    if ES_VERSION.is_match(&t) {
        // NVIDIA accepts a default precision for the desktop rectangle sampler in ES; glslang reserves the type. The default goes only when nothing can use it.
        if t.contains("sampler2DRect") {
            let stripped = sub(&RECT_PRECISION, &t, "");
            if !RECT.is_match(&stripped) {
                t = stripped;
            }
        }
        // Nintendo's GL driver also accepts the legacy output in ES 3 shaders that never declare it
        if stage == "frag" && FRAG_COLOR.is_match(&t) {
            t = rename_identifier(&t, "gl_FragColor", "dm_FragColor", renamed, false);
            let output = renamed
                .iter()
                .find(|(_, v)| *v == "gl_FragColor")
                .map(|(k, _)| k.as_str())
                .unwrap_or("dm_FragColor");
            t = add_glsl_declaration(
                &t,
                &format!("layout(location = 0) out mediump vec4 {output};"),
            );
        }
        t = es_float_literal_swizzles(&t);
    }
    variable_offsets(&t, stage)
}

/// `split_top(s)`: `s` at its commas outside parentheses and brackets
fn split_top(s: &str) -> Vec<&str> {
    let (mut depth, mut out, mut start) = (0usize, Vec::new(), 0usize);
    for (k, c) in s.bytes().enumerate() {
        match c {
            b'(' | b'[' => depth += 1,
            b')' | b']' => depth = depth.saturating_sub(1),
            b',' if depth == 0 => {
                out.push(&s[start..k]);
                start = k + 1;
            }
            _ => {}
        }
    }
    out.push(&s[start..]);
    out
}

/// `const_offset(o, consts)`: whether a texel offset is a constant expression: no name in it but a vector constructor or a compile-time constant
fn const_offset(o: &str, consts: &HashSet<&str>) -> bool {
    IDENT
        .find_iter(&VECN.replace_all(o, ""))
        .all(|m| consts.contains(m.as_str()))
}

/// `const_names(decls)`: the names declared `const` with constant initializers, and nowhere declared otherwise
fn const_names(decls: &str) -> HashSet<&str> {
    let mut candidates: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let (mut rest, mut pos) = (String::new(), 0);
    for c in CONST_DECL.captures_iter(decls) {
        let items: Option<Vec<(&str, &str)>> = split_top(c.get(1).unwrap().as_str())
            .into_iter()
            .map(|item| {
                let d = CONST_ITEM.captures(item)?;
                Some((d.get(1)?.as_str(), d.get(2)?.as_str()))
            })
            .collect();
        if let Some(items) = items {
            let m = c.get(0).unwrap();
            rest.push_str(&decls[pos..m.start()]);
            pos = m.end();
            for (name, init) in items {
                candidates.entry(name).or_default().push(init);
            }
        }
    }
    rest.push_str(&decls[pos..]);
    if candidates.is_empty() {
        return HashSet::new();
    }
    let mut shadowed: HashSet<String> = HashSet::new();
    for c in NON_CONST_DECL.captures_iter(&rest) {
        for item in split_top(c.get(1).unwrap().as_str()) {
            if let Some(d) = DECL_NAME.captures(item) {
                shadowed.insert(d[1].to_string());
            }
        }
    }
    let mut consts: HashSet<&str> = HashSet::new();
    loop {
        let before = consts.len();
        for (name, inits) in &candidates {
            if !consts.contains(name)
                && !shadowed.contains(*name)
                && inits.iter().all(|e| const_offset(e, &consts))
            {
                consts.insert(name);
            }
        }
        if consts.len() == before {
            return consts;
        }
    }
}

/// One sampler type of `offset_helpers`: the GLSL types of its calls' arguments, and the coordinate moved by the offset `o` (`{sz}`: the size of the level read)
struct OffsetSpec {
    sampler: String,
    ret: &'static str,
    p: &'static str,
    off: &'static str,
    grad: &'static str,
    /// `texelFetchOffset`: the coordinate's type and the moved coordinate; `None` for a shadow sampler
    fetch: Option<(&'static str, &'static str)>,
    coord: &'static str,
    /// the projective forms: the coordinate's type and the moved, divided coordinate
    proj: &'static [(&'static str, &'static str)],
    lod_and_bias: bool,
    lod_one: &'static str,
}

fn offset_specs(desktop: bool) -> Vec<OffsetSpec> {
    let kinds = [("", "vec4"), ("i", "ivec4"), ("u", "uvec4")];
    let mut specs = Vec::new();
    for (sp, ret) in kinds {
        specs.push(OffsetSpec {
            sampler: format!("{sp}sampler2D"),
            ret,
            p: "vec2",
            off: "ivec2",
            grad: "vec2",
            fetch: Some(("ivec2", "p + o")),
            coord: "p + vec2(o) / vec2({sz})",
            proj: &[
                ("vec3", "p.xy / p.z + vec2(o) / vec2({sz})"),
                ("vec4", "p.xy / p.w + vec2(o) / vec2({sz})"),
            ],
            lod_and_bias: true,
            lod_one: "ivec2(1)",
        });
        specs.push(OffsetSpec {
            sampler: format!("{sp}sampler2DArray"),
            ret,
            p: "vec3",
            off: "ivec2",
            grad: "vec2",
            fetch: Some(("ivec3", "p + ivec3(o, 0)")),
            coord: "vec3(p.xy + vec2(o) / vec2({sz}.xy), p.z)",
            proj: &[],
            lod_and_bias: true,
            lod_one: "ivec3(1)",
        });
        specs.push(OffsetSpec {
            sampler: format!("{sp}sampler3D"),
            ret,
            p: "vec3",
            off: "ivec3",
            grad: "vec3",
            fetch: Some(("ivec3", "p + o")),
            coord: "p + vec3(o) / vec3({sz})",
            proj: &[("vec4", "p.xyz / p.w + vec3(o) / vec3({sz})")],
            lod_and_bias: true,
            lod_one: "ivec3(1)",
        });
    }
    specs.push(OffsetSpec {
        sampler: "sampler2DShadow".into(),
        ret: "float",
        p: "vec3",
        off: "ivec2",
        grad: "vec2",
        fetch: None,
        coord: "vec3(p.xy + vec2(o) / vec2({sz}), p.z)",
        proj: &[("vec4", "vec3(p.xy / p.w + vec2(o) / vec2({sz}), p.z / p.w)")],
        lod_and_bias: true,
        lod_one: "ivec2(1)",
    });
    specs.push(OffsetSpec {
        sampler: "sampler2DArrayShadow".into(),
        ret: "float",
        p: "vec4",
        off: "ivec2",
        grad: "vec2",
        fetch: None,
        coord: "vec4(p.xy + vec2(o) / vec2({sz}.xy), p.zw)",
        proj: &[],
        lod_and_bias: false,
        lod_one: "ivec3(1)",
    });
    if !desktop {
        return specs;
    }
    for (sp, ret) in kinds {
        specs.push(OffsetSpec {
            sampler: format!("{sp}sampler1D"),
            ret,
            p: "float",
            off: "int",
            grad: "float",
            fetch: Some(("int", "p + o")),
            coord: "p + float(o) / float({sz})",
            proj: &[
                ("vec2", "p.x / p.y + float(o) / float({sz})"),
                ("vec4", "p.x / p.w + float(o) / float({sz})"),
            ],
            lod_and_bias: true,
            lod_one: "1",
        });
        specs.push(OffsetSpec {
            sampler: format!("{sp}sampler1DArray"),
            ret,
            p: "vec2",
            off: "int",
            grad: "float",
            fetch: Some(("ivec2", "p + ivec2(o, 0)")),
            coord: "vec2(p.x + float(o) / float({sz}.x), p.y)",
            proj: &[],
            lod_and_bias: true,
            lod_one: "ivec2(1)",
        });
    }
    specs.push(OffsetSpec {
        sampler: "sampler1DShadow".into(),
        ret: "float",
        p: "vec3",
        off: "int",
        grad: "float",
        fetch: None,
        coord: "vec3(p.x + float(o) / float({sz}), p.yz)",
        proj: &[(
            "vec4",
            "vec3(p.x / p.w + float(o) / float({sz}), p.y / p.w, p.z / p.w)",
        )],
        lod_and_bias: true,
        lod_one: "1",
    });
    specs.push(OffsetSpec {
        sampler: "sampler1DArrayShadow".into(),
        ret: "float",
        p: "vec3",
        off: "int",
        grad: "float",
        fetch: None,
        coord: "vec3(p.x + float(o) / float({sz}.x), p.yz)",
        proj: &[],
        lod_and_bias: true,
        lod_one: "ivec2(1)",
    });
    specs
}

/// `offset_helpers(used, stage, desktop, prefix)`: overloads of the offset functions in `used` that take any offset (`P + offset / the level's size`); glslang picks
/// the one of the sampler a call has
fn offset_helpers(used: &HashSet<&str>, stage: &str, desktop: bool, prefix: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    for s in offset_specs(desktop) {
        let mut add = |name: &str, p: &str, rest: &str, body: String| {
            lines.push(format!(
                "highp {} {prefix}{name}(highp {} s, highp {p} p{rest}) {{ return {body}; }}",
                s.ret, s.sampler
            ));
        };
        let at = |coord: &str, size: &str| coord.replace("{sz}", size);
        let size = "textureSize(s, 0)";
        let level = format!("max(textureSize(s, max(int(l), 0)), {})", s.lod_one);
        let (off, bias) = (
            format!(", highp {} o", s.off),
            stage == "frag" && s.lod_and_bias,
        );
        let off_bias = format!("{off}, highp float b");
        let lod_off = format!(", highp float l{off}");
        let grad_off = format!(", highp {0} dx, highp {0} dy{off}", s.grad);
        let here = at(s.coord, size);
        if used.contains("textureOffset") {
            add("textureOffset", s.p, &off, format!("texture(s, {here})"));
            if bias {
                add(
                    "textureOffset",
                    s.p,
                    &off_bias,
                    format!("texture(s, {here}, b)"),
                );
            }
        }
        if used.contains("textureLodOffset") && s.lod_and_bias {
            add(
                "textureLodOffset",
                s.p,
                &lod_off,
                format!("textureLod(s, {}, l)", at(s.coord, &level)),
            );
        }
        if used.contains("textureGradOffset") {
            add(
                "textureGradOffset",
                s.p,
                &grad_off,
                format!("textureGrad(s, {here}, dx, dy)"),
            );
        }
        if used.contains("texelFetchOffset")
            && let Some((p, moved)) = s.fetch
        {
            add(
                "texelFetchOffset",
                p,
                &format!(", highp int l{off}"),
                format!("texelFetch(s, {moved}, l)"),
            );
        }
        for (p, coord) in s.proj {
            let here = at(coord, size);
            if used.contains("textureProjOffset") {
                add("textureProjOffset", p, &off, format!("texture(s, {here})"));
                if bias {
                    add(
                        "textureProjOffset",
                        p,
                        &off_bias,
                        format!("texture(s, {here}, b)"),
                    );
                }
            }
            if used.contains("textureProjLodOffset") && s.lod_and_bias {
                add(
                    "textureProjLodOffset",
                    p,
                    &lod_off,
                    format!("textureLod(s, {}, l)", at(coord, &level)),
                );
            }
            if used.contains("textureProjGradOffset") {
                add(
                    "textureProjGradOffset",
                    p,
                    &grad_off,
                    format!("textureGrad(s, {here}, dx, dy)"),
                );
            }
        }
    }
    lines.join("\n")
}

/// `variable_offsets(t, stage)`: a texel offset that is not a constant, which NVIDIA's compiler takes and GLSL refuses (Digimon's FXAA, FINAL FANTASY VII's):
/// the call goes to an overloaded helper written into the shader. A constant offset stays, so that the sampler applies it at each mip level.
pub fn variable_offsets(t: &str, stage: &str) -> Result<String, Fatal> {
    if !OFFSET_CALL.is_match(t) {
        return Ok(t.to_string());
    }
    let consts = const_names(t);
    let mut prefix = "dm_var_".to_string();
    while t.contains(&prefix) {
        prefix.push_str("x_");
    }
    let mut out = String::with_capacity(t.len());
    let mut used: HashSet<&str> = HashSet::new();
    let mut i = 0usize;
    for c in OFFSET_CALL.captures_iter(t) {
        let (m, name) = (c.get(0).unwrap(), c.get(1).unwrap());
        let (args, _) = call_args(t, m.end() - 1).ok_or_else(unbalanced)?;
        // `OFFSET_ARGS`: where the offset is among the arguments
        let at = match (name.as_str(), args.len()) {
            ("textureOffset" | "textureProjOffset", 3 | 4) => 2,
            ("textureLodOffset" | "texelFetchOffset" | "textureProjLodOffset", 4) => 3,
            ("textureGradOffset" | "textureProjGradOffset", 5) => 4,
            _ => continue,
        };
        if const_offset(args[at], &consts) {
            continue;
        }
        used.insert(name.as_str());
        out.push_str(&t[i..name.start()]);
        out.push_str(&prefix);
        out.push_str(name.as_str());
        i = name.end();
    }
    if used.is_empty() {
        return Ok(t.to_string());
    }
    out.push_str(&t[i..]);
    let desktop = ANY_VERSION.captures(&out).is_some_and(|c| {
        !ES_PROFILE.is_match(&c[2])
            && !["100", "300", "310", "320"].contains(&c[1].trim_start_matches('0'))
    });
    let helpers = offset_helpers(&used, stage, desktop, &prefix);
    Ok(add_glsl_declaration(&out, &helpers))
}

/// `scalar_bool_mix(t)`: NVIDIA accepts a scalar bool that selects one of two vectors; ES reserves `mix`, so its calls go to overloads under a fresh name
pub fn scalar_bool_mix(t: &str) -> String {
    let mut name = "dm_mix".to_string();
    while t.contains(&name) {
        name.push('_');
    }
    let mut helpers = Vec::new();
    for ty in ["float", "vec2", "vec3", "vec4"] {
        let args = format!("highp {ty} a, highp {ty} b");
        helpers.push(format!(
            "highp {ty} {name}({args}, bool c) {{ return c ? b : a; }}"
        ));
        let mut selectors = vec!["highp float".to_string()];
        if ty != "float" {
            selectors.extend([format!("highp {ty}"), format!("b{ty}")]);
        }
        for selector in selectors {
            helpers.push(format!(
                "highp {ty} {name}({args}, {selector} c) {{ return mix(a, b, c); }}"
            ));
        }
    }
    let t = MIX_CALL.replace_all(t, |c: &regex::Captures| format!("{name}{}", &c[1]));
    add_glsl_declaration(&t, &helpers.join("\n"))
}

/// `promote_legacy(t, stage, renamed, desktop)`: preprocessed GLSL ES 1.00 (its version line removed) to `#version 310 es`, legacy desktop GLSL to `#version 450 core`
pub fn promote_legacy(
    t: &str,
    stage: &str,
    renamed: &mut HashMap<String, String>,
    desktop: bool,
) -> String {
    let mut t = sub(&ATTRIBUTE, t, "in");
    t = sub(&VARYING, &t, if stage == "vert" { "out" } else { "in" });
    t = rename_identifier(&t, "sample", "gm_sample", renamed, false);
    t = rename_identifier(&t, "texture", "dm_texture", renamed, true);
    if desktop {
        return format!("#version 450 core\n{t}");
    }
    // ES 1.00 can supply its own transpose overloads; ES 3.10 reserves the name for the built-in
    format!(
        "#version 310 es\n{}",
        rename_user_functions(&t, &["transpose"])
    )
}

/// `lower_legacy_frag_color(t)`: `gl_FragColor` as an output of the shader's own, once a macro of that name (`#define gl_FragColor (o_color[0])`) was expanded
pub fn lower_legacy_frag_color(t: &str) -> String {
    if !FRAG_COLOR.is_match(t) {
        return t.to_string();
    }
    insert_after_header(
        &sub(&FRAG_COLOR, t, "gm_FragColor"),
        &["out vec4 gm_FragColor;"],
    )
}

/// `strip_legacy_precision(t, desktop)`: the precision statements and qualifiers removed (comments gone, macros expanded), then ES 3.10's defaults set
pub fn strip_legacy_precision(t: &str, desktop: bool) -> String {
    let t = sub(&QUALIFIER, &sub(&PRECISION, t, ""), "");
    if desktop {
        return t;
    }
    insert_after_header(&t, &["precision highp float;", "precision highp int;"])
}

/// `es100(t, stage, renamed)`
pub fn es100(t: &str, stage: &str, renamed: &mut HashMap<String, String>) -> String {
    promote_legacy(t, stage, renamed, false)
}

/// `legacy_desktop_io(t, stage)`: the compatibility varyings of GLSL 1.10 / 1.20 / 1.30 as plain ones
pub fn legacy_desktop_io(t: &str, stage: &str) -> String {
    let vert = stage == "vert";
    let direction = if vert { "out" } else { "in" };
    let color = if vert { "gl_FrontColor" } else { "gl_Color" };
    let secondary = if vert {
        "gl_FrontSecondaryColor"
    } else {
        "gl_SecondaryColor"
    };
    let mut t = t.to_string();
    let mut decl: Vec<String> = Vec::new();
    for (old, name, ty) in [
        (color, "dm_LegacyColor", "vec4"),
        (secondary, "dm_LegacySecondaryColor", "vec4"),
        ("gl_FogFragCoord", "dm_LegacyFog", "float"),
    ] {
        let re = rx(&format!(r"\b{old}\b"));
        if re.is_match(&t) {
            t = sub(&re, &t, name);
            decl.push(format!("{direction} {ty} {name};"));
        }
    }
    let mut arrays = vec![(
        "gl_TexCoord",
        "dm_LegacyTexCoord",
        format!("{direction} vec4"),
    )];
    if !vert {
        arrays.push(("gl_FragData", "dm_LegacyFragData", "out vec4".to_string()));
    }
    for (old, name, qualifier) in arrays {
        let re = rx(&format!(
            r"\b{old}{s}*\[{s}*(0|[1-9][0-9]*){s}*\]",
            s = s!()
        ));
        let mut idx: Vec<String> = re
            .captures_iter(&t)
            .map(|c| c[1].to_string())
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        idx.sort_by(|a, b| (a.len(), a).cmp(&(b.len(), b)));
        for i in &idx {
            let layout = if old == "gl_FragData" {
                format!("layout(location = {i}) ")
            } else {
                String::new()
            };
            decl.push(format!("{layout}{qualifier} {name}{i};"));
        }
        t = re
            .replace_all(&t, |c: &regex::Captures| format!("{name}{}", &c[1]))
            .into_owned();
    }
    if decl.is_empty() {
        return t;
    }
    let decl: Vec<&str> = decl.iter().map(|s| s.as_str()).collect();
    insert_after_header(&t, &decl)
}

/// `int(s, 0)` of `0[xX]<hex>` or decimal digits: `None` where the Python raises (a decimal with a leading zero that is not all zeros)
fn int0(s: &str) -> Option<u128> {
    if let Some(h) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        return u128::from_str_radix(h, 16).ok();
    }
    if s.len() > 1 && s.starts_with('0') && !s.bytes().all(|c| c == b'0') {
        return None;
    }
    s.parse::<u128>().ok()
}

/// `explicit_sampler_bindings(text)`: the texture units explicit `layout(binding = N)` sampler declarations give. `Err`: the Python's `ValueError` of `int(.., 0)`.
pub fn explicit_sampler_bindings(text: &str) -> Result<HashMap<String, u128>, Fatal> {
    let mut out = HashMap::new();
    for m in SAMPLER_DECL.captures_iter(text) {
        let qual = m.get(1).or(m.get(2)).map(|g| g.as_str()).unwrap_or("");
        let Some(b) = BINDING.captures(qual) else {
            continue;
        };
        let unit = int0(&b[1]).ok_or_else(|| {
            fatal(format!(
                "ValueError: invalid literal for int() with base 0: '{}'",
                &b[1]
            ))
        })?;
        for decl in m[3].split(',') {
            if let Some(nm) = DECL_NAME.captures(decl) {
                out.insert(nm[1].to_string(), unit);
            }
        }
    }
    Ok(out)
}

/// `explicitly_bound_blocks(text)`: the named blocks with a GLSL binding of their own (glslang gives the others one too)
pub fn explicitly_bound_blocks(text: &str) -> BTreeSet<String> {
    BLOCK_LAYOUT
        .captures_iter(text)
        .filter(|c| {
            let layout = c.get(1).filter(|g| !g.is_empty()).or(c.get(2));
            HAS_BINDING.is_match(layout.map_or("", |g| g.as_str()))
        })
        .map(|c| c[3].to_string())
        .collect()
}

/// `mask_clip_distances(msl, entry)`: Metal's user clipping kept, with a positive distance for each plane GL has disabled (the mask the host binds at buffer 1)
pub fn mask_clip_distances(msl: &str, entry: &str) -> Option<String> {
    let clip = CLIP_DISTANCE.captures(msl)?;
    let sig = rx(&format!(r"(?m)^vertex [^\n]*\b{entry}\((.*)\)$")).captures(msl)?;
    let name = &clip[1];
    let count: Option<u32> = match clip.get(2).or(clip.get(3)) {
        Some(n) => Some(n.as_str().parse().ok()?),
        None => None,
    };
    let mask = format!("{entry}_clip_mask");
    let (all, args) = (sig.get(0).unwrap(), sig.get(1).unwrap());
    let rest = &msl[all.end()..];
    if !RETURN.is_match(rest) {
        return None;
    }
    let body = RETURN.replace_all(rest, |c: &regex::Captures| {
        let (indent, value) = (&c[1], format!("{}.{name}", &c[2]));
        let guard = match count {
            Some(count) => format!(
                "for (uint i = 0; i < {count}; ++i) if (!({mask} & (1u << i))) {value}[i] = 1.0;"
            ),
            None => format!("if (!({mask} & 1u)) {value} = 1.0;"),
        };
        format!("{indent}{guard}\n{}", &c[0])
    });
    let comma = if args.is_empty() { "" } else { ", " };
    Some(format!(
        "{}{}{comma}constant uint& {mask} [[buffer(1)]]){body}",
        &msl[..args.start()],
        args.as_str()
    ))
}

/// `active_bool_uniforms(log)`: the active `GL_BOOL` (0x8b56) uniforms of the same reflection (the SPIR-V has a `uint` in their place)
pub fn active_bool_uniforms(log: &str) -> HashSet<String> {
    let Some((uniforms, _)) = log
        .split_once("Uniform reflection:\n")
        .and_then(|(_, data)| data.split_once("\nUniform block reflection:\n"))
    else {
        return HashSet::new();
    };
    UNIFORM_TYPE
        .captures_iter(uniforms)
        .filter(|c| &c[2] == "8b56")
        .map(|c| c[1].to_string())
        .collect()
}

/// `active_default_uniforms(log)`: the active members of `gl_DefaultUniformBlock` in glslang's `-q` reflection; `None` when the log has no reflection
pub fn active_default_uniforms(log: &str) -> Option<HashSet<String>> {
    let (_, data) = log.split_once("Uniform reflection:\n")?;
    let (uniforms, blocks) = data.split_once("\nUniform block reflection:\n")?;
    let first = blocks.split_once("\n\n").map(|p| p.0).unwrap_or(blocks);
    let Some(block) = DEFAULT_BLOCK.captures(first) else {
        return Some(HashSet::new());
    };
    let idx = &block[1];
    Some(
        UNIFORM_ROW
            .captures_iter(uniforms)
            .filter(|c| &c[2] == idx)
            .map(|c| c[1].to_string())
            .collect(),
    )
}

/// `game_names(f, renamed)`: the renamed names in the name part of each field given back
pub fn game_names(f: &[String], renamed: &HashMap<String, String>) -> Vec<String> {
    f.iter()
        .map(|x| {
            let (k, sep, rest) = match x.find('=') {
                Some(i) => (&x[..i], "=", &x[i + 1..]),
                None => (x.as_str(), "", ""),
            };
            let k = WORD.replace_all(k, |c: &regex::Captures| {
                renamed
                    .get(&c[0])
                    .cloned()
                    .unwrap_or_else(|| c[0].to_string())
            });
            format!("{k}{sep}{rest}")
        })
        .collect()
}

// ---- SPIR-V and reflection ----------------------------------------------------------------------------------------------------------------

/// What [`argument_names`] gives
pub struct ArgumentNames {
    pub spv: Vec<u8>,
    /// sampler name -> new name
    pub textures: HashMap<String, String>,
    /// `_<block type id>` -> new name
    pub buffers: HashMap<String, String>,
    /// the blocks (`_<block type id>`) declared with an instance name: GL qualifies their members with the block's name
    pub instanced: HashSet<String>,
}

/// `argument_names(spv)`: the bound variables of the module renamed `dm_gl_resource_<id>` (descriptor sets to 0); returns the file's new bytes and
/// what the reflection's names became
pub fn argument_names(data: &[u8]) -> Result<ArgumentNames, Fatal> {
    if !data.len().is_multiple_of(4) {
        return Err(fatal(format!(
            "struct.error: unpack requires a buffer of {} bytes",
            data.len() / 4 * 4
        )));
    }
    let words = spv::words(data);
    let idx = |w: &[u32], k: usize| -> Result<u32, Fatal> {
        w.get(k)
            .copied()
            .ok_or_else(|| fatal("IndexError: list index out of range"))
    };
    let mut ins: Vec<Vec<u32>> = Vec::new();
    let mut names: BTreeMap<u32, String> = BTreeMap::new();
    let mut bound: Vec<u32> = Vec::new();
    let mut pointers: HashMap<u32, u32> = HashMap::new();
    let mut variables: HashMap<u32, (u32, u32)> = HashMap::new();
    let mut i = 5usize;
    while i < words.len() {
        let (n, op) = ((words[i] >> 16) as usize, words[i] & 0xffff);
        if n == 0 {
            return Err(fatal("ValueError: SPIR-V instruction length 0"));
        }
        let w = words[i..(i + n).min(words.len())].to_vec();
        match op {
            5 => {
                let id = idx(&w, 1)?;
                let s = String::from_utf8(spv::literal(w.get(2..).unwrap_or(&[])))
                    .map_err(|_| fatal("UnicodeDecodeError in an OpName"))?;
                names.insert(id, s);
            }
            71 if idx(&w, 2)? == 33 => {
                let v = idx(&w, 1)?;
                if !bound.contains(&v) {
                    bound.push(v);
                }
            }
            32 => {
                pointers.insert(idx(&w, 1)?, idx(&w, 3)?);
            }
            59 => {
                variables.insert(idx(&w, 2)?, (idx(&w, 1)?, idx(&w, 3)?));
            }
            _ => {}
        }
        ins.push(w);
        i += n;
    }
    bound.sort_unstable();
    let mut prefix = "dm_gl_resource_".to_string();
    while names.values().any(|s| s.contains(&prefix)) {
        prefix.push('x');
    }
    let renamed: BTreeMap<u32, String> =
        bound.iter().map(|&v| (v, format!("{prefix}{v}"))).collect();
    let mut new_names = Vec::new();
    for (&v, name) in &renamed {
        let sw = spv::string_words(name.as_bytes());
        new_names.push((((2 + sw.len()) as u32) << 16) | 5);
        new_names.push(v);
        new_names.extend(sw);
    }
    let mut out: Vec<u32> = words[..5.min(words.len())].to_vec();
    let mut added = false;
    for mut w in ins {
        let op = w[0] & 0xffff;
        if !added && matches!(op, 5 | 6 | 71 | 72) {
            out.extend_from_slice(&new_names);
            added = true;
        }
        if op == 5 && renamed.contains_key(&w[1]) {
            continue;
        }
        if op == 71 && renamed.contains_key(&w[1]) && w[2] == 34 {
            if w.len() < 4 {
                return Err(fatal("IndexError: list assignment index out of range"));
            }
            w[3] = 0;
        }
        out.extend(w);
    }
    let var = |v: &u32| -> Result<(u32, u32), Fatal> {
        variables
            .get(v)
            .copied()
            .ok_or_else(|| fatal(format!("KeyError: {v}")))
    };
    let mut textures = HashMap::new();
    let mut buffers = HashMap::new();
    let mut instanced = HashSet::new();
    for (v, name) in &renamed {
        let (ty, storage) = var(v)?;
        if storage == 0 {
            textures.insert(names.get(v).cloned().unwrap_or_default(), name.clone());
        } else if storage == 2 {
            let p = pointers
                .get(&ty)
                .ok_or_else(|| fatal(format!("KeyError: {ty}")))?;
            buffers.insert(format!("_{p}"), name.clone());
            if names.get(v).is_some_and(|n| !n.is_empty()) {
                instanced.insert(format!("_{p}"));
            }
        }
    }
    Ok(ArgumentNames {
        spv: spv::bytes(&out),
        textures,
        buffers,
        instanced,
    })
}

fn key_err(k: &str) -> Fatal {
    fatal(format!("KeyError: '{k}'"))
}

fn get<'a>(v: &'a Value, k: &str) -> Result<&'a Value, Fatal> {
    v.get(k).ok_or_else(|| key_err(k))
}

/// `str(x)` of a JSON string or number
fn s_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Bool(b) => if *b { "True" } else { "False" }.to_string(),
        other => other.to_string(),
    }
}

fn list<'a>(v: &'a Value, k: &str) -> &'a [Value] {
    v.get(k)
        .and_then(|x| x.as_array())
        .map(|a| a.as_slice())
        .unwrap_or(&[])
}

/// truthiness of `refl.get(k)`
fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Number(n)) => n.as_f64() != Some(0.0),
    }
}

fn glsl_type(t: &str, refl: &Value) -> Result<String, Fatal> {
    match refl.get("types").and_then(|x| x.get(t)) {
        Some(ty) => Ok(s_of(get(ty, "name")?)),
        None => Ok(t.to_string()),
    }
}

fn as_int(v: &Value) -> Result<i128, Fatal> {
    v.as_i64()
        .map(|x| x as i128)
        .or(v.as_u64().map(|x| x as i128))
        .ok_or_else(|| fatal("TypeError: a JSON value that is not an integer"))
}

/// `uni_members(refl, ms, prefix, base, f, bools, active)`: `Ok(Some(error))` is the Python's returned error string
#[allow(clippy::too_many_arguments)]
fn uni_members(
    refl: &Value,
    ms: &[Value],
    prefix: &str,
    base: i128,
    f: &mut Vec<String>,
    bools: &HashSet<String>,
    active: &HashSet<String>,
) -> Result<Option<String>, Fatal> {
    let types = refl.get("types");
    for mb in ms {
        let arr = list(mb, "array");
        let mname = s_of(get(mb, "name")?);
        let name = format!("{prefix}{mname}");
        if arr.len() > 1 {
            return Ok(Some(format!("uniform {name}: arrays of arrays")));
        }
        let mty = s_of(get(mb, "type")?);
        let sub_ty = types.and_then(|t| t.get(&mty));
        if sub_ty.and_then(|t| t.get("members")).is_some() {
            let members = list(sub_ty.unwrap(), "members");
            let off = as_int(get(mb, "offset")?)?;
            // GL has a separate location for each leaf, e.g. lights[1].color
            let (count, stride) = match arr.first() {
                Some(n) => (as_int(n)?, as_int(get(mb, "array_stride")?)?),
                None => (1, 0),
            };
            for i in 0..count {
                let part = if arr.is_empty() {
                    format!("{name}.")
                } else {
                    format!("{name}[{i}].")
                };
                let at = base + off + i * stride;
                if let Some(e) = uni_members(refl, members, &part, at, f, bools, active)? {
                    return Ok(Some(e));
                }
            }
            continue;
        }
        // glslang reports lights.color once with topLevelArrayStride, without the index
        let reflected = INDEX.replace_all(&name, "");
        if !active.contains(&name) && !active.contains(&*reflected) {
            continue;
        }
        let mut ty = glsl_type(&mty, refl)?;
        if ty == "uint"
            && (bools.contains(&mname) || bools.contains(&name) || bools.contains(&*reflected))
        {
            ty = "bool".to_string();
        }
        if !VEC_TYPES.contains(&ty.as_str()) {
            return Ok(Some(format!(
                "uniform {name}: type {ty} (structs are not implemented)"
            )));
        }
        let off = as_int(get(mb, "offset")?)?;
        let count = arr.first().map(s_of).unwrap_or_else(|| "0".to_string());
        let stride = mb
            .get("array_stride")
            .map(s_of)
            .unwrap_or_else(|| "0".to_string());
        f.push(format!("u:{name}={}:{ty}:{count}:{stride}", base + off));
    }
    Ok(None)
}

/// `block_members(refl, ms, prefix, base, aid, f, bools)`: the rows of a named block's members, which GL lists among the active uniforms (Mark of the Ninja:
/// Remastered finds its block by a member's name). Arrays of arrays, arrays of structs and opaque types are left out: the block still works by its name.
#[allow(clippy::too_many_arguments)]
fn block_members(
    refl: &Value,
    ms: &[Value],
    prefix: &str,
    base: i128,
    aid: u64,
    f: &mut Vec<String>,
    bools: &HashSet<String>,
) -> Result<(), Fatal> {
    for mb in ms {
        let arr = list(mb, "array");
        let name = format!("{prefix}{}", s_of(get(mb, "name")?));
        if arr.len() > 1 {
            continue;
        }
        let mty = s_of(get(mb, "type")?);
        if let Some(members) = refl
            .get("types")
            .and_then(|t| t.get(&mty))
            .and_then(|t| t.get("members"))
        {
            if arr.is_empty() {
                let members = members.as_array().map_or(&[][..], |a| a);
                let at = base + as_int(get(mb, "offset")?)?;
                block_members(refl, members, &format!("{name}."), at, aid, f, bools)?;
            }
            continue;
        }
        let mut ty = glsl_type(&mty, refl)?;
        if ty == "uint" && bools.contains(&name) {
            ty = "bool".to_string();
        }
        if !VEC_TYPES.contains(&ty.as_str()) {
            continue;
        }
        let stride = |k: &str| mb.get(k).map_or_else(|| "0".to_string(), s_of);
        let count = arr.first().map_or_else(|| "0".to_string(), s_of);
        let array_stride = if count == "0" {
            count.clone()
        } else {
            stride("array_stride")
        };
        f.push(format!(
            "m:{name}={aid}:{}:{ty}:{count}:{array_stride}:{}:{}",
            base + as_int(get(mb, "offset")?)?,
            stride("matrix_stride"),
            u8::from(truthy(mb.get("row_major")))
        ));
    }
    Ok(())
}

// ---- one shader -----------------------------------------------------------------------------------------------------------------------------

fn err_lines(r: &crate::ToolRun) -> String {
    let all = format!("{}{}", r.stdout, r.stderr);
    let l: Vec<&str> = py::splitlines(&all)
        .into_iter()
        .filter(|l| l.contains("ERROR") && !l.contains("compilation"))
        .collect();
    chars(&l.join(" | "), 400)
}

fn wr(p: &Path, b: &[u8]) -> Result<(), Fatal> {
    std::fs::write(p, b).map_err(|e| io_err(&p.display().to_string(), e))
}

/// A translated stage: the MSL file's name and text, and the table fields
pub struct Translated {
    pub msl_name: String,
    pub msl: String,
    pub fields: Vec<String>,
    pub air: Option<crate::air::AirJob>,
}

/// `translate(src, stage, key, tmp)`: `Ok(Err(why))` is the Python's returned error string, `Err` an exception it does not catch
pub fn translate(
    src: &[u8],
    stage: &str,
    key: &str,
    tmp: &Path,
    tools: &dyn LayerTools,
) -> Result<Result<Translated, String>, Fatal> {
    let t = py::latin1(src);
    let mut renamed: HashMap<String, String> = HashMap::new();
    let v = VERSION.captures(&t);
    let vnum = v.as_ref().map(|c| c[1].to_string());
    let desktop_legacy = matches!(vnum.as_deref(), Some("110" | "120" | "130"));
    let legacy = vnum.as_deref().is_none_or(|n| n == "100") || desktop_legacy;
    let mut src = src.to_vec();
    match &v {
        None => src = [b"#version 100\n", &src[..]].concat(),
        Some(c) if matches!(&c[1], "310" | "320") && NO_PROFILE.is_match(&c[2]) => {
            // GLSL 310/320 exist only in OpenGL ES; NVIDIA accepts them without `es`, while glslang -E requires it.
            let end = c.get(1).map_or(0, |m| m.end());
            let p = format!("{} es{}", &t[..end], &t[end..]);
            src = py::to_latin1(&p).ok_or_else(|| fatal("UnicodeEncodeError: 'latin-1'"))?;
        }
        Some(_) => {}
    }
    let g = tmp.join(format!("{key}.{stage}"));
    let gs = g.display().to_string();
    let spv_path = format!("{gs}.spv");
    let msl_name = format!("{key}_{}.metal", &stage[..1]);
    let msl_path = tmp.join(&msl_name);
    let msl_s = msl_path.display().to_string();
    let gin = format!("{gs}.in");
    wr(Path::new(&gin), &src)?;
    let r = run(tools, Tool::Glslang, &["-E", "-S", stage, &gin]);
    if r.rc != 0 {
        return Ok(Err(format!("glslang -E: {}", err_lines(&r))));
    }
    let pre: String = match r.stdout.find("#version") {
        Some(i) => r.stdout[i..].to_string(),
        None => r
            .stdout
            .chars()
            .last()
            .map(|c| c.to_string())
            .unwrap_or_default(),
    };
    // The macros were expanded under the game's own version (`#if (__VERSION__ >= 130)` in GLSL 1.10 stays on the branch the game runs); the compiler gets the raised one
    let pre = if legacy {
        let body = VERSION_LINE.replace(&pre, "");
        let mut p = promote_legacy(&body, stage, &mut renamed, desktop_legacy);
        if stage == "frag" {
            p = lower_legacy_frag_color(&p);
        }
        p = strip_legacy_precision(&p, desktop_legacy);
        if desktop_legacy {
            p = legacy_desktop_io(&p, stage);
        }
        p
    } else {
        // Vulkan SPIR-V requires GLSL ES 3.10 (Naruto Storm 4's UI: `#version 300 es`)
        ES300.replace(&pre, "#version 310 es").into_owned()
    };
    let mut fixed = fixups(&pre, stage, &mut renamed, desktop_legacy)?;
    wr(&g, fixed.as_bytes())?;
    let compile = [
        "-V", "-R", "--aml", "--amb", "-q", "-S", stage, &gs, "-o", &spv_path,
    ];
    let mut r = run(tools, Tool::Glslang, &compile);
    if r.rc != 0
        && !ES_VERSION.is_match(&fixed)
        && [&r.stdout, &r.stderr]
            .iter()
            .any(|o| o.contains("'{ } style initializers' : not supported"))
    {
        // NVIDIA's desktop GL compiler accepts C-style `{ ... }` aggregate initializers before GLSL 4.20 without an explicit extension directive (River City Girls Zero's modelview.fs).
        fixed = VERSION_EOL
            .replace(
                &fixed,
                "${1}#extension GL_ARB_shading_language_420pack : enable\n",
            )
            .into_owned();
        wr(&g, fixed.as_bytes())?;
        r = run(tools, Tool::Glslang, &compile);
    }
    if r.rc != 0
        && [&r.stdout, &r.stderr]
            .iter()
            .any(|o| o.contains("'mix' : no matching overloaded function"))
    {
        fixed = scalar_bool_mix(&fixed);
        wr(&g, fixed.as_bytes())?;
        r = run(tools, Tool::Glslang, &compile);
    }
    if r.rc != 0 {
        return Ok(Err(format!("glslang: {}", err_lines(&r))));
    }
    let Some(active) = active_default_uniforms(&r.stdout) else {
        return Ok(Err(
            "glslang: could not read active uniform reflection".to_string()
        ));
    };
    let active_bools = active_bool_uniforms(&r.stdout);
    let rr = run(tools, Tool::SpirvCross, &[&spv_path, "--reflect"]);
    if rr.rc != 0 {
        return Err(fatal(format!(
            "CalledProcessError: spirv-cross --reflect returned {}: {}",
            rr.rc,
            rr.stderr.trim()
        )));
    }
    let refl: Value =
        serde_json::from_str(&rr.stdout).map_err(|e| fatal(format!("JSONDecodeError: {e}")))?;
    for k in [
        "separate_images",
        "separate_samplers",
        "images",
        "ssbos",
        "push_constants",
    ] {
        if truthy(refl.get(k)) {
            return Ok(Err(format!("{k} are not implemented")));
        }
    }
    for u in list(&refl, "ubos") {
        if truthy(u.get("array")) {
            return Ok(Err(format!(
                "uniform block array {}",
                s_of(get(u, "name")?)
            )));
        }
    }
    // a sampler array of one dimension (Naruto Storm 4's UI: `uniform sampler2D tex[2]`) is `count` consecutive textures and samplers in the argument buffer
    for t in list(&refl, "textures") {
        if let Some(a) = t.get("array") {
            let dims = list(t, "array");
            let n = dims.first().and_then(|v| v.as_u64()).unwrap_or(0);
            if !a.is_array() || dims.len() != 1 || !(1..=MAX_SAMPLER_ARRAY).contains(&n) {
                return Ok(Err(format!(
                    "unsupported sampler array shape for {}",
                    s_of(get(t, "name")?)
                )));
            }
        }
    }
    let data = std::fs::read(&spv_path).map_err(|e| io_err(&spv_path, e))?;
    let ArgumentNames {
        spv: new_spv,
        textures,
        buffers,
        instanced,
    } = argument_names(&data)?;
    // the copy SPIRV-Cross reads: its signed arithmetic wraps, as the Python's `metal -fwrapv` makes it (the AIR compiler below takes `new_spv`)
    let wrapped = ibuilder_shader::finish::spv::wrap_signed_integers(&new_spv)
        .map_err(|e| fatal(format!("ValueError: {e}")))?;
    wr(Path::new(&spv_path), &wrapped)?;
    let ep = format!("gl_{key}_{}", &stage[..1]);
    let mut argv: Vec<&str> = vec![
        &spv_path,
        "--msl",
        "--msl-version",
        "20300",
        "--msl-argument-buffers",
        "--msl-argument-buffer-tier",
        "1",
        "--msl-texture-buffer-native",
        "--rename-entry-point",
        "main",
        &ep,
        stage,
        "--output",
        &msl_s,
    ];
    if stage == "vert" {
        argv.push("--fixup-clipspace");
    }
    let r = run(tools, Tool::SpirvCross, &argv);
    if r.rc != 0 {
        return Ok(Err(format!(
            "spirv-cross: {}",
            chars(py::strip(&r.stderr), 300)
        )));
    }
    let m = std::fs::read(&msl_path).map_err(|e| io_err(&msl_s, e))?;
    let m = py::text_mode(&String::from_utf8_lossy(&m));
    let m = USER_LOCN
        .replace_all(&m, |c: &regex::Captures| {
            let n = renamed.get(&c[2]).map(|s| s.as_str()).unwrap_or(&c[2]);
            format!("{}user({n})", &c[1])
        })
        .into_owned();
    let mut m = PRECISE.replace_all(&m, "precise::${1}(").into_owned();
    // GL accepts a depth-writing fragment shader with no depth attachment. In Metal the output has to be absent from the pipeline interface, even when the shader computes it.
    let depth = stage == "frag" && DEPTH_OUTPUT.is_match(&m);
    if depth {
        m = DEPTH_OUTPUT
            .replace_all(
                &m,
                "[[depth($1), function_constant(_dm_gl_writes_depth)]]",
            )
            .replacen(
                "using namespace metal;\n",
                "using namespace metal;\nconstant bool _dm_gl_writes_depth [[function_constant(0)]];\n",
                1,
            );
    }
    let clip = stage == "vert" && m.contains("[[clip_distance]]");
    if clip {
        let Some(masked) = mask_clip_distances(&m, &ep) else {
            return Ok(Err(
                "could not bind the OpenGL clip-distance mask".to_string()
            ));
        };
        m = masked;
    }
    wr(&msl_path, m.as_bytes())?;
    let mut ids: HashMap<String, u64> = HashMap::new();
    for c in ARG_ID.captures_iter(&m) {
        ids.insert(c[1].to_string(), c[2].parse().unwrap_or(u64::MAX));
    }
    let mut nargs: i128 = ids.values().max().map(|&x| x as i128).unwrap_or(-1) + 1;
    let mut f: Vec<String> = Vec::new();
    if stage == "vert" {
        for v in list(&refl, "inputs") {
            f.push(format!(
                "a:{}={}:{}",
                s_of(get(v, "name")?),
                s_of(get(v, "location")?),
                s_of(get(v, "type")?)
            ));
        }
        if clip {
            f.push("c:1".to_string());
        }
    } else {
        for v in list(&refl, "outputs") {
            f.push(format!(
                "o:{}={}",
                s_of(get(v, "name")?),
                s_of(get(v, "location")?)
            ));
        }
        if depth {
            f.push("d:1".to_string());
        }
    }
    let bools: HashSet<String> = BOOL_UNIFORM
        .captures_iter(&pre)
        .map(|c| c[1].to_string())
        .chain(active_bools.iter().cloned())
        .collect();
    let bound_blocks = explicitly_bound_blocks(&fixed);
    let types = refl.get("types");
    for u in list(&refl, "ubos") {
        let uty = s_of(get(u, "type")?);
        let bname = buffers.get(&uty).ok_or_else(|| key_err(&uty))?;
        let Some(&aid) = ids.get(bname) else {
            continue;
        };
        let t = get(types.ok_or_else(|| key_err("types"))?, &uty)?;
        let tname = s_of(get(t, "name")?);
        let size = s_of(get(u, "block_size")?);
        if tname != "gl_DefaultUniformBlock" {
            // the binding point the GLSL gives the block; without one, the game's own (glUniformBlockBinding)
            let binding = if bound_blocks.contains(&tname) {
                format!(":{}", s_of(get(u, "binding")?))
            } else {
                String::new()
            };
            f.push(format!("n:{tname}={aid}:{size}{binding}"));
            let prefix = if instanced.contains(&uty) {
                format!("{tname}.")
            } else {
                String::new()
            };
            block_members(
                &refl,
                list(t, "members"),
                &prefix,
                0,
                aid,
                &mut f,
                &active_bools,
            )?;
            continue;
        }
        f.push(format!("b:{aid}:{size}"));
        if let Some(e) = uni_members(&refl, list(t, "members"), "", 0, &mut f, &bools, &active)? {
            return Ok(Err(e));
        }
    }
    let bindings = explicit_sampler_bindings(&fixed)?;
    let mut tex_counts: HashMap<String, u32> = HashMap::new();
    for t in list(&refl, "textures") {
        let tn = s_of(get(t, "name")?);
        let name = textures.get(&tn).ok_or_else(|| key_err(&tn))?;
        let Some(&id) = ids.get(name) else {
            continue;
        };
        let unit = bindings.get(&tn).copied();
        let count = list(t, "array")
            .first()
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        if count > 0 {
            tex_counts.insert(name.clone(), count as u32);
            tex_counts.insert(format!("{name}Smplr"), count as u32);
        }
        let smp = ids
            .get(&format!("{name}Smplr"))
            .map(|&x| x as i128)
            .unwrap_or(-1);
        nargs = nargs.max((id as i128).max(smp) + count.max(1) as i128);
        let suffix = match (count, unit) {
            (0, Some(u)) if u != 0 => format!(":{u}"),
            (0, _) => String::new(),
            (c, Some(u)) => format!(":{u}:{c}"),
            (c, None) => format!(":-1:{c}"),
        };
        f.push(format!(
            "t:{tn}={id}:{smp}:{}{suffix}",
            s_of(get(t, "type")?)
        ));
    }
    f.insert(0, format!("r:{}:{nargs}", if nargs != 0 { 0 } else { -1 }));
    let air = crate::air::gl_module(&crate::air::GlAirIn {
        words: &spv::words(&new_spv),
        stage,
        renamed: &renamed,
    })
    .ok()
    // the AIR compiler makes neither the depth-output constant nor the clip-distance mask: those functions keep their Metal source
    .filter(|w| !depth && !clip && crate::air::gl_varyings_match_msl(w, stage, &m))
    .map(|w| {
        let mut layout: Vec<crate::air::AirArgSlot> = ids
            .iter()
            .filter_map(|(k, &id)| {
                Some(crate::air::AirArgSlot {
                    name: k.clone(),
                    arg_id: u32::try_from(id).ok()?,
                    n: tex_counts.get(k).copied().unwrap_or(0),
                })
            })
            .collect();
        layout.sort_by_key(|s| s.arg_id);
        crate::air::AirJob {
            name: format!("{key}_{}", &stage[..1]),
            spv: spv::bytes(&w),
            argument_buffer: true,
            expected_argbuf0_slots: (nargs > 0).then_some(nargs as u32),
            argbuf0_layout: (!layout.is_empty()).then_some(layout),
            flip_vert_y: false,
            fixup_clipspace: stage == "vert",
            use_opname_for_user_attr: true,
        }
    });
    Ok(Ok(Translated {
        msl_name,
        msl: m,
        fields: game_names(&f, &renamed),
        air,
    }))
}

/// A row of `one()`: a translated stage, or (stage `None`) the errors of a source no stage of which translates
pub struct Row {
    pub key: String,
    pub stage: Option<&'static str>,
    pub fields: Vec<String>,
    pub msl: Option<(String, String)>,
    pub air: Option<crate::air::AirJob>,
    pub at: String,
}

/// `one(item, tmp)`
pub fn one(item: &Item, tmp: &Path, tools: &dyn LayerTools) -> Result<Vec<Row>, Fatal> {
    let key = hex16(&item.src);
    let stages: Vec<&'static str> = match item.stage {
        Some(s) => vec![s],
        None => vec!["vert", "frag"],
    };
    let (mut out, mut errs) = (Vec::new(), Vec::new());
    for st in stages {
        match translate(&item.src, st, &key, tmp, tools)? {
            Ok(t) => out.push(Row {
                key: key.clone(),
                stage: Some(st),
                fields: t.fields,
                msl: Some((t.msl_name, t.msl)),
                air: t.air,
                at: item.at.clone(),
            }),
            Err(e) => errs.push(format!("{st}: {e}")),
        }
    }
    if out.is_empty() {
        out.push(Row {
            key,
            stage: None,
            fields: errs,
            msl: None,
            air: None,
            at: item.at.clone(),
        });
    }
    Ok(out)
}

/// (key, stage) -> where the source came from first
type FirstWhere = HashMap<(String, &'static str), String>;

/// `schedule_sources(raw)`: each source once, at the stages its names give (a source found both with and without a stage is one job that tries both), and where each
/// `(key, stage)` came from first
pub fn schedule_sources(raw: Vec<Item>) -> (Vec<Item>, FirstWhere) {
    let mut index: HashMap<Vec<u8>, usize> = HashMap::new();
    // (the first item of the source, its key, the stages its names give)
    let mut order: Vec<(Item, String, HashSet<Option<&'static str>>)> = Vec::new();
    let mut first: FirstWhere = HashMap::new();
    for it in raw {
        let i = *index.entry(it.src.clone()).or_insert_with(|| {
            order.push((it.clone(), hex16(&it.src), HashSet::new()));
            order.len() - 1
        });
        let (_, key, stages) = &mut order[i];
        stages.insert(it.stage);
        let concrete = match it.stage {
            Some(s) => vec![s],
            None => vec!["vert", "frag"],
        };
        for s in concrete {
            first
                .entry((key.clone(), s))
                .or_insert_with(|| it.at.clone());
        }
    }
    let mut items = Vec::new();
    for (it, key, stages) in order {
        if stages.contains(&None) {
            items.push(Item { stage: None, ..it });
            continue;
        }
        for s in ["vert", "frag"] {
            if stages.contains(&Some(s)) {
                items.push(Item {
                    src: it.src.clone(),
                    stage: Some(s),
                    at: first[&(key.clone(), s)].clone(),
                });
            }
        }
    }
    (items, first)
}

/// The table line of a game whose RomFS holds no GLSL file: it may put its shaders together at run time (Balatro's LÖVE, GameMaker's own shaders), so its sessions
/// are captured (`profile_guess.py`'s `gl_capture`). `ibuilder_pipeline::glcapture` looks for it (`RUNTIME_GLSL` there, the same text).
pub const RUNTIME_GLSL: &str =
    "# no GLSL file in the RomFS: the game may put its shaders together at run time";

/// What [`build_sources`] answers when no source translates
const NOTHING_TRANSLATED: &str = "no GLSL shaders translated";

/// An OpenGL game's library from its files: [`build_sources`], and [`RUNTIME_GLSL`] in the table when the only GLSL is in `main` or `game.win`, or there is none.
/// The library then has no row, not an error: it is what the captures of the first session are added to, and without a library the game is not booted, so nothing
/// would ever be captured. A game of the fixed-function pipeline gets the same one (the host draws it with its own shaders).
pub fn build_for_game(
    roots: &[PathBuf],
    tools: &dyn LayerTools,
    work: &Path,
    jobs: usize,
) -> Result<Layer, Fatal> {
    let raw = sources(roots)?;
    // `/<path>`: a file of a tree; `main#<n>`: a string of an NSO
    if raw
        .iter()
        .any(|i| i.at.starts_with('/') && !i.at.contains(":SHDR#"))
    {
        return build_sources(raw, tools, work, jobs, false);
    }
    let none = Fatal(format!("[RED] {NOTHING_TRANSLATED}"));
    let built = if raw.is_empty() {
        Err(none.clone())
    } else {
        build_sources(raw, tools, work, jobs, false)
    };
    let mut layer = match built {
        Err(e) if e == none => Layer {
            api: Api::Gl,
            table: format!("{TABLE_ABI}\n{COMMENT}\n"),
            msl: Vec::new(),
            air: Vec::new(),
            log: Vec::new(),
            shaders: 0,
        },
        r => r?,
    };
    let at = layer.table.find('\n').map_or(0, |i| i + 1); // after the ABI line, which stays first
    layer.table.insert_str(at, &format!("{RUNTIME_GLSL}\n"));
    layer.log.push(
        "no GLSL file in the RomFS: what the game compiles is captured while it runs and translated at the next boot"
            .to_string(),
    );
    Ok(layer)
}

/// `gl_shaders.py <roots>... <out> [--fixed-function]`. `work`: a scratch folder (the Python's `tempfile.TemporaryDirectory()`); `jobs`: threads.
pub fn build(
    roots: &[PathBuf],
    tools: &dyn LayerTools,
    work: &Path,
    jobs: usize,
    fixed: bool,
) -> Result<Layer, Fatal> {
    let raw = sources(roots)?;
    let names: Vec<String> = roots.iter().map(|r| r.display().to_string()).collect();
    if fixed && !raw.is_empty() {
        return red("GLSL sources found in a fixed-function build");
    }
    if !fixed && raw.is_empty() {
        return red(format!("no GLSL shaders in {}", names.join(" ")));
    }
    build_sources(raw, tools, work, jobs, fixed)
}

/// [`build`] over the sources [`sources`] found
pub fn build_sources(
    raw: Vec<Item>,
    tools: &dyn LayerTools,
    work: &Path,
    jobs: usize,
    fixed: bool,
) -> Result<Layer, Fatal> {
    let (items, first_where) = schedule_sources(raw);
    std::fs::create_dir_all(work).map_err(|e| io_err(&work.display().to_string(), e))?;
    // each job in a folder of its own: the two stages of one source never write the same file at once
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(jobs.max(1))
        .build()
        .map_err(|e| fatal(e.to_string()))?;
    let results: Vec<Result<Vec<Row>, Fatal>> = pool.install(|| {
        items
            .par_iter()
            .enumerate()
            .map(|(i, it)| {
                let d = work.join(i.to_string());
                std::fs::create_dir_all(&d).map_err(|e| io_err(&d.display().to_string(), e))?;
                one(it, &d, tools)
            })
            .collect()
    });
    let mut rows = Vec::new();
    for r in results {
        rows.extend(r?);
    }
    // seen: (key, stage) -> index in `kept`, in the order of the rows
    let mut seen: HashMap<(String, &'static str), usize> = HashMap::new();
    let mut kept: Vec<Row> = Vec::new();
    let mut failed: Vec<Row> = Vec::new();
    for mut row in rows {
        match row.stage {
            None => failed.push(row),
            Some(st) => {
                if let Some(at) = first_where.get(&(row.key.clone(), st)) {
                    row.at.clone_from(at);
                }
                if let std::collections::hash_map::Entry::Vacant(e) =
                    seen.entry((row.key.clone(), st))
                {
                    e.insert(kept.len());
                    kept.push(row);
                }
            }
        }
    }
    let mut log = Vec::new();
    let keys: HashSet<&str> = kept.iter().map(|r| r.key.as_str()).collect();
    for f in &failed {
        if !keys.contains(f.key.as_str()) {
            log.push(format!(
                "[RED] {} ({}) does not translate: {}",
                f.at,
                f.key,
                f.fields.join(" / ")
            ));
        }
    }
    if !fixed && kept.is_empty() {
        return red(NOTHING_TRANSLATED);
    }
    let mut tsv = vec![TABLE_ABI.to_string(), COMMENT.to_string()];
    if fixed {
        tsv.push("# Fixed-function OpenGL uses the host Metal shaders".to_string());
    } else {
        let g = run(tools, Tool::Glslang, &["--version"]);
        let s = run(tools, Tool::SpirvCross, &["--revision"]);
        let gv: Vec<&str> = split_ws(&g.stdout).into_iter().take(3).collect();
        let both = format!("{}{}", s.stdout, s.stderr);
        tsv.push(format!(
            "# {}; spirv-cross {}",
            gv.join(" "),
            split_ws(&both).join(" ")
        ));
    }
    let mut sorted: Vec<&Row> = kept.iter().collect();
    sorted.sort_by(|a, b| (&a.key, a.stage).cmp(&(&b.key, b.stage)));
    for r in sorted {
        tsv.push(format!(
            "{}\t{}\t{}\t{}",
            r.key,
            r.stage.unwrap(),
            r.fields.join(" "),
            r.at
        ));
    }
    let mut msl: Vec<(String, String)> = kept.iter().filter_map(|r| r.msl.clone()).collect();
    if fixed {
        msl.push((
            "empty.metal".to_string(),
            "#include <metal_stdlib>\n".to_string(),
        ));
    }
    let vert = kept.iter().filter(|r| r.stage == Some("vert")).count();
    log.push(format!(
        "{} shaders ({vert} vertex){}",
        kept.len(),
        if failed.is_empty() {
            String::new()
        } else {
            format!("; {} failed", failed.len())
        }
    ));
    let air: Vec<crate::air::AirJob> = kept.iter().filter_map(|r| r.air.clone()).collect();
    Ok(Layer {
        api: Api::Gl,
        table: tsv.join("\n") + "\n",
        msl,
        air,
        log,
        shaders: kept.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standalone_glsl() {
        assert!(is_standalone_glsl(b"void main ( void ) { }"));
        assert!(!is_standalone_glsl(b"// void main() {\nfloat f();"));
        assert!(!is_standalone_glsl(b"void main() {\x01}"));
        assert!(!is_standalone_glsl(b""));
    }

    #[test]
    fn a_game_with_no_glsl_file_gets_a_library_its_captures_are_added_to() {
        // the same text as `ibuilder_pipeline::glcapture::RUNTIME_GLSL`
        assert_eq!(
            RUNTIME_GLSL,
            "# no GLSL file in the RomFS: the game may put its shaders together at run time"
        );
        let d = std::env::temp_dir().join(format!("glvk-runtime-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("romfs")).unwrap();
        std::fs::write(d.join("romfs/main.lua"), "-- LÖVE").unwrap();
        // a glslang that translates nothing
        let tools = crate::tools::FnLayerTools {
            spirv_cross: std::sync::Arc::new(|_| crate::ToolRun::fail(1, "")),
            glslang: None,
        };
        let main = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/gl/main.nso");
        // no GLSL at all, then only strings of main that do not translate
        for roots in [vec![d.join("romfs")], vec![d.join("romfs"), main]] {
            let l = build_for_game(&roots, &tools, &d.join("work"), 1).unwrap();
            assert_eq!(l.table.lines().next(), Some(TABLE_ABI));
            assert!(l.table.lines().any(|x| x == RUNTIME_GLSL));
            assert!(l.table.lines().all(|x| x.starts_with('#')));
            assert_eq!((l.shaders, l.msl.len()), (0, 0));
        }
        // a GLSL file that does not translate is still a failure: there is nothing to say the game has other shaders
        std::fs::write(d.join("romfs/a.vert"), "void main() {}").unwrap();
        assert!(build_for_game(&[d.join("romfs")], &tools, &d.join("work"), 1).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn one_job_per_source_and_the_first_place_of_each_stage() {
        let it = |src: &[u8], stage, at: &str| Item {
            src: src.to_vec(),
            stage,
            at: at.into(),
        };
        let (items, first) = schedule_sources(vec![
            it(b"a", Some("vert"), "/a.vert"),
            it(b"b", Some("frag"), "/b.frag"),
            it(b"a", None, "/a.glsl"),
            it(b"b", Some("vert"), "/b.vert"),
            it(b"b", Some("frag"), "/b2.frag"),
        ]);
        assert_eq!(
            items,
            [
                it(b"a", None, "/a.vert"),
                it(b"b", Some("vert"), "/b.vert"),
                it(b"b", Some("frag"), "/b.frag"),
            ]
        );
        assert_eq!(first[&(hex16(b"a"), "vert")], "/a.vert");
        assert_eq!(first[&(hex16(b"a"), "frag")], "/a.glsl");
    }

    #[test]
    fn call_args_and_unbalanced() {
        let t = "textureOffset(s, f(a, b), ivec2(o))";
        let (a, end) = call_args(t, 13).unwrap();
        assert_eq!(a, ["s", " f(a, b)", " ivec2(o)"]);
        assert_eq!(end, t.len());
        assert!(call_args("f(a", 1).is_none());
    }

    #[test]
    fn int_base_zero() {
        assert_eq!(int0("0x1F"), Some(31));
        assert_eq!(int0("00"), Some(0));
        assert_eq!(int0("010"), None);
        assert_eq!(int0("7"), Some(7));
    }

    #[test]
    fn splitext_as_python() {
        assert_eq!(splitext("a.vs"), ".vs");
        assert_eq!(splitext(".vs"), "");
        assert_eq!(splitext("a..fs"), ".fs");
        assert_eq!(splitext("noext"), "");
    }

    #[test]
    fn desktop_420pack_retry_conditions() {
        use std::sync::Mutex;
        struct FakeTools {
            calls: Mutex<Vec<String>>,
            script: Vec<(i32, &'static str, &'static str)>,
        }
        impl LayerTools for FakeTools {
            fn glslang(&self, args: &[String]) -> crate::ToolRun {
                if args.first().map(String::as_str) == Some("-E") {
                    let src = std::fs::read_to_string(args.last().unwrap()).unwrap();
                    return crate::ToolRun {
                        rc: 0,
                        stdout: src,
                        stderr: String::new(),
                    };
                }
                let src_path = args.iter().find(|a| a.ends_with(".frag")).unwrap();
                let body = std::fs::read_to_string(src_path).unwrap();
                let mut calls = self.calls.lock().unwrap();
                let idx = calls.len();
                calls.push(body);
                let (rc, out, err) =
                    self.script
                        .get(idx)
                        .copied()
                        .unwrap_or((1, "", "unexpected call"));
                crate::ToolRun {
                    rc,
                    stdout: out.to_string(),
                    stderr: err.to_string(),
                }
            }
            fn spirv_cross(&self, _args: &[String]) -> crate::ToolRun {
                crate::ToolRun {
                    rc: 1,
                    stdout: String::new(),
                    stderr: "unexpected spirv-cross".to_string(),
                }
            }
        }
        let work = std::env::temp_dir().join(format!("glvk-420pack-unit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&work);
        std::fs::create_dir_all(&work).unwrap();

        // 1. Desktop GLSL 410 with brace-initializer error retries once with 420pack inserted after #version.
        let t1 = FakeTools {
            calls: Mutex::new(Vec::new()),
            script: vec![
                (
                    1,
                    "",
                    "ERROR: 0:3: '{ } style initializers' : not supported in this version",
                ),
                (1, "", "ERROR: 0:3: stop after retry"),
            ],
        };
        let src410 = b"#version 410\nstruct M { vec3 d; float r; };\nuniform M m = {vec3(1.0), 2.0};\nout vec4 o;\nvoid main() { o = vec4(m.d, m.r); }\n";
        let _ = translate(src410, "frag", "0000000000000001", &work, &t1).unwrap();
        let c1 = t1.calls.lock().unwrap().clone();
        assert_eq!(c1.len(), 2, "desktop 410 should retry once: {c1:?}");
        assert!(!c1[0].contains("GL_ARB_shading_language_420pack"));
        assert!(
            c1[1]
                .starts_with("#version 410\n#extension GL_ARB_shading_language_420pack : enable\n"),
            "retry should insert 420pack right after #version: {:?}",
            c1[1]
        );

        // 2. GLSL ES never retries with GL_ARB_shading_language_420pack.
        let t2 = FakeTools {
            calls: Mutex::new(Vec::new()),
            script: vec![(
                1,
                "",
                "ERROR: 0:3: '{ } style initializers' : not supported",
            )],
        };
        let src_es = b"#version 310 es\nprecision highp float;\nout vec4 o;\nvoid main() { o = vec4(1.0); }\n";
        let _ = translate(src_es, "frag", "0000000000000002", &work, &t2).unwrap();
        assert_eq!(
            t2.calls.lock().unwrap().len(),
            1,
            "ES must never retry with 420pack"
        );

        // 3. Unrelated compile error on desktop GLSL 410 never retries with 420pack.
        let t3 = FakeTools {
            calls: Mutex::new(Vec::new()),
            script: vec![(1, "", "ERROR: 0:2: 'nope' : undeclared identifier")],
        };
        let _ = translate(src410, "frag", "0000000000000003", &work, &t3).unwrap();
        assert_eq!(
            t3.calls.lock().unwrap().len(),
            1,
            "unrelated error must not retry"
        );

        // 4. Composed retry: brace-initializer error followed by bool mix error keeps 420pack.
        let t4 = FakeTools {
            calls: Mutex::new(Vec::new()),
            script: vec![
                (
                    1,
                    "",
                    "ERROR: 0:3: '{ } style initializers' : not supported",
                ),
                (
                    1,
                    "ERROR: 0:4: 'mix' : no matching overloaded function found",
                    "",
                ),
                (1, "", "ERROR: stop after mix retry"),
            ],
        };
        let src_both = b"#version 410\nstruct M { vec3 d; float r; };\nuniform M m = {vec3(1.0), 2.0};\nout vec4 o;\nvoid main() { o = vec4(mix(1.0, 0.0, true)); }\n";
        let _ = translate(src_both, "frag", "0000000000000004", &work, &t4).unwrap();
        let c4 = t4.calls.lock().unwrap().clone();
        assert_eq!(c4.len(), 3, "should retry 420pack then mix: {c4:?}");
        assert!(
            c4[2].contains("#extension GL_ARB_shading_language_420pack : enable"),
            "second retry must preserve 420pack: {:?}",
            c4[2]
        );

        let _ = std::fs::remove_dir_all(&work);
    }
}
