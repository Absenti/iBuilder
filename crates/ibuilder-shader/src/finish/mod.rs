//! `finish(key, w, j, c1)` of `dmsh_build.py` (l.737-875) and everything it calls after the translator: spirv-cross, the second translation pass, the post-rewrite chain
//! (`crate::post_rewrites`), the reflection json, the pixel shaders' side libraries, the vertex shaders' shadow-input and pulling libraries, the geometry shaders.
//! API and status of every piece: `docs/shaders/SHADER-FINISH-RUST.md`.
//!
//! The Rust function reproduces what `shader_device.build` makes: **iOS only, source mode**: the libraries are the MSL text written under the library file names, and the
//! returned `outputs` are the files of the final image.
pub mod abi;
pub mod entry;
pub mod fetch;
pub mod geometry;
pub mod lean;
pub mod mesh;
pub mod meshstage;
pub mod pvm;
pub mod pycompat;
pub mod pyjson;
pub mod reflect;
pub mod rx;
pub mod spv;
pub mod spv_direct;
pub mod tess;
mod tess_text;
pub mod texts;
pub mod unit;
pub mod vin;
pub mod vsunit;

use crate::tools::ShaderTools;
use crate::{Job, PostError, Stage, post_rewrites};
use pyjson::J;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

pub use reflect::user_locations;

/// `ios_metal.RECORD` of the engine copy this was ported from
pub const IOS_RECORD: &str = "xcrun -sdk iphoneos metal -c -O1 -mios-version-min=18.0 -fmetal-math-mode=relaxed -fpreserve-invariance -fwrapv (-std=metal4.0 for a source using vertex_value); xcrun -sdk iphoneos metallib";
/// `dmsh_mtlcache.FORMAT`
const MTLCACHE_FORMAT: &[u8] = b"dmsh_mtlcache 2";
/// `mtl.compiler_id = lambda sdk: 'source-mode ' + sdk` (shader_device._source_mode)
const SOURCE_MODE_COMPILER: &str = "source-mode iphoneos";

/// What `dmsh_build.py` reads from its environment (iOS, source mode)
#[derive(Clone, Debug)]
pub struct Options {
    /// `DMSH_IOS_PULL`: also write the pulling libraries `<key>_bp.metal`; the reflection's `pull` entry is written either way
    pub pulling: bool,
    /// `ios_metal.RECORD`: the reflection's `chain_metal`
    pub chain_metal: String,
    /// `Cache.ident['ios'].hex()`: the reflection's `chain_compiler`
    pub chain_compiler: String,
}

impl Options {
    /// the values `shader_device.build` produces: `sha256(FORMAT \0 record \0 'source-mode iphoneos')`
    pub fn ios_source_mode(pulling: bool) -> Options {
        let mut h = Sha256::new();
        h.update(MTLCACHE_FORMAT);
        h.update(b"\0");
        h.update(IOS_RECORD.as_bytes());
        h.update(b"\0");
        h.update(SOURCE_MODE_COMPILER.as_bytes());
        let d = h.finalize();
        Options {
            pulling,
            chain_metal: IOS_RECORD.to_string(),
            chain_compiler: d.iter().map(|b| format!("{b:02x}")).collect(),
        }
    }
}

/// The tables `dmsh_build.py` reads at module level; loaded once per build
pub struct Ctx {
    pub chain: String,
    pub opts: Options,
    pub lazy_variants: bool,
    loc: HashMap<String, (String, i64)>,
    pc_of: HashMap<String, String>,
    pairs: HashMap<String, BTreeSet<String>>,
    bf_want: BTreeSet<String>,
    empty: BTreeSet<String>,
}

fn read_text(p: &Path) -> Option<String> {
    std::fs::read(p)
        .ok()
        .map(|b| String::from_utf8_lossy(&b).into_owned())
}

impl Ctx {
    /// `profile_dir`: the profile folder `shader_device.build` copies (a folder holding game.tsv, else its `<game_id>` sub-folder), `extra_dir`: where `pso_pairs.tsv` is looked for when the profile has none
    pub fn load(
        profile_dir: &Path,
        game_id: &str,
        chain: &str,
        opts: Options,
    ) -> Result<Ctx, String> {
        Ctx::load_with(profile_dir, game_id, chain, opts, None)
    }
    pub fn load_with(
        profile_dir: &Path,
        game_id: &str,
        chain: &str,
        opts: Options,
        extra_dir: Option<&Path>,
    ) -> Result<Ctx, String> {
        let dir: PathBuf = if profile_dir.join("game.tsv").is_file() {
            profile_dir.to_path_buf()
        } else {
            profile_dir.join(game_id)
        };
        let map = read_text(&dir.join("shader_map.tsv"))
            .ok_or_else(|| format!("{}: no shader_map.tsv", dir.display()))?;
        let conflicts = read_text(&dir.join("shader_map.tsv.conflicts.tsv")).unwrap_or_default();
        let mut pair_texts = Vec::new();
        if let Some(t) = read_text(&dir.join("shader_pairs.tsv")) {
            pair_texts.push(t);
        }
        match read_text(&dir.join("pso_pairs.tsv")) {
            Some(t) => pair_texts.push(t),
            None => {
                if let Some(d) = extra_dir
                    && let Some(t) = read_text(&d.join("pso_pairs.tsv"))
                {
                    pair_texts.push(t);
                }
            }
        }
        let refs: Vec<&str> = pair_texts.iter().map(|s| s.as_str()).collect();
        Ok(Ctx::from_tables(
            chain,
            opts,
            &map,
            &conflicts,
            &refs,
            &read_text(&dir.join("bf_want.tsv")).unwrap_or_default(),
        ))
    }

    /// the same from tables the caller holds (`pairs`: the texts of shader_pairs.tsv and pso_pairs.tsv)
    pub fn from_tables(
        chain: &str,
        opts: Options,
        shader_map: &str,
        conflicts: &str,
        pairs: &[&str],
        bf_want: &str,
    ) -> Ctx {
        let (mut loc, mut pc_of): (HashMap<String, (String, i64)>, HashMap<String, String>) =
            (HashMap::new(), HashMap::new());
        for ln in shader_map.lines() {
            let c: Vec<&str> = ln.split('\t').collect();
            if c.len() > 4 && c[0].ends_with(".bin") {
                pc_of
                    .entry(c[3].to_string())
                    .or_insert_with(|| c[4].to_string());
                loc.entry(c[3].to_string())
                    .or_insert_with(|| (c[0].to_string(), c[1].trim().parse().unwrap_or(0)));
            }
        }
        for ln in conflicts.lines() {
            let c: Vec<&str> = ln.split('\t').collect();
            if c.len() > 1
                && !ln.starts_with('#')
                && !ln.starts_with("dm_")
                && pc_of.contains_key(c[0])
            {
                pc_of.insert(c[0].to_string(), c[1].to_string());
            }
        }
        let mut pm: HashMap<String, BTreeSet<String>> = HashMap::new();
        for t in pairs {
            for ln in t.lines() {
                if !ln.trim().is_empty() && !ln.starts_with('#') {
                    let mut it = ln.split_whitespace();
                    if let (Some(v), Some(p)) = (it.next(), it.next()) {
                        pm.entry(v.to_string()).or_default().insert(p.to_string());
                    }
                }
            }
        }
        let bf: BTreeSet<String> = bf_want
            .lines()
            .filter(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#'))
            .map(|l| l.trim().to_string())
            .collect();
        Ctx {
            chain: chain.to_string(),
            opts,
            lazy_variants: false,
            loc,
            pc_of,
            pairs: pm,
            bf_want: bf,
            empty: BTreeSet::new(),
        }
    }

    /// the build's two phases: shaders without pairs first, then the vertex shaders that have pairs
    pub fn is_paired(&self, key: &str) -> bool {
        self.pairs.contains_key(key)
    }
    pub fn pairs_of(&self, key: &str) -> &BTreeSet<String> {
        self.pairs.get(key).unwrap_or(&self.empty)
    }
    pub fn has_row(&self, key: &str) -> bool {
        self.loc.contains_key(key)
    }
    pub fn source_of(&self, key: &str) -> Option<String> {
        self.loc.get(key).map(|(n, k)| format!("{n}#{k}"))
    }
    /// the shader is in `bf_want.tsv`
    pub fn wants_bf(&self, key: &str) -> bool {
        self.bf_want.contains(key)
    }

    /// The first members of a reflection: which shader it is of. Nothing after them names the shader ([`Ctx::relabel_reflection`])
    fn refl_names(&self, key: &str, source: &str) -> J {
        J::obj()
            .with("key", format!("{key}_b"))
            .with("route", "B")
            .with("chain", self.chain.as_str())
            .with("dm_ctl", key)
            .with("source", source)
            .with("pc_paired", self.pc_of.get(key).map(|s| s.as_str()))
    }

    /// `<from>_b.json` as `finish` writes it for `to`, a shader whose inputs are otherwise the same (the caller's to know). `None` when the file does not start with `from`'s own names
    /// or names it again further on: nothing is guessed at.
    pub fn relabel_reflection(&self, json: &[u8], from: &str, to: &str) -> Option<Vec<u8>> {
        let head = |key: &str| -> Option<String> {
            let mut t = self.refl_names(key, &self.source_of(key)?).dump();
            t.truncate(t.strip_suffix("\n}")?.len());
            t.push_str(",\n");
            Some(t)
        };
        let rest = json.strip_prefix(head(from)?.as_bytes())?;
        if memchr::memmem::find(rest, from.as_bytes()).is_some() {
            return None;
        }
        let mut out = head(to)?.into_bytes();
        out.extend_from_slice(rest);
        Some(out)
    }
}

/// What `finish` made of one shader
#[derive(Debug, Default, Clone)]
pub struct Finished {
    /// "ok", the Python's failure kind verbatim, "unported: <why>", or "fatal: <msg>" where the Python `sys.exit`s or raises
    pub status: String,
    pub detail: String,
    /// the `refl` dict `finish` returns (before `with_compiler`)
    pub refl: Option<Value>,
    /// library file name -> bytes: the shader's files of the final image
    pub outputs: Vec<(String, Vec<u8>)>,
    /// the `user(locnN)` numbers of `<key>_b.metal` (pixel shaders): what a paired vertex shader's `vs_pad` reads
    pub ps_locs: BTreeSet<u32>,
    /// the `[RED] ...` lines the Python prints for what a shader lost
    pub log: Vec<String>,
    /// Final SPIR-V bytes after `single_lane` and any 2nd-pass `int_inputs` retranslation (for in-memory AIR emission).
    pub final_spv: Option<Vec<u8>>,
}

impl Finished {
    fn unported(why: impl Into<String>) -> Finished {
        let w = why.into();
        Finished {
            status: format!("unported: {w}"),
            detail: w,
            ..Default::default()
        }
    }
    fn fail(status: &str, detail: impl Into<String>) -> Finished {
        Finished {
            status: status.to_string(),
            detail: detail.into(),
            ..Default::default()
        }
    }
    pub fn is_ok(&self) -> bool {
        self.status == "ok"
    }
    pub fn is_unported(&self) -> bool {
        self.status.starts_with("unported")
    }
}

/// `s[:160]` of Python (characters)
pub(crate) fn t160(s: &str) -> String {
    s.chars().take(160).collect()
}

/// What `finish` needs to know of the shaders paired with the one it finishes (`PAIRS`): a vertex shader's `vs_pad` reads their finished MSL's `user(locnN)` numbers, a mesh shader's
/// `partner_reads` also their SPH input maps.
pub trait Partners {
    /// the `user(locnN)` numbers of the paired pixel shader's finished `<ps>_b.metal`; None: that shader was not built (the pair is skipped)
    fn locs(&self, ps: &str) -> Option<BTreeSet<u32>>;
    /// `dmsh_meshstage.pixel_reads` of the paired pixel shader's SPH (`partner_reads`), asked only for a pair whose shader is in the shader map and only when finishing a mesh shader
    fn sph_reads(&self, _ps: &str) -> SphReads {
        SphReads::Unsupported
    }
}

/// the answer to [`Partners::sph_reads`]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SphReads {
    /// {generic attribute: the mask of the components the pixel shader reads}
    Reads(std::collections::BTreeMap<i64, i64>),
    /// the Python raises there (a record whose SPH is shorter than its input map): its build stops
    Failed(String),
    /// the caller cannot read the shader's record: a mesh shader with pairs is `unported`
    Unsupported,
}

struct LocsOnly<'a>(&'a dyn Fn(&str) -> Option<BTreeSet<u32>>);
impl Partners for LocsOnly<'_> {
    fn locs(&self, ps: &str) -> Option<BTreeSet<u32>> {
        (self.0)(ps)
    }
}

/// `finish(key, w, j, c1)`; `paired_ps(ps key)` = the finished `<ps>_b.metal` text of a pixel shader paired with this vertex shader (None: not available, the pair is skipped)
pub fn finish(
    ctx: &Ctx,
    key: &str,
    work: &Path,
    job: &mut Value,
    c1: &[u8],
    tools: &dyn ShaderTools,
    paired_ps: &dyn Fn(&str) -> Option<String>,
) -> Finished {
    finish_with_locs(ctx, key, work, job, c1, tools, &|ps| {
        paired_ps(ps).map(|m| user_locations(&m))
    })
}

/// the same, with the paired pixel shaders' `user(locnN)` sets (`Finished::ps_locs`) instead of their MSL. A mesh shader with pairs cannot be finished through this entry point
/// (it needs the pixel shaders' SPH input maps: [`finish_partners`]); it is `unported`
pub fn finish_with_locs(
    ctx: &Ctx,
    key: &str,
    work: &Path,
    job: &mut Value,
    c1: &[u8],
    tools: &dyn ShaderTools,
    paired_locs: &dyn Fn(&str) -> Option<BTreeSet<u32>>,
) -> Finished {
    finish_partners(ctx, key, work, job, c1, tools, &LocsOnly(paired_locs))
}

/// Zero-disk in-memory inputs for `finish_partners_mem`.
pub struct MemShaderInput<'a> {
    pub spv: &'a [u8],
    pub reader_spv: Option<&'a [u8]>,
    pub res_json: &'a [u8],
    pub code: &'a [u8],
}

/// `finish(key, w, j, c1)` with the paired shaders given as [`Partners`]
pub fn finish_partners(
    ctx: &Ctx,
    key: &str,
    work: &Path,
    job: &mut Value,
    c1: &[u8],
    tools: &dyn ShaderTools,
    partners: &dyn Partners,
) -> Finished {
    finish_partners_mem(ctx, key, work, job, c1, tools, partners, None)
}

/// Zero-disk in-memory variant of [`finish_partners`]. Falls back to `work` only for `"gs"` or if `tools.spirv_cross_mem` returns `None`.
#[allow(clippy::too_many_arguments)]
pub fn finish_partners_mem(
    ctx: &Ctx,
    key: &str,
    work: &Path,
    job: &mut Value,
    c1: &[u8],
    tools: &dyn ShaderTools,
    partners: &dyn Partners,
    mem: Option<MemShaderInput<'_>>,
) -> Finished {
    let mut log = Vec::new();
    let mut f = match finish_inner(ctx, key, work, job, c1, tools, partners, &mut log, mem) {
        Ok(f) => f,
        Err(f) => f,
    };
    f.log = log;
    f
}

type R<T> = Result<T, Finished>;

fn io_err(e: std::io::Error, what: &str) -> Finished {
    Finished::fail("fatal", format!("{what}: {e}"))
}

#[allow(clippy::result_large_err)] // Err is the finished-job record (flow control); boxing it would reshape every caller
fn read(p: &Path) -> R<Vec<u8>> {
    std::fs::read(p).map_err(|e| io_err(e, &p.display().to_string()))
}
#[allow(clippy::result_large_err)] // Err is the finished-job record (flow control); boxing it would reshape every caller
fn write(p: &Path, b: &[u8]) -> R<()> {
    std::fs::write(p, b).map_err(|e| io_err(e, &p.display().to_string()))
}
fn s(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

fn jstr<'a>(j: &'a Value, k: &str) -> Option<&'a str> {
    j.get(k).and_then(|v| v.as_str())
}

#[allow(clippy::result_large_err)] // Err is the finished-job record (flow control); boxing it would reshape every caller
fn run_cross_mem(tools: &dyn ShaderTools, key: &str, work: &Path, spv_data: &[u8]) -> R<String> {
    let args = spv::cross_args(spv_data, key).map_err(|e| Finished::fail("fatal", e))?;
    // spirv-cross takes the module with its signed arithmetic made to wrap; `spv_data` itself stays as the translator wrote it, for the AIR translator
    let wrapped = spv::wrap_signed_integers(spv_data).map_err(|e| Finished::fail("fatal", e))?;
    if let Some(r) = tools.spirv_cross_mem(&wrapped, &args) {
        if r.rc != 0 {
            return Err(Finished::fail("MSL failed", t160(r.stderr.trim())));
        }
        return Ok(r.stdout);
    }
    // no in-memory SPIRV-Cross: through the file. Always written (never kept from an earlier call: the integer-input retranslation makes another SPIR-V under the same name).
    let spv = work.join(format!("{key}.spv"));
    let _ = std::fs::create_dir_all(work);
    write(&spv, spv_data)?;
    run_cross(tools, key, work)
}

#[allow(clippy::result_large_err)] // Err is the finished-job record (flow control); boxing it would reshape every caller
fn run_cross(tools: &dyn ShaderTools, key: &str, work: &Path) -> R<String> {
    let spv = work.join(format!("{key}.spv"));
    let msl = work.join(format!("{key}.metal"));
    let data = read(&spv)?;
    let mut args = spv::cross_args(&data, &s(&spv)).map_err(|e| Finished::fail("fatal", e))?;
    let input = spv::wrapped_file(&spv, &data).map_err(|e| Finished::fail("fatal", e))?;
    args.push(s(&input));
    args.push("--output".into());
    args.push(s(&msl));
    let r = tools.spirv_cross(&args);
    if r.rc != 0 {
        return Err(Finished::fail("MSL failed", t160(r.stderr.trim())));
    }
    let text = read(&msl)?;
    Ok(String::from_utf8_lossy(&text).into_owned())
}

fn chain_err(e: PostError) -> Finished {
    match &e {
        PostError::Unported(step) => Finished::unported(format!("chain step {step}")),
        PostError::Failed { step, msg } => match e.status() {
            "exception" => Finished::fail("fatal", format!("{step}: {msg}")),
            st => Finished::fail(
                st,
                if *step == "check_msl" || *step == "vs_viewport_mask" {
                    msg.clone()
                } else {
                    t160(msg)
                },
            ),
        },
    }
}

static RE_ENTRY_KIND: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
    regex::Regex::new(r"(vertex|fragment|kernel)\s+\S+\s+(\w+)\s*\(").expect("static regex")
});

/// A job key the caller sets on a vertex shader that a mesh library will be composed from (`geo_pairs.tsv`): `finish` then also gives the shader's own source as
/// `<key>_b.meshsrc` when `<key>_b.metal` is not it. Only `finish` reads the key.
pub const KEEP_PLAIN_VS: &str = "keep_plain_vs";

/// A job key the caller sets on a pixel shader when the library is for a GPU that reads per-vertex attributes itself (Apple10): `finish` then makes no `<key>_bpv` and its reflection says
/// nothing of it. Only `finish` reads the key.
pub const NO_PV_PRIM: &str = "no_pv_prim";

/// `dmsh_build.ps_libraries`' `pv_finish(full)` in source mode: the library `<key>_bpv` of a pixel shader that reads per-vertex attributes (`pervertex.rs`), for the GPUs before Apple10, and what the
/// reflection says of it (`per_vertex`, `per_vertex_lib`). Any other shader: nothing at all
fn pv_finish(
    key: &str,
    full: &str,
    lib: bool, // NO_PV_PRIM: no library, yet the reflection says what the shader reads: a GPU before Apple10 that gets this pack must not build it with a mesh shader
    outputs: &mut Vec<(String, Vec<u8>)>,
    side: &mut J,
    log: &mut Vec<String>,
) {
    match crate::pervertex::per_vertex_prim(full) {
        Ok(None) => {}
        Ok(Some((src, locs))) => {
            side.set(
                "per_vertex",
                J::Arr(locs.iter().map(|l| J::from(*l)).collect()),
            );
            if lib {
                outputs.push((format!("{key}_bpv.metal"), src.into_bytes()));
                side.set("per_vertex_lib", true);
            }
        }
        Err(e) => log.push(format!(
            "[RED] {key}: pre-Apple10 per-vertex side library rewrite failed ({})",
            e.chars().take(120).collect::<String>()
        )),
    }
}

#[allow(clippy::too_many_arguments)]
#[allow(clippy::result_large_err)] // Err is the finished-job record (flow control); boxing it would reshape every caller
fn finish_inner(
    ctx: &Ctx,
    key: &str,
    work: &Path,
    job: &mut Value,
    c1: &[u8],
    tools: &dyn ShaderTools,
    partners: &dyn Partners,
    log: &mut Vec<String>,
    mem: Option<MemShaderInput<'_>>,
) -> R<Finished> {
    let stage = jstr(job, "stage").unwrap_or("?").to_string();
    let Some(source) = ctx.source_of(key) else {
        return Err(Finished::unported(format!(
            "{key} is not in the shader map"
        )));
    };
    // `mesh = j.get('mesh_stage')`: a non-empty dict is a task or mesh shader (translated as compute, wrapped by `dmsh_meshstage.to_stage`)
    let mesh_json: Option<Value> = job
        .get("mesh_stage")
        .filter(|v| match v {
            Value::Null => false,
            Value::Object(o) => !o.is_empty(),
            Value::Array(a) => !a.is_empty(),
            Value::Bool(b) => *b,
            _ => true,
        })
        .cloned();
    let spv_path = work.join(format!("{key}.spv"));
    let msl_path = work.join(format!("{key}.metal"));
    match stage.as_str() {
        "ps" | "vs" | "cs" | "hs" | "ds" => {}
        "gs" => {
            if let Some(m) = mem {
                let _ = std::fs::create_dir_all(work);
                write(&spv_path, m.spv)?;
                if let Some(r) = m.reader_spv {
                    write(&work.join(format!("{key}.reader.spv")), r)?;
                }
                write(&work.join(format!("{key}.res.json")), m.res_json)?;
                write(&work.join(format!("{key}.bin")), m.code)?;
            }
            return geometry::finish_gs(ctx, key, work, job, c1, tools, &source, log);
        }
        other => return Err(Finished::unported(format!("stage {other}"))),
    }
    let in_mem = mem.is_some();
    let vs = stage == "vs";
    let ds = stage == "ds";
    let mut spv_buf: std::borrow::Cow<'_, [u8]> = match mem {
        Some(ref m) if !(vs || ds) => std::borrow::Cow::Borrowed(m.spv),
        Some(ref m) => std::borrow::Cow::Owned(m.spv.to_vec()),
        None => std::borrow::Cow::Owned(read(&spv_path)?),
    };
    let mut res_buf: Option<Vec<u8>> = None;
    if vs || ds {
        if in_mem {
            single_lane_bytes(spv_buf.to_mut())?;
        } else {
            single_lane(&spv_path)?;
            spv_buf = std::borrow::Cow::Owned(read(&spv_path)?);
        }
    } // one-lane subgroups; a domain shader is a vertex function in Metal too
    let mut src = if in_mem {
        run_cross_mem(tools, key, work, &spv_buf)?
    } else {
        run_cross(tools, key, work)?
    };
    if vs {
        // second pass: re-translate with inputs that are only used as integers reported as uint
        let attr_has = |job: &Value, l: &str| job.get("attr").and_then(|a| a.get(l)).is_some();
        let extra: BTreeMap<String, String> = entry::int_inputs(&src)
            .into_iter()
            .filter(|(l, _)| !attr_has(job, l))
            .collect();
        if !extra.is_empty() {
            if let Some(attr) = job.get_mut("attr").and_then(|a| a.as_object_mut()) {
                for (l, t) in &extra {
                    attr.insert(l.clone(), Value::String(t.clone()));
                }
            } else if let Some(o) = job.as_object_mut() {
                o.insert(
                    "attr".into(),
                    Value::Object(
                        extra
                            .iter()
                            .map(|(l, t)| (l.clone(), Value::String(t.clone())))
                            .collect(),
                    ),
                );
            }
            let mut again = job.clone();
            if let Some(o) = again.as_object_mut() {
                o.remove(KEEP_PLAIN_VS); // not the translator's
            }
            let jobs_bytes = serde_json::to_vec(&Value::Array(vec![again])).unwrap_or_default();
            let jobs_str = String::from_utf8_lossy(&jobs_bytes);
            if let Some(ref m) = mem
                && let Some(mut mx) = tools.xlate_mem(&jobs_str, &[(key, m.code)])
            {
                if mx.rc != 0 {
                    return Err(Finished::fail(
                        "translation failed",
                        t160(&format!(
                            "integer-input retranslation: {}",
                            mx.stderr.trim()
                        )),
                    ));
                }
                let Some(item) = mx.items.remove(key) else {
                    return Err(Finished::fail(
                        "translation failed",
                        t160(&format!(
                            "integer-input retranslation: {}",
                            mx.stderr.trim()
                        )),
                    ));
                };
                spv_buf = std::borrow::Cow::Owned(item.spv);
                res_buf = Some(item.res_json);
                single_lane_bytes(spv_buf.to_mut())?;
                src = run_cross_mem(tools, key, work, &spv_buf)?;
            } else {
                if let Some(ref m) = mem {
                    let _ = std::fs::create_dir_all(work);
                    write(&work.join(format!("{key}.bin")), m.code)?;
                }
                let jp = work.join(format!("job1_{key}.json"));
                write(&jp, &jobs_bytes)?;
                let rx = tools.xlate(&[s(&jp), s(work)]);
                if rx.rc != 0 || !spv_path.exists() {
                    return Err(Finished::fail(
                        "translation failed",
                        t160(&format!(
                            "integer-input retranslation: {}",
                            rx.stderr.trim()
                        )),
                    ));
                }
                single_lane(&spv_path)?;
                spv_buf = std::borrow::Cow::Owned(read(&spv_path)?);
                if in_mem {
                    // the translator wrote the second translation's reflection to disk: it replaces the first one's, which `mem` still holds
                    res_buf = Some(read(&work.join(format!("{key}.res.json")))?);
                }
                src = run_cross(tools, key, work)?;
            }
        }
    }
    let res: Value = if let Some(ref rb) = res_buf {
        serde_json::from_slice(rb)
    } else if let Some(ref m) = mem {
        serde_json::from_slice(m.res_json)
    } else {
        serde_json::from_slice(&read(&work.join(format!("{key}.res.json")))?)
    }
    .map_err(|e| Finished::fail("fatal", format!("{key}.res.json: {e}")))?;
    let local: Option<Vec<i64>> = job
        .get("local")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_i64()).collect());
    let has_tf = job
        .get("tf")
        .map(|v| match v {
            Value::Null => false,
            Value::Array(a) => !a.is_empty(),
            Value::Bool(b) => *b,
            _ => true,
        })
        .unwrap_or(false);
    let paired = ctx.is_paired(key) && vs;
    let partner: Option<BTreeSet<u32>> = if paired {
        let mut want = BTreeSet::new();
        for ps in ctx.pairs_of(key) {
            if let Some(l) = partners.locs(ps) {
                want.extend(l);
            }
        }
        Some(want)
    } else {
        None
    };
    let early_killer = job
        .get("early_killer")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let jb = Job {
        stage: Stage::parse(&stage),
        local: local.clone(),
        has_tf,
        tf: job.get("tf").filter(|_| has_tf),
        partner_locs: partner.as_ref(),
        res: Some(&res),
        mesh: mesh_json.is_some(),
        early_killer,
    };
    let mut post = post_rewrites(&src, &jb).map_err(chain_err)?;
    if post.early_killer_promoted
        && let Some(obj) = job.as_object_mut()
    {
        obj.remove("early_killer");
        obj.insert("early_fragment_tests".into(), Value::Bool(true));
    }
    // the source the reflection reads: the one with only main0 (`src` after vs_depth / before the shared body of a pixel shader); the chain says when it is not `out` itself.
    // `None`: the same text as `msl_text` (most shaders): no copy of the ~100 KB source is made for it (Perf Rust #2)
    let mut analysis: Option<String> = post.analysis.take();
    let mut msl_text = std::mem::take(&mut post.out);
    if !in_mem {
        write(&msl_path, msl_text.as_bytes())?;
    }
    // hull as a plain kernel, domain as a plain vertex function on the host's grid (dmsh_tess.py); an unsupported shape keeps the source and says so in the reflection
    let mut tess: Option<J> = None;
    let mut mesh: Option<meshstage::MeshInfo> = None;
    if (stage == "hs" || stage == "ds") && mesh_json.is_none() {
        let spv_bytes = &spv_buf;
        let tess_mode = job.get("tess_mode").and_then(tess::Mode::from_json);
        let r = if stage == "hs" {
            tess::hull(&msl_text, spv_bytes, tess_mode.as_ref()).map(|(s, f)| (s, f.to_j()))
        } else {
            tess::domain(&msl_text, spv_bytes, tess_mode.as_ref()).map(|(s, f)| (s, f.to_j()))
        };
        match r {
            Ok((s, facts)) => {
                msl_text = s;
                analysis = None;
                if !in_mem {
                    write(&msl_path, msl_text.as_bytes())?;
                }
                tess = Some(facts);
            }
            Err(e) if e.starts_with(tess::CRASH) => {
                return Err(Finished::fail(
                    "fatal",
                    format!("dmsh_tess: {}", tess::plain(&e)),
                ));
            } // an exception the Python's finish does not catch
            Err(e) => tess = Some(J::obj().with("unsupported", t160(&e))),
        }
    }
    if stage == "hs" {
        // Metal GPU compiler workarounds (dmsh_metalwa): ps and cs took them in the chain; a hull shader takes them after its tessellation rewrite, supported or not
        match crate::metalwa::apply(&msl_text) {
            Ok((Some(t), _)) => {
                msl_text = t;
                analysis = None;
                if !in_mem {
                    write(&msl_path, msl_text.as_bytes())?;
                }
            }
            Ok((None, _)) => {}
            Err(e) => return Err(Finished::fail("metal workaround rewrite failed", t160(&e))),
        }
    }
    if let Some(mj) = &mesh_json {
        // the kernel as the Metal object or mesh function (dmsh_meshstage.py)
        let mut mi = meshstage::MeshInfo::from_json(mj)
            .map_err(|e| Finished::fail("fatal", format!("mesh_stage: {e}")))?;
        if let Some(r) = &mi.refused {
            return Err(Finished::fail("mesh stage failed", r.clone()));
        }
        let reads = partner_reads(ctx, key, partners)?;
        match meshstage::to_stage(&msl_text, &mut mi, reads.as_ref()) {
            Ok(t) => {
                msl_text = t;
                analysis = None;
                if !in_mem {
                    write(&msl_path, msl_text.as_bytes())?;
                }
            }
            Err(e) => return Err(Finished::fail("mesh stage failed", t160(&e))),
        }
        mesh = Some(mi);
    }
    // the raw lookup's search out of line, in a mesh stage inline (raw_noinline: ps / vs / cs get it in the chain, after their own tail)
    if stage == "hs" || stage == "ds" || mesh.is_some() {
        let rstage = mesh
            .as_ref()
            .map(|m| m.kind.as_str())
            .unwrap_or(stage.as_str());
        let mut changed = false;
        if let std::borrow::Cow::Owned(t) = crate::steps::raw_noinline(&msl_text, rstage) {
            msl_text = t;
            changed = true;
        }
        if let std::borrow::Cow::Owned(t) = crate::steps::raw_cache_by_value(&msl_text) {
            msl_text = t;
            changed = true;
        }
        if let std::borrow::Cow::Owned(t) = crate::steps::sparse_storage_inline(&msl_text, rstage) {
            msl_text = t;
            changed = true;
        }
        if changed {
            analysis = None;
            if !in_mem {
                write(&msl_path, msl_text.as_bytes())?;
            }
        }
    }
    if ds && matches!(&tess, Some(t) if !t.has("unsupported")) {
        // the domain is the last stage before the rasterizer: the two depth-convention entry points, and its capture entry for a geometry shader after it
        let capture = crate::vs::capture(&msl_text).map_err(chain_err)?;
        let (single, full) = crate::vs::vs_depth(&msl_text).map_err(chain_err)?;
        msl_text = format!("{full}{capture}");
        analysis = Some(single);
        if !in_mem {
            write(&msl_path, msl_text.as_bytes())?;
        }
    }
    let rstage: String = mesh
        .as_ref()
        .map(|m| m.kind.clone())
        .unwrap_or_else(|| stage.clone());
    let analysis: &str = analysis.as_deref().unwrap_or(&msl_text);
    let binds = reflect::reflect(key, &rstage, analysis, &res)
        .map_err(|e| Finished::fail("reflection failed", t160(&e)))?;
    if vs {
        // the chain decides `main0_discard` from an approximation of the reflection's `rw`; with the real bindings in hand, check it
        let exact = binds
            .iter()
            .any(|b| b.get("rw").map(|r| r.is_truthy()).unwrap_or(false))
            || crate::vs::vs_writes(analysis, false);
        if exact != post.entry_discard {
            return Err(Finished::unported(
                "the chain's vs_writes approximation disagrees with the reflection",
            ));
        }
    }
    let mut outputs: Vec<(String, Vec<u8>)> = Vec::new();
    let mut side = J::obj();
    if stage == "ps" && !(ctx.lazy_variants && !ctx.bf_want.contains(key) && !post.fs_uint) {
        let (files, s) = unit::ps_libraries(key, &msl_text, &binds, ctx.bf_want.contains(key));
        outputs.extend(files);
        side = s;
    }
    if stage == "ps" {
        let lib = job.get(NO_PV_PRIM).is_none();
        pv_finish(key, &msl_text, lib, &mut outputs, &mut side, log);
    }
    if !vs {
        outputs.push((format!("{key}_b.metal"), msl_text.clone().into_bytes()));
    }
    let entry = RE_ENTRY_KIND.captures(analysis);
    let dr = reflect::drv_reads(analysis);
    let omap = if stage == "ps" {
        if let Some(ref m) = mem {
            Some(if m.code.len() >= 0x50 {
                J::Int(u32::from_le_bytes([m.code[72], m.code[73], m.code[74], m.code[75]]) as i64)
            } else {
                J::Null
            })
        } else {
            let code = std::fs::read(work.join(format!("{key}.bin")))
                .or_else(|_| {
                    jstr(job, "code")
                        .map(std::fs::read)
                        .unwrap_or_else(|| Err(std::io::ErrorKind::NotFound.into()))
                })
                .map_err(|e| io_err(e, "code"))?;
            Some(if code.len() >= 0x50 {
                J::Int(u32::from_le_bytes([code[72], code[73], code[74], code[75]]) as i64)
            } else {
                J::Null
            })
        }
    } else {
        None
    };
    let mut refl = ctx.refl_names(key, &source).with("stage", rstage.as_str());
    if let Some(m) = &mesh {
        refl.set(
            "mesh_stage",
            J::obj()
                .with("kind", m.kind.as_str())
                .with("threads", m.threads)
                .with("payload", m.payload)
                .with("task", m.task.unwrap_or(true))
                .with_if(m.prim, "prim", 1),
        );
        if m.kind == "ms" {
            refl.set("entry_z", "main0_z");
        }
        if m.kind == "ms" && !m.task.unwrap_or(true) {
            refl.set("entry_object", "main0_o");
        }
        if m.spill {
            refl.set("mesh_spill", 1);
        }
    }
    refl.set(
        "entry",
        entry
            .as_ref()
            .map(|m| m[2].to_string())
            .unwrap_or_else(|| "main0".into()),
    );
    refl.set("msl_entry_kind", entry.as_ref().map(|m| m[1].to_string()));
    if vs {
        refl.set("entry_z", "main0_z");
        refl.set("entry_geometry_capture", "main0_gs");
    }
    if ds && matches!(&tess, Some(t) if !t.has("unsupported")) {
        refl.set("entry_z", "main0_z");
        refl.set("entry_geometry_capture", "main0_gs");
    }
    if post.viewport_mask {
        refl.set("viewport_mask", true);
    }
    if vs && crate::vs::layer_out(analysis) {
        refl.set("layer_out", true);
    }
    if post.entry_discard {
        refl.set("entry_discard", "main0_discard");
    }
    if has_tf {
        let strides: Vec<J> = job
            .get("tf")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .map(|e| {
                        e.get("stride")
                            .and_then(|x| x.as_i64())
                            .map(J::Int)
                            .unwrap_or(J::Int(0))
                    })
                    .collect()
            })
            .unwrap_or_default();
        refl.set("entry_tf", "main0_tf");
        refl.set("tf_strides", J::Arr(strides));
    }
    if let Some((loc, comp)) = post.layer_from {
        refl.set("entry_layer", "main0_l");
        refl.set("entry_layer_z", "main0_lz");
        refl.set(
            "layer_from",
            J::obj().with("loc", loc).with("comp", comp.to_string()),
        );
    }
    if post.fs_uint {
        refl.set("entry_u", "main0_u");
        if post.typed.alpha {
            refl.set("entry_u_alpha", true);
        }
        if post.typed.logic {
            refl.set("entry_u_logic", true);
        }
        if post.typed.dual {
            refl.set("entry_u_dual", true);
        }
        if post.typed.depth {
            refl.set("entry_u_depth", true); // nxnative 2b67b381: main0_u's [[depth(...)]] behind DMSH_TYPED_DEPTH_FC
        }
    }
    if post.blend_zero > 0 {
        refl.set("blend_zero", true);
    }
    // 100a5f2 (bb260083): `**({'first_store': res['first_store']} if res.get('first_store') else {})`, the translator's [{reg, word, value}] as it wrote them
    if let Some(fs) = res.get("first_store").map(J::from_value)
        && fs.is_truthy()
    {
        refl.set("first_store", fs);
    }
    if post.tg_spill > 0 {
        // the json's integers are i64: a total past it (saturated by tg_scan) is written as i64::MAX, never as a negative number
        refl.set("tg_spill", i64::try_from(post.tg_spill).unwrap_or(i64::MAX));
    }
    if stage == "cs" && !post.loop_sites.is_empty() {
        refl.set(
            "loop_sites",
            J::Arr(
                post.loop_sites
                    .iter()
                    .map(|l| {
                        J::obj()
                            .with("site", l.site as i64)
                            .with("function", l.function.as_str())
                            .with("line", l.line as i64)
                            .with("barrier", l.barrier)
                    })
                    .collect(),
            ),
        );
    }
    refl.set(
        "threadgroup_size",
        match &local {
            Some(l) => J::Arr(l.iter().map(|x| J::Int(*x)).collect()),
            None => job.get("local").map(J::from_value).unwrap_or(J::Null),
        },
    );
    refl.set(
        "c1",
        c1.iter().map(|b| format!("{b:02x}")).collect::<String>(),
    );
    let mut notes: Vec<J> = res
        .get("notes")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().map(J::from_value).collect())
        .unwrap_or_default();
    if job
        .get("no_facts")
        .map(|v| !v.is_null() && v != &Value::Bool(false))
        .unwrap_or(false)
    {
        notes.push(J::from("not in the answer table, queries use defaults"));
    }
    refl.set("notes", J::Arr(notes));
    refl.set("drv_reads", dr.clone());
    refl.set(
        "drv_unfillable",
        reflect::unfillable(&dr, &rstage)
            .into_iter()
            .map(J::Str)
            .collect::<Vec<_>>(),
    );
    refl.set("bindings", J::Arr(binds.clone()));
    refl.set(
        "vertex_inputs",
        J::Arr(
            reflect::attributes(analysis)
                .into_iter()
                .map(|(t, _, l)| J::obj().with("location", l).with("msl_type", t))
                .collect(),
        ),
    );
    let mut raster = reflect::raster_facts(&stage, analysis);
    if let Some(o) = omap {
        raster.set("omap", o);
    }
    refl.set("raster", raster);
    refl.set(
        "vs_pad",
        J::Arr(post.vs_pad.iter().map(|x| J::Int(*x as i64)).collect()),
    );
    if let Some(t) = &tess {
        refl.set("tess", t.clone());
    }
    let mut cut = false;
    if vs {
        // the pulling and shadow-input libraries, cut from one unit with the base when they can be (dmsh_build.vs_libraries, source mode)
        let libs = vsunit::vs_libraries(key, &msl_text, ctx.opts.pulling);
        outputs.extend(libs.outputs);
        log.extend(libs.log);
        if let Some(p) = libs.pull {
            side.set("pull", p);
        }
        if let Some(v) = libs.vin {
            side.set("vin", v);
        }
        if let Some(bd) = libs.bias_depth {
            side.set("bias_depth", bd);
        }
        cut = libs.cut;
        // a mesh library is composed from the shader's own source, the copy the engine takes before the unit (dmsh_build.mesh_finish): the unit's added entry
        // points hold the buffers the composition needs
        if cut && job.get(KEEP_PLAIN_VS).is_some() {
            outputs.push((format!("{key}_b.meshsrc"), msl_text.clone().into_bytes()));
        }
    }
    refl.extend(&side);
    // nxnative 2b67b381: after `refl.update(side)`, `if early_src: refl['entry_early'] = 'main0_early'; if early == 'read_only': refl['early_read_only'] = True`
    if let Some(early) = post.early {
        refl.set("entry_early", "main0_early");
        if early == "read_only" {
            refl.set("early_read_only", true);
        }
    }
    let ps_locs = if stage == "ps" {
        user_locations(&msl_text)
    } else {
        BTreeSet::new()
    };
    let mut fin = finalize(ctx, key, refl, outputs, ps_locs, cut);
    if keeps_final_spv(stage.as_str()) {
        fin.final_spv = Some(spv_buf.into_owned());
    }
    Ok(fin)
}

fn keeps_final_spv(stage: &str) -> bool {
    matches!(stage, "vs" | "ps" | "cs" | "ds")
}

/// `partner_reads(key)`: {location: component mask} the pixel shaders paired with a mesh shader read (`dmsh_meshstage.to_stage`'s reads), from their SPH input maps; None without pairs.
/// A location a partner's MSL declares that its input map does not name counts as all four.
#[allow(clippy::result_large_err)] // Err is the finished-job record (flow control); boxing it would reshape every caller
fn partner_reads(
    ctx: &Ctx,
    key: &str,
    partners: &dyn Partners,
) -> R<Option<std::collections::BTreeMap<i64, i64>>> {
    let pairs = ctx.pairs_of(key);
    if pairs.is_empty() {
        return Ok(None);
    }
    let mut reads: std::collections::BTreeMap<i64, i64> = Default::default();
    for ps in pairs {
        let mut got: std::collections::BTreeMap<i64, i64> = Default::default();
        if ctx.has_row(ps) {
            match partners.sph_reads(ps) {
                SphReads::Reads(m) => got = m,
                SphReads::Failed(e) => {
                    return Err(Finished::fail("fatal", format!("partner_reads {ps}: {e}")));
                }
                SphReads::Unsupported => {
                    return Err(Finished::unported(
                        "a mesh shader paired with pixel shaders needs their SPH input maps (finish_partners with Partners::sph_reads)",
                    ));
                }
            }
        }
        for n in partners.locs(ps).unwrap_or_default() {
            got.entry(n as i64).or_insert(0xf);
        }
        for (n, m) in got {
            *reads.entry(n).or_insert(0) |= m;
        }
    }
    Ok(Some(reads))
}

/// `write_refl`: `with_compiler('ios', refl)` and `atomic_json` (`json.dump(indent=1, ensure_ascii=False)`)
fn finalize(
    ctx: &Ctx,
    key: &str,
    refl: J,
    mut outputs: Vec<(String, Vec<u8>)>,
    ps_locs: BTreeSet<u32>,
    cut: bool,
) -> Finished {
    let mut w = refl.clone();
    w.set("chain_metal", ctx.opts.chain_metal.as_str());
    w.set("chain_compiler", ctx.opts.chain_compiler.as_str());
    if cut {
        w.set("chain_metal_cut", true);
    }
    outputs.push((format!("{key}_b.json"), w.dump().into_bytes()));
    Finished {
        status: "ok".into(),
        detail: String::new(),
        refl: Some(refl.to_value()),
        outputs,
        ps_locs,
        log: vec![],
        final_spv: None,
    }
}

/// a result whose files (the json included) the caller has already written (geometry shaders: `save` writes each variant's json itself)
fn finalize_with(
    _ctx: &Ctx,
    _key: &str,
    refl: J,
    outputs: Vec<(String, Vec<u8>)>,
    ps_locs: BTreeSet<u32>,
) -> Finished {
    Finished {
        status: "ok".into(),
        detail: String::new(),
        refl: Some(refl.to_value()),
        outputs,
        ps_locs,
        log: vec![],
        final_spv: None,
    }
}

#[allow(clippy::result_large_err)] // Err is the finished-job record (flow control); boxing it would reshape every caller
fn single_lane_bytes(d: &mut Vec<u8>) -> R<()> {
    if let Some(n) = spv::spv_single_lane(d).map_err(|e| Finished::fail("fatal", e))? {
        *d = n;
    }
    Ok(())
}

#[allow(clippy::result_large_err)] // Err is the finished-job record (flow control); boxing it would reshape every caller
fn single_lane(p: &Path) -> R<()> {
    let d = read(p)?;
    if let Some(n) = spv::spv_single_lane(&d).map_err(|e| Finished::fail("fatal", e))? {
        write(p, &n)?;
    }
    Ok(())
}

#[cfg(test)]
mod mem_tests {
    use super::*;
    use crate::tools::ToolRun;

    /// SPIRV-Cross stand-in with no in-memory entry: it "compiles" the file it is given into the MSL file it is told to write, so what it read is what comes back.
    struct FileOnly;
    impl ShaderTools for FileOnly {
        fn xlate(&self, _: &[String]) -> ToolRun {
            ToolRun::fail(1, "no translator here")
        }
        fn spirv_cross(&self, argv: &[String]) -> ToolRun {
            let out = argv
                .iter()
                .position(|a| a == "--output")
                .and_then(|i| argv.get(i + 1))
                .expect("--output");
            let spv = argv.iter().find(|a| a.ends_with(".spv")).expect("a .spv");
            std::fs::copy(spv, out).unwrap();
            ToolRun::ok()
        }
    }

    /// Without an in-memory SPIRV-Cross the module goes through its file, and the file is the module of THIS call: the integer-input retranslation calls it a second time with another module
    /// under the same name (it used to keep the first one, which was then translated again).
    #[test]
    fn the_file_fallback_of_the_in_memory_cross_never_reads_an_older_module() {
        let dir = std::env::temp_dir().join(format!("ibshader-mem-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let first = run_cross_mem(&FileOnly, "k", &dir, b"FIRST-MODULE").unwrap();
        let second = run_cross_mem(&FileOnly, "k", &dir, b"SECOND-MODULE").unwrap();
        assert_eq!(first, "FIRST-MODULE");
        assert_eq!(second, "SECOND-MODULE");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// SPIRV-Cross stand-in that writes one vertex shader, whatever module it is given
    struct OneVertex;
    impl ShaderTools for OneVertex {
        fn xlate(&self, _: &[String]) -> ToolRun {
            ToolRun::fail(1, "no translator here")
        }
        fn spirv_cross(&self, argv: &[String]) -> ToolRun {
            let out = argv
                .iter()
                .skip_while(|a| *a != "--output")
                .nth(1)
                .expect("--output");
            let msl = "#include <metal_stdlib>\nusing namespace metal;\n\nstruct main0_out\n{\n    float4 gl_Position [[position]];\n};\n\nstruct main0_in\n{\n    \
                       float4 m_1 [[attribute(0)]];\n};\n\nvertex main0_out main0(main0_in in [[stage_in]])\n{\n    main0_out out = {};\n    out.gl_Position = in.m_1;\n    \
                       return out;\n}\n";
            std::fs::write(out, msl).unwrap();
            ToolRun::ok()
        }
    }

    /// The vertex shader of a mesh pair: `_b.metal` is the unit, so its own source comes out beside it, and only when the job asks
    #[test]
    fn a_mesh_vertex_shader_keeps_its_own_source_beside_the_unit() {
        let key = "00000000000000cc";
        let dir = std::env::temp_dir().join(format!("ibshader-meshsrc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let map = format!("vs_data.bin\t0\tvs\t{key}\tmade up\n");
        let ctx = Ctx::from_tables("c", Options::ios_source_mode(true), &map, "", &[], "");
        // a module of no instruction: the header alone
        let spv: Vec<u8> = [0x0723_0203u32, 0x0001_0000, 0, 1, 0]
            .iter()
            .flat_map(|w| w.to_le_bytes())
            .collect();
        std::fs::write(dir.join(format!("{key}.spv")), spv).unwrap();
        std::fs::write(dir.join(format!("{key}.res.json")), "{}").unwrap();
        let outputs = |asked: bool| {
            let mut job = serde_json::json!({"stage": "vs", "attr": {}});
            if asked {
                job[KEEP_PLAIN_VS] = Value::Bool(true);
            }
            let f = finish(&ctx, key, &dir, &mut job, &[], &OneVertex, &|_| None);
            assert!(f.is_ok(), "{} {}", f.status, f.detail);
            f.outputs
                .into_iter()
                .map(|(n, d)| (n, String::from_utf8(d).unwrap()))
                .collect::<BTreeMap<_, _>>()
        };
        let (asked, plain) = (outputs(true), outputs(false));
        let (unit, own) = (
            &asked[&format!("{key}_b.metal")],
            &asked[&format!("{key}_b.meshsrc")],
        );
        assert!(
            unit.contains("[[buffer(16)]]") && !own.contains("[[buffer(16)]]"),
            "{unit}\n{own}"
        );
        assert!(
            own.contains("main0_z"),
            "the source the chain made, before the unit: {own}"
        );
        assert!(vin::pull_variant(own).is_ok() && vin::pull_variant(unit).is_err());
        assert!(!plain.contains_key(&format!("{key}_b.meshsrc")));
        assert_eq!(&plain[&format!("{key}_b.metal")], unit);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_reflection_takes_another_shaders_names_and_nothing_else() {
        let (a, b) = ("00000000000000aa", "00000000000000bb");
        let map =
            format!("ps_main.bin\t3\tps\t{a}\tan \"é\" source\nps_data.bin\t12\tps\t{b}\tother\n");
        let ctx = Ctx::from_tables("c", Options::ios_source_mode(false), &map, "", &[], "");
        let made = |key: &str, stage: &str| {
            ctx.refl_names(key, &ctx.source_of(key).unwrap())
                .with("stage", stage)
                .with("c1", "")
                .dump()
                .into_bytes()
        };
        let of_a = made(a, "ps");
        assert_eq!(ctx.relabel_reflection(&of_a, a, b).unwrap(), made(b, "ps"));
        assert_eq!(ctx.relabel_reflection(&of_a, a, a).unwrap(), of_a);
        // another shader's file, a name further on, a shader the map lacks: refused
        assert!(ctx.relabel_reflection(&of_a, b, a).is_none());
        assert!(ctx.relabel_reflection(&made(a, a), a, b).is_none());
        assert!(
            ctx.relabel_reflection(&of_a, a, "00000000000000cc")
                .is_none()
        );
    }

    #[test]
    fn keeps_final_spv_includes_domain_stage() {
        for stage in ["vs", "ps", "cs", "ds"] {
            assert!(keeps_final_spv(stage), "expected {stage} to keep final_spv");
        }
        for stage in ["gs", "hs", "ms", "ts"] {
            assert!(
                !keeps_final_spv(stage),
                "expected {stage} not to keep final_spv"
            );
        }
    }
}
