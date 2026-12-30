//! Direct SPIR-V -> AIR fast path (`spv_direct`).
//!
//! When `IBUILDER_AIR_EMIT=1` is active (and `IBUILDER_AIR_DIRECT!=0`), eligible `vs`/`ps`/`cs`
//! shaders skip `spirv-cross` and the MSL post-rewrite/reflection pipeline completely: this
//! module inspects the SPIR-V binary + `res.json` + `c1` bytes directly, synthesizes the exact
//! `_b.json` reflection + `Meta` (`c1_full.tsv`, `cb_extent.tsv`, `ps_locs`) + AIR flags, or
//! returns `None` on any unproven pattern so the caller falls back transparently to
//! `finish_with_mem`.

use crate::finish::Ctx;
use crate::finish::abi;
use crate::finish::pyjson::J;
use crate::finish::reflect::{
    apply_tex_samp, apply_ubo_tex_samp, decode_tex, decode_ubo_samp_id, decode_ubo_tex, ssbo_base,
    unfillable,
};
use crate::finish::spv::spv_single_lane;
use serde_json::Value;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

// SPIR-V opcodes
const OP_NAME: u16 = 5;
const OP_MEMBER_NAME: u16 = 6;
const OP_ENTRY_POINT: u16 = 15;
const OP_EXECUTION_MODE: u16 = 16;
const OP_TYPE_VOID: u16 = 19;
const OP_TYPE_BOOL: u16 = 20;
const OP_TYPE_INT: u16 = 21;
const OP_TYPE_FLOAT: u16 = 22;
const OP_TYPE_VECTOR: u16 = 23;
const OP_TYPE_MATRIX: u16 = 24;
const OP_TYPE_IMAGE: u16 = 25;
const OP_TYPE_SAMPLER: u16 = 26;
const OP_TYPE_SAMPLED_IMAGE: u16 = 27;
const OP_TYPE_ARRAY: u16 = 28;
const OP_TYPE_RUNTIME_ARRAY: u16 = 29;
const OP_TYPE_STRUCT: u16 = 30;
const OP_TYPE_POINTER: u16 = 32;
const OP_CONSTANT_TRUE: u16 = 41;
const OP_CONSTANT_FALSE: u16 = 42;
const OP_CONSTANT: u16 = 43;
const OP_SPEC_CONSTANT_TRUE: u16 = 48;
const OP_SPEC_CONSTANT_FALSE: u16 = 49;
const OP_SPEC_CONSTANT: u16 = 50;
const OP_SPEC_CONSTANT_COMPOSITE: u16 = 51;
const OP_SPEC_CONSTANT_OP: u16 = 52;
const OP_FUNCTION: u16 = 54;
const OP_FUNCTION_END: u16 = 56;
const OP_FUNCTION_CALL: u16 = 57;
const OP_VARIABLE: u16 = 59;
const OP_LOAD: u16 = 61;
const OP_STORE: u16 = 62;
const OP_COPY_OBJECT: u16 = 83;
const OP_ACCESS_CHAIN: u16 = 65;
const OP_IN_BOUNDS_ACCESS_CHAIN: u16 = 66;
const OP_PTR_ACCESS_CHAIN: u16 = 67;
const OP_IN_BOUNDS_PTR_ACCESS_CHAIN: u16 = 68;
const OP_DECORATE: u16 = 71;
const OP_MEMBER_DECORATE: u16 = 72;
const OP_SAMPLED_IMAGE: u16 = 86;
const OP_BITCAST: u16 = 124;
const OP_IMAGE_SAMPLE_IMPLICIT_LOD: u16 = 87;
const OP_IMAGE_SAMPLE_EXPLICIT_LOD: u16 = 88;
const OP_IMAGE_SAMPLE_PROJ_IMPLICIT_LOD: u16 = 91;
const OP_IMAGE_SAMPLE_PROJ_EXPLICIT_LOD: u16 = 92;
const OP_IMAGE_SAMPLE_PROJ_DREF_IMPLICIT_LOD: u16 = 93;
const OP_IMAGE_SAMPLE_PROJ_DREF_EXPLICIT_LOD: u16 = 94;
const OP_IMAGE_WRITE: u16 = 99;
const OP_IMAGE_TEXEL_POINTER: u16 = 107;
const OP_ATOMIC_LOAD: u16 = 227;
const OP_ATOMIC_STORE: u16 = 228;
const OP_ATOMIC_COMPARE_EXCHANGE: u16 = 230;
const OP_ATOMIC_COMPARE_EXCHANGE_WEAK: u16 = 231;
const OP_ATOMIC_XOR: u16 = 242;
const OP_ATOMIC_FADD_EXT: u16 = 6035;
const OP_LOOP_MERGE: u16 = 246;
const OP_SELECTION_MERGE: u16 = 247;
const OP_SWITCH: u16 = 251;
const OP_KILL: u16 = 252;
const OP_RETURN: u16 = 253;
const OP_DEMOTE_TO_HELPER_INVOCATION: u16 = 5380;

// Decorations
const DEC_BLOCK: u32 = 2;
const DEC_BUFFER_BLOCK: u32 = 3;
const DEC_BUILTIN: u32 = 11;
const DEC_NON_WRITABLE: u32 = 24;
const DEC_LOCATION: u32 = 30;
const DEC_BINDING: u32 = 33;
const DEC_DESCRIPTOR_SET: u32 = 34;

// Storage classes
const SC_UNIFORM_CONSTANT: u32 = 0;
const SC_INPUT: u32 = 1;
const SC_UNIFORM: u32 = 2;
const SC_OUTPUT: u32 = 3;
const SC_WORKGROUP: u32 = 4;
const SC_PUSH_CONSTANT: u32 = 9;
const SC_STORAGE_BUFFER: u32 = 12;

// BuiltIns
const BI_POSITION: i32 = 0;
const BI_CLIP_DISTANCE: i32 = 3;
const BI_PRIMITIVE_ID: i32 = 7;
const BI_LAYER: i32 = 9;
const BI_VIEWPORT_INDEX: i32 = 10;
const BI_FRAG_COORD: i32 = 15;
const BI_FRAG_DEPTH: i32 = 22;
const BI_SAMPLE_MASK: i32 = 20;
const BI_HELPER_INVOCATION: i32 = 23;
const BI_VIEWPORT_MASK_NV: i32 = 5253;

#[derive(Debug, Clone)]
pub struct DirectArgSlot {
    pub name: String,
    pub arg_id: u32,
    pub n: u32,
}

#[derive(Debug, Clone)]
pub struct DirectAirFlags {
    pub enable_border_emu: bool,
    pub enable_blend_zero: bool,
    pub emit_ps_early_variant: bool,
    pub early_fragment_tests: bool,
    pub emit_vs_depth_variants: bool,
    pub rewrite_vp_base_instance: bool,
    pub vs_pad_locs: Vec<u32>,
    pub enable_loop_guard: bool,
    pub expected_argbuf0_slots: Option<u32>,
    pub argbuf0_layout: Vec<DirectArgSlot>,
    pub has_bx: bool,
    pub bx_mask: u8,
}

#[derive(Debug, Clone)]
pub struct DirectAirPlan {
    pub stage: String,
    pub spv: Vec<u8>,
    pub refl: Value,
    pub json_bytes: Vec<u8>,
    pub ps_locs: BTreeSet<u32>,
    pub c1_unproven: bool,
    pub cb_tokens: Option<String>,
    pub flags: DirectAirFlags,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TypeKind {
    Void,
    Bool,
    Int,
    Float,
    Vector,
    Matrix,
    Image,
    Sampler,
    SampledImage,
    Array,
    Struct,
    Pointer,
    Other,
}

#[derive(Clone)]
struct SpvType {
    kind: TypeKind,
    width: u32,
    is_signed: bool,
    elem_id: u32,
    count: u32,
    image_dim: u32,
    image_depth: u32,
    image_arrayed: u32,
    image_ms: u32,
    image_sampled: u32,
    is_buffer_block: bool,
}

impl Default for SpvType {
    fn default() -> Self {
        Self {
            kind: TypeKind::Other,
            width: 0,
            is_signed: false,
            elem_id: 0,
            count: 0,
            image_dim: 0,
            image_depth: 0,
            image_arrayed: 0,
            image_ms: 0,
            image_sampled: 0,
            is_buffer_block: false,
        }
    }
}

#[derive(Clone)]
struct Decos {
    location: i32,
    builtin: i32,
    set: i32,
    binding: i32,
    block: bool,
    buffer_block: bool,
    non_writable: bool,
    member_builtins: HashMap<u32, i32>,
}

impl Default for Decos {
    /// -1 = « not decorated » for location, builtin and binding
    fn default() -> Self {
        Self {
            location: -1,
            builtin: -1,
            set: 0,
            binding: -1,
            block: false,
            buffer_block: false,
            non_writable: false,
            member_builtins: HashMap::new(),
        }
    }
}

#[derive(Clone)]
struct SpvVar {
    id: u32,
    pointee_type_id: u32,
    storage_class: u32,
    name: String,
    location: i32,
    builtin: i32,
    set: i32,
    binding: i32,
    non_writable: bool,
}

#[derive(Clone, Copy)]
struct Insn<'a> {
    op: u16,
    words: &'a [u32],
}

fn decode_str(words: &[u32]) -> String {
    let mut bytes = Vec::with_capacity(words.len() * 4);
    for &w in words {
        for b in w.to_le_bytes() {
            if b == 0 {
                return String::from_utf8_lossy(&bytes).into_owned();
            }
            bytes.push(b);
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

fn jstr<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(|x| x.as_str())
}

/// The bytes a cbuf's `reg:bytes` meta declares from its highest constant row: a row index may be any `i64`, so the product saturates
fn cbuf_meta_bytes(max_row: Option<i64>) -> i64 {
    match max_row {
        Some(max_r) if max_r >= 0 => max_r.saturating_add(1).saturating_mul(16),
        _ => 0,
    }
}

fn jint(v: &Value, k: &str) -> Option<i64> {
    v.get(k).and_then(|x| x.as_i64())
}

fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

fn is_c_bank_name(nm: &str) -> Option<i64> {
    let (pref, rest) = nm.split_once("_c")?;
    if !pref.is_empty()
        && pref.bytes().all(|b| b.is_ascii_lowercase())
        && !rest.is_empty()
        && rest.bytes().all(|b| b.is_ascii_digit())
    {
        rest.parse::<i64>().ok()
    } else {
        None
    }
}

fn is_s_bank_name(nm: &str) -> Option<i64> {
    let (pref, rest) = nm.split_once("_s")?;
    if !pref.is_empty()
        && pref.bytes().all(|b| b.is_ascii_lowercase())
        && !rest.is_empty()
        && rest.bytes().all(|b| b.is_ascii_digit())
    {
        rest.parse::<i64>().ok()
    } else {
        None
    }
}

fn msl_scalar_type_name(types: &HashMap<u32, SpvType>, tid: u32) -> Option<String> {
    let t = types.get(&tid)?;
    match t.kind {
        TypeKind::Float => Some(if t.width == 16 { "half" } else { "float" }.into()),
        TypeKind::Int => Some(if t.is_signed { "int" } else { "uint" }.into()),
        TypeKind::Vector => {
            let base = msl_scalar_type_name(types, t.elem_id)?;
            Some(format!("{base}{}", t.count))
        }
        _ => None,
    }
}

fn is_valid_metal_image_type(t: &SpvType) -> bool {
    if t.image_sampled == 0 || t.image_dim == 6
    /* SubpassData */
    {
        return false;
    }
    if t.image_ms != 0 && (t.image_dim != 1 || t.image_sampled != 1) {
        return false;
    }
    match t.image_depth {
        0 => matches!(t.image_dim, 0 | 1 | 2 | 3 | 5),
        1 => matches!(t.image_dim, 1 | 3) && t.image_sampled == 1,
        _ => false,
    }
}

fn image_msl_type(types: &HashMap<u32, SpvType>, img: &SpvType) -> Option<String> {
    let elem = types.get(&img.elem_id)?;
    let elem_ty = match elem.kind {
        TypeKind::Float => {
            if elem.width == 16 {
                "half"
            } else {
                "float"
            }
        }
        TypeKind::Int => {
            if elem.is_signed {
                "int"
            } else {
                "uint"
            }
        }
        _ => return None,
    };
    // a depth image too: SPIRV-Cross declares a texture and casts it at each comparison (spvDepthCast)
    let stem = match (img.image_dim, img.image_arrayed != 0, img.image_ms != 0) {
        (0, false, false) => "texture1d",
        (0, true, false) => "texture1d_array",
        (1, false, false) => "texture2d",
        (1, true, false) => "texture2d_array",
        (1, false, true) => "texture2d_ms",
        (1, true, true) => "texture2d_ms_array",
        (2, false, false) => "texture3d",
        (3, false, false) => "texturecube",
        (3, true, false) => "texturecube_array",
        _ => return None,
    };
    Some(format!("{stem}<{elem_ty}>"))
}

/// reflect() gives these names other kinds than a plain texture (nxnative 22dd3354: a texture with a separate sampler ID in a uniform buffer; c01f2964: a whole handle read
/// from c2's sampler table): the source path takes them
fn reflected_otherwise(name: &str) -> bool {
    decode_ubo_samp_id(name).is_some_and(|(t, _)| t.is_some())
        || decode_tex(name).is_some_and(|(t, s, tyc)| {
            tyc == 0 && t.is_none() && s.is_some_and(|s| s < abi::C2_SEP_SLOTS)
        })
}

/// Returns `Some(DirectAirPlan)` when `key` can be emitted directly to AIR without `spirv-cross`,
/// or `None` to fall back cleanly to `finish_with_mem`.
#[allow(clippy::too_many_arguments)]
pub fn try_direct_air_plan(
    ctx: &Ctx,
    key: &str,
    job: &Value,
    c1: &[u8],
    spv_in: &[u8],
    res_json_bytes: &[u8],
    code: &[u8],
    need_tables: bool,
) -> Option<DirectAirPlan> {
    try_direct_air_plan_with_partners(
        ctx,
        key,
        job,
        c1,
        spv_in,
        res_json_bytes,
        code,
        need_tables,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn try_direct_air_plan_with_partners(
    ctx: &Ctx,
    key: &str,
    job: &Value,
    c1: &[u8],
    spv_in: &[u8],
    res_json_bytes: &[u8],
    code: &[u8],
    need_tables: bool,
    partner_locs: Option<&BTreeSet<u32>>,
) -> Option<DirectAirPlan> {
    if std::env::var_os("IBUILDER_AIR_DIRECT").is_some_and(|v| v == "0") {
        return None;
    }
    let stage = jstr(job, "stage")?;
    if !matches!(stage, "vs" | "ps" | "cs") {
        return None;
    }
    let source = ctx.source_of(key)?;
    if truthy(job.get("mesh_stage")) {
        return None;
    }
    if truthy(job.get("tf")) {
        return None;
    }
    if ctx.bf_want.contains(key) {
        return None;
    }
    if stage == "ps" && truthy(job.get("early_killer")) {
        // upstream 1ac400bca: early_killer needs fragment_stores(msl) to either promote main0 to [[early_fragment_tests]]
        // or emit main0_early marked early_read_only via finish_with_mem
        return None;
    }
    if stage == "vs" && ctx.opts.pulling {
        return None;
    }
    if stage == "vs"
        && ctx.is_paired(key)
        && !ctx.pairs_of(key).is_empty()
        && partner_locs.is_none()
    {
        // Paired VS needs partner PS locations for `vs_pad`; allow direct path when caller provides them.
        return None;
    }

    let res: Value = serde_json::from_slice(res_json_bytes).ok()?;
    if res
        .get("fetch1d")
        .and_then(|v| v.as_array())
        .is_some_and(|a| !a.is_empty())
    {
        return None;
    }
    for k in ["textures", "images"] {
        if res
            .get(k)
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
            .any(|e| e.get("tbx").is_some() || truthy(e.get("row_bias")))
        {
            return None;
        }
    }
    if res
        .get("sbufs")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
        .any(|b| {
            jint(b, "cb_slot") == Some(abi::GMEM_MAP_CB_SLOT)
                || (jint(b, "flags").unwrap_or(0) & 2 != 0)
        })
    {
        return None;
    }

    // The translator took these stores out of the shader: the host makes them from the reflection's `first_store`, which `finish` writes, and such a shader keeps
    // its source (build.rs air_ineligible_reason)
    if truthy(res.get("first_store")) {
        return None;
    }

    let spv_cow: Cow<'_, [u8]> = if stage == "vs" {
        match spv_single_lane(spv_in) {
            Ok(Some(v)) => Cow::Owned(v),
            Ok(None) => Cow::Borrowed(spv_in),
            Err(_) => return None,
        }
    } else {
        Cow::Borrowed(spv_in)
    };
    let spv = spv_cow.as_ref();
    if spv.len() < 20 || spv.len() % 4 != 0 {
        return None;
    }
    let words: Vec<u32> = spv
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect();
    if words[0] != 0x0723_0203 {
        return None;
    }

    let mut insns: Vec<Insn<'_>> = Vec::with_capacity(words.len() / 3);
    let mut i = 5usize;
    while i < words.len() {
        let hdr = words[i];
        let wc = (hdr >> 16) as usize;
        let op = (hdr & 0xffff) as u16;
        if wc == 0 || i + wc > words.len() {
            return None;
        }
        insns.push(Insn {
            op,
            words: &words[i..i + wc],
        });
        i += wc;
    }

    // Pass 1: declarations + bailout checks on opcodes/names/spec constants
    let mut exec_model: Option<u32> = None;
    let mut entry_fn_id: u32 = 0;
    let mut spv_early_fragment_tests = false;
    let mut spv_local_size: Option<[i64; 3]> = None;
    let mut names: HashMap<u32, String> = HashMap::new();
    let mut decos: HashMap<u32, Decos> = HashMap::new();
    let mut types: HashMap<u32, SpvType> = HashMap::new();
    let mut consts: HashMap<u32, u64> = HashMap::new();
    let mut global_vars: HashMap<u32, SpvVar> = HashMap::new();
    let mut global_var_order: Vec<u32> = Vec::new();
    let mut fn_spans: HashMap<u32, (usize, usize)> = HashMap::new();

    let mut in_fn = false;
    let mut cur_fn_id = 0u32;
    let mut cur_fn_start = 0usize;
    let mut has_control_flow = false;
    let mut has_loop = false;
    let mut has_discard = false;
    let mut discard_count: usize = 0;
    let mut return_count: usize = 0;
    let mut has_image_write = false;
    let mut has_atomic_global = false;
    let mut has_bitcast = false;

    for (idx, iv) in insns.iter().enumerate() {
        // Bail on opcodes where spv_to_air or metalwa/ampere/zsnap can diverge from simple direct plan
        match iv.op {
            OP_SPEC_CONSTANT_TRUE
            | OP_SPEC_CONSTANT_FALSE
            | OP_SPEC_CONSTANT
            | OP_SPEC_CONSTANT_COMPOSITE
            | OP_SPEC_CONSTANT_OP
            | OP_ATOMIC_COMPARE_EXCHANGE
            | OP_ATOMIC_COMPARE_EXCHANGE_WEAK
            | OP_ATOMIC_FADD_EXT
            | OP_IMAGE_SAMPLE_PROJ_IMPLICIT_LOD
            | OP_IMAGE_SAMPLE_PROJ_EXPLICIT_LOD
            | OP_IMAGE_SAMPLE_PROJ_DREF_IMPLICIT_LOD
            | OP_IMAGE_SAMPLE_PROJ_DREF_EXPLICIT_LOD
            | OP_PTR_ACCESS_CHAIN
            | OP_IN_BOUNDS_PTR_ACCESS_CHAIN => return None,
            // GroupNonUniform (332..=365) or Subgroup (320..=331) on ps/cs may trigger metalwa
            op if (320..=365).contains(&op) => return None,
            OP_LOOP_MERGE => {
                // CS loops need the loop guard, and the engine binds its state buffer (28) only when the
                // reflection lists `loop_sites`: the MSL path writes them (finish/mod.rs), this path does not
                if stage == "cs" {
                    return None;
                }
                has_loop = true;
                has_control_flow = true;
            }
            OP_SELECTION_MERGE | OP_SWITCH => {
                has_control_flow = true;
            }
            OP_KILL | OP_DEMOTE_TO_HELPER_INVOCATION => {
                has_discard = true;
                discard_count += 1;
            }
            OP_RETURN => {
                return_count += 1;
            }
            OP_IMAGE_WRITE => {
                has_image_write = true;
            }
            OP_ATOMIC_STORE | OP_ATOMIC_LOAD..=OP_ATOMIC_XOR => {
                has_atomic_global = true;
            }
            OP_BITCAST => {
                has_bitcast = true;
            }
            _ => {}
        }

        if iv.op == OP_FUNCTION {
            in_fn = true;
            if iv.words.len() >= 3 {
                cur_fn_id = iv.words[2];
                cur_fn_start = idx + 1;
            }
            continue;
        }
        if iv.op == OP_FUNCTION_END {
            if in_fn && cur_fn_id != 0 {
                fn_spans.insert(cur_fn_id, (cur_fn_start, idx));
            }
            in_fn = false;
            cur_fn_id = 0;
            continue;
        }
        if in_fn {
            continue;
        }

        match iv.op {
            OP_ENTRY_POINT if iv.words.len() >= 4 => {
                if exec_model.is_some() {
                    return None;
                }
                exec_model = Some(iv.words[1]);
                entry_fn_id = iv.words[2];
            }
            OP_EXECUTION_MODE if iv.words.len() >= 3 && iv.words[1] == entry_fn_id => {
                if iv.words[2] == 9 {
                    spv_early_fragment_tests = true;
                } else if iv.words[2] == 17 && iv.words.len() >= 6 {
                    spv_local_size = Some([
                        i64::from(iv.words[3]),
                        i64::from(iv.words[4]),
                        i64::from(iv.words[5]),
                    ]);
                }
            }
            OP_NAME if iv.words.len() >= 3 => {
                let nm = decode_str(&iv.words[2..]);
                if nm.starts_with("dm_pv")
                    || nm.starts_with("dm_tg")
                    || nm.starts_with("dmsh_")
                    || nm.starts_with("spvPool_")
                    || nm.starts_with("dm_layer")
                {
                    return None;
                }
                names.insert(iv.words[1], nm);
            }
            OP_MEMBER_NAME if iv.words.len() >= 4 => {
                let nm = decode_str(&iv.words[3..]);
                if nm.starts_with("dm_pv")
                    || nm.starts_with("dm_tg")
                    || nm.starts_with("dmsh_")
                    || nm.starts_with("spvPool_")
                    || nm.starts_with("dm_layer")
                {
                    return None;
                }
            }
            OP_DECORATE if iv.words.len() >= 3 => {
                let d = decos.entry(iv.words[1]).or_default();
                match iv.words[2] {
                    DEC_LOCATION if iv.words.len() >= 4 => d.location = iv.words[3] as i32,
                    DEC_BUILTIN if iv.words.len() >= 4 => d.builtin = iv.words[3] as i32,
                    DEC_DESCRIPTOR_SET if iv.words.len() >= 4 => d.set = iv.words[3] as i32,
                    DEC_BINDING if iv.words.len() >= 4 => d.binding = iv.words[3] as i32,
                    DEC_BLOCK => d.block = true,
                    DEC_BUFFER_BLOCK => d.buffer_block = true,
                    DEC_NON_WRITABLE => d.non_writable = true,
                    _ => {}
                }
            }
            OP_MEMBER_DECORATE if iv.words.len() >= 5 && iv.words[3] == DEC_BUILTIN => {
                decos
                    .entry(iv.words[1])
                    .or_default()
                    .member_builtins
                    .insert(iv.words[2], iv.words[4] as i32);
            }
            OP_TYPE_VOID if iv.words.len() >= 2 => {
                types.insert(
                    iv.words[1],
                    SpvType {
                        kind: TypeKind::Void,
                        ..Default::default()
                    },
                );
            }
            OP_TYPE_BOOL if iv.words.len() >= 2 => {
                types.insert(
                    iv.words[1],
                    SpvType {
                        kind: TypeKind::Bool,
                        ..Default::default()
                    },
                );
            }
            OP_TYPE_INT if iv.words.len() >= 4 => {
                types.insert(
                    iv.words[1],
                    SpvType {
                        kind: TypeKind::Int,
                        width: iv.words[2],
                        is_signed: iv.words[3] != 0,
                        ..Default::default()
                    },
                );
            }
            OP_TYPE_FLOAT if iv.words.len() >= 3 => {
                types.insert(
                    iv.words[1],
                    SpvType {
                        kind: TypeKind::Float,
                        width: iv.words[2],
                        ..Default::default()
                    },
                );
            }
            OP_TYPE_VECTOR if iv.words.len() >= 4 => {
                types.insert(
                    iv.words[1],
                    SpvType {
                        kind: TypeKind::Vector,
                        elem_id: iv.words[2],
                        count: iv.words[3],
                        ..Default::default()
                    },
                );
            }
            OP_TYPE_MATRIX if iv.words.len() >= 4 => {
                types.insert(
                    iv.words[1],
                    SpvType {
                        kind: TypeKind::Matrix,
                        elem_id: iv.words[2],
                        count: iv.words[3],
                        ..Default::default()
                    },
                );
            }
            OP_TYPE_IMAGE if iv.words.len() >= 8 => {
                let t = SpvType {
                    kind: TypeKind::Image,
                    elem_id: iv.words[2],
                    image_dim: iv.words[3],
                    image_depth: iv.words[4],
                    image_arrayed: iv.words[5],
                    image_ms: iv.words[6],
                    image_sampled: iv.words[7],
                    ..Default::default()
                };
                if !is_valid_metal_image_type(&t) || t.image_dim == 5 || t.image_sampled == 2 {
                    return None;
                }
                types.insert(iv.words[1], t);
            }
            OP_TYPE_SAMPLER if iv.words.len() >= 2 => {
                types.insert(
                    iv.words[1],
                    SpvType {
                        kind: TypeKind::Sampler,
                        ..Default::default()
                    },
                );
            }
            OP_TYPE_SAMPLED_IMAGE if iv.words.len() >= 3 => {
                types.insert(
                    iv.words[1],
                    SpvType {
                        kind: TypeKind::SampledImage,
                        elem_id: iv.words[2],
                        ..Default::default()
                    },
                );
            }
            OP_TYPE_ARRAY if iv.words.len() >= 4 => {
                let count = consts.get(&iv.words[3]).copied().unwrap_or(1) as u32;
                types.insert(
                    iv.words[1],
                    SpvType {
                        kind: TypeKind::Array,
                        elem_id: iv.words[2],
                        count,
                        ..Default::default()
                    },
                );
            }
            OP_TYPE_RUNTIME_ARRAY if iv.words.len() >= 3 => {
                types.insert(
                    iv.words[1],
                    SpvType {
                        kind: TypeKind::Array,
                        elem_id: iv.words[2],
                        count: 0,
                        ..Default::default()
                    },
                );
            }
            OP_TYPE_STRUCT if iv.words.len() >= 2 => {
                let bb = decos.get(&iv.words[1]).is_some_and(|d| d.buffer_block);
                types.insert(
                    iv.words[1],
                    SpvType {
                        kind: TypeKind::Struct,
                        is_buffer_block: bb,
                        ..Default::default()
                    },
                );
            }
            OP_TYPE_POINTER if iv.words.len() >= 4 => {
                types.insert(
                    iv.words[1],
                    SpvType {
                        kind: TypeKind::Pointer,
                        elem_id: iv.words[3],
                        ..Default::default()
                    },
                );
            }
            OP_CONSTANT_TRUE if iv.words.len() >= 3 => {
                consts.insert(iv.words[2], 1);
            }
            OP_CONSTANT_FALSE if iv.words.len() >= 3 => {
                consts.insert(iv.words[2], 0);
            }
            OP_CONSTANT if iv.words.len() >= 4 => {
                let mut v = u64::from(iv.words[3]);
                if iv.words.len() >= 5 {
                    v |= u64::from(iv.words[4]) << 32;
                }
                consts.insert(iv.words[2], v);
            }
            OP_VARIABLE if iv.words.len() >= 4 => {
                let ptr_tid = iv.words[1];
                let id = iv.words[2];
                let sc = iv.words[3];
                if sc == SC_WORKGROUP {
                    return None;
                }
                let pointee = types.get(&ptr_tid).map(|t| t.elem_id).unwrap_or(0);
                let name = names.get(&id).cloned().unwrap_or_else(|| format!("v{id}"));
                let d = decos.get(&id);
                global_vars.insert(
                    id,
                    SpvVar {
                        id,
                        pointee_type_id: pointee,
                        storage_class: sc,
                        name,
                        location: d.map_or(-1, |x| x.location),
                        builtin: d.map_or(-1, |x| x.builtin),
                        set: d.map_or(0, |x| x.set),
                        binding: d.map_or(-1, |x| x.binding),
                        non_writable: d.is_some_and(|x| x.non_writable),
                    },
                );
                global_var_order.push(id);
            }
            _ => {}
        }
    }

    let expected_em = match stage {
        "vs" => 0,
        "ps" => 4,
        "cs" => 5,
        _ => return None,
    };
    if exec_model != Some(expected_em) {
        return None;
    }

    if has_atomic_global {
        return None;
    }
    // discard_unify (blend.rs): PS with discard + early returns (#1723/#4115) or discard + loop (#4513, including bare
    // discard without early return) must go through MSL so discard_unify decides whether to emit dm_disc.
    if stage == "ps" && discard_count >= 1 && (return_count >= 2 || has_loop) {
        return None;
    }
    // VS conservative guards: must have control flow so raster_facts doesn't emit pos_attr/uv/affine,
    // no bitcast (could trigger int_inputs), no image writes / atomics (entry_discard).
    if stage == "vs" && (!has_control_flow || has_bitcast || has_image_write) {
        return None;
    }
    if stage == "cs" && has_image_write {
        return None;
    }

    // Walk reachable functions from entry_fn_id to collect live_vars, border_used_smp_vars,
    // constant UBO/c0/c1/c2 access indices, and SSBO write detection.
    let mut live_vars: HashSet<u32> = HashSet::new();
    let mut border_used_smp_vars: HashSet<u32> = HashSet::new();
    let mut id_to_tex_var: HashMap<u32, u32> = HashMap::new();
    let mut id_to_smp_var: HashMap<u32, u32> = HashMap::new();
    let mut ptr_root_var: HashMap<u32, u32> = HashMap::new();
    let mut cbuf_max_row: HashMap<u32, i64> = HashMap::new();
    let mut c1_max_row: Option<i64> = None;
    let mut drv_offs: [BTreeSet<i64>; 3] = [BTreeSet::new(), BTreeSet::new(), BTreeSet::new()];
    let mut sbuf_written: HashSet<u32> = HashSet::new();
    let mut sbuf_or_cbuf_in_call = false;

    let mut visited_fns: HashSet<u32> = HashSet::new();
    let mut stack = vec![entry_fn_id];
    while let Some(fid) = stack.pop() {
        if !visited_fns.insert(fid) {
            continue;
        }
        let Some(&(start, end)) = fn_spans.get(&fid) else {
            continue;
        };
        for iv in &insns[start..end] {
            match iv.op {
                OP_FUNCTION_CALL if iv.words.len() >= 4 => {
                    stack.push(iv.words[3]);
                    for &arg in &iv.words[4..] {
                        if let Some(gv) = global_vars.get(&arg) {
                            live_vars.insert(arg);
                            if matches!(gv.storage_class, SC_UNIFORM | SC_STORAGE_BUFFER) {
                                sbuf_or_cbuf_in_call = true;
                            }
                        } else if ptr_root_var.contains_key(&arg) {
                            sbuf_or_cbuf_in_call = true;
                        }
                    }
                }
                OP_LOAD if iv.words.len() >= 4 => {
                    let res_id = iv.words[2];
                    let ptr_id = iv.words[3];
                    if let Some(gv) = global_vars.get(&ptr_id) {
                        live_vars.insert(ptr_id);
                        if gv.storage_class == SC_UNIFORM && is_c_bank_name(&gv.name).is_some() {
                            return None;
                        }
                        if gv.storage_class == SC_UNIFORM_CONSTANT
                            && gv.set == 0
                            && let Some(pt) = types.get(&gv.pointee_type_id)
                        {
                            match pt.kind {
                                TypeKind::Image => {
                                    id_to_tex_var.insert(res_id, ptr_id);
                                }
                                TypeKind::Sampler => {
                                    id_to_smp_var.insert(res_id, ptr_id);
                                }
                                TypeKind::SampledImage => {
                                    id_to_tex_var.insert(res_id, ptr_id);
                                    id_to_smp_var.insert(res_id, ptr_id);
                                }
                                _ => {}
                            }
                        }
                    }
                }
                OP_ACCESS_CHAIN | OP_IN_BOUNDS_ACCESS_CHAIN if iv.words.len() >= 4 => {
                    let res_id = iv.words[2];
                    let base_id = iv.words[3];
                    let root_id = ptr_root_var.get(&base_id).copied().unwrap_or(base_id);
                    if let Some(gv) = global_vars.get(&root_id) {
                        live_vars.insert(root_id);
                        ptr_root_var.insert(res_id, root_id);
                        if gv.storage_class == SC_UNIFORM {
                            // Check if this is _c0, _c1, _c2, or _c3..c16
                            let pt = types.get(&gv.pointee_type_id);
                            let is_bb = pt.is_some_and(|t| t.is_buffer_block);
                            if is_bb {
                                // BufferBlock in Uniform SC is SSBO-like; bail if indexed dynamically on tables or just track
                            } else if let Some(bank) = is_c_bank_name(&gv.name) {
                                // Expect base is global_vars (gv), first index is member 0 (_m0), second index is array element row!
                                if base_id != root_id || iv.words.len() < 6 {
                                    return None;
                                }
                                let &m_idx = consts.get(&iv.words[4])?;
                                if m_idx == 0 {
                                    let Some(&arr_idx) = consts.get(&iv.words[5]) else {
                                        // Dynamic index in c0/c1/c2 or cbuf when need_tables
                                        if matches!(bank, 0..=2) || need_tables {
                                            return None;
                                        }
                                        continue;
                                    };
                                    let row = i64::try_from(arr_idx).ok()?;
                                    if bank == 0 || bank == 2 {
                                        let off = row.checked_mul(16)?;
                                        drv_offs[bank as usize].insert(off);
                                    } else if bank == 1 {
                                        c1_max_row = Some(c1_max_row.map_or(row, |m| m.max(row)));
                                    } else if (3..=16).contains(&bank) {
                                        let entry = cbuf_max_row.entry(root_id).or_insert(-1);
                                        *entry = (*entry).max(row);
                                    }
                                }
                            }
                        }
                    }
                }
                OP_COPY_OBJECT if iv.words.len() >= 4 => {
                    let res_id = iv.words[2];
                    let src_id = iv.words[3];
                    if global_vars.contains_key(&src_id) {
                        live_vars.insert(src_id);
                    }
                    if let Some(&r) = ptr_root_var.get(&src_id) {
                        ptr_root_var.insert(res_id, r);
                    }
                    if let Some(&tv) = id_to_tex_var.get(&src_id) {
                        id_to_tex_var.insert(res_id, tv);
                    }
                    if let Some(&sv) = id_to_smp_var.get(&src_id) {
                        id_to_smp_var.insert(res_id, sv);
                    }
                }
                OP_SAMPLED_IMAGE if iv.words.len() >= 5 => {
                    if let Some(&tv) = id_to_tex_var.get(&iv.words[3]) {
                        id_to_tex_var.insert(iv.words[2], tv);
                    }
                    if let Some(&sv) = id_to_smp_var.get(&iv.words[4]) {
                        id_to_smp_var.insert(iv.words[2], sv);
                    }
                }
                OP_IMAGE_SAMPLE_IMPLICIT_LOD
                | OP_IMAGE_SAMPLE_EXPLICIT_LOD
                | OP_IMAGE_SAMPLE_PROJ_IMPLICIT_LOD
                | OP_IMAGE_SAMPLE_PROJ_EXPLICIT_LOD
                    if iv.words.len() >= 5 =>
                {
                    let si_id = iv.words[3];
                    if let (Some(&tv_id), Some(&sv_id)) =
                        (id_to_tex_var.get(&si_id), id_to_smp_var.get(&si_id))
                    {
                        let tv = &global_vars[&tv_id];
                        let tpt = types.get(&tv.pointee_type_id)?;
                        let img_t = if tpt.kind == TypeKind::SampledImage {
                            types.get(&tpt.elem_id)
                        } else if tpt.kind == TypeKind::Image {
                            Some(tpt)
                        } else {
                            None
                        };
                        if let Some(it) = img_t
                            && it.image_dim != 5
                            && it.image_ms == 0
                            && types
                                .get(&it.elem_id)
                                .is_some_and(|e| e.kind == TypeKind::Float && e.width == 32)
                        {
                            border_used_smp_vars.insert(sv_id);
                        }
                    }
                }
                OP_STORE if iv.words.len() >= 3 => {
                    let ptr_id = iv.words[1];
                    let root_id = ptr_root_var.get(&ptr_id).copied().unwrap_or(ptr_id);
                    if let Some(gv) = global_vars.get(&root_id) {
                        live_vars.insert(root_id);
                        if gv.storage_class == SC_STORAGE_BUFFER
                            || (gv.storage_class == SC_UNIFORM
                                && types
                                    .get(&gv.pointee_type_id)
                                    .is_some_and(|t| t.is_buffer_block))
                        {
                            sbuf_written.insert(root_id);
                        }
                    }
                }
                OP_ATOMIC_STORE if iv.words.len() >= 5 => {
                    let ptr_id = iv.words[1];
                    let root_id = ptr_root_var.get(&ptr_id).copied().unwrap_or(ptr_id);
                    if global_vars.contains_key(&root_id) {
                        live_vars.insert(root_id);
                        sbuf_written.insert(root_id);
                    }
                }
                OP_ATOMIC_LOAD..=OP_ATOMIC_XOR | OP_IMAGE_TEXEL_POINTER if iv.words.len() >= 4 => {
                    let ptr_id = iv.words[3];
                    let root_id = ptr_root_var.get(&ptr_id).copied().unwrap_or(ptr_id);
                    if global_vars.contains_key(&root_id) {
                        live_vars.insert(root_id);
                        if iv.op != OP_ATOMIC_LOAD && iv.op != OP_IMAGE_TEXEL_POINTER {
                            sbuf_written.insert(root_id);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    if sbuf_or_cbuf_in_call {
        return None;
    }

    // Classify globals
    let mut inputs: Vec<&SpvVar> = Vec::new();
    let mut outputs: Vec<&SpvVar> = Vec::new();
    let mut resources: Vec<&SpvVar> = Vec::new();
    let mut has_frag_coord = false;
    let mut has_sample_mask_out = false;
    let mut has_primitive_id_in = false;
    let mut has_depth_out = false;

    for vid in &global_var_order {
        let v = &global_vars[vid];
        match v.storage_class {
            SC_PUSH_CONSTANT => return None,
            SC_INPUT => {
                if v.builtin == BI_FRAG_COORD {
                    has_frag_coord = true;
                } else if v.builtin == BI_PRIMITIVE_ID {
                    has_primitive_id_in = true;
                } else if v.builtin == BI_HELPER_INVOCATION {
                    // supported
                } else if (4416..=4420).contains(&v.builtin) {
                    // Subgroup mask builtins
                } else {
                    inputs.push(v);
                }
            }
            SC_OUTPUT => {
                if let Some(d) = decos.get(&v.pointee_type_id) {
                    for &mb in d.member_builtins.values() {
                        if matches!(
                            mb,
                            BI_LAYER | BI_VIEWPORT_INDEX | BI_CLIP_DISTANCE | BI_VIEWPORT_MASK_NV
                        ) {
                            return None;
                        }
                    }
                }
                if v.builtin == BI_SAMPLE_MASK {
                    has_sample_mask_out = true;
                } else if v.builtin == BI_FRAG_DEPTH {
                    has_depth_out = true;
                } else if matches!(
                    v.builtin,
                    BI_LAYER | BI_VIEWPORT_INDEX | BI_CLIP_DISTANCE | BI_VIEWPORT_MASK_NV
                ) {
                    return None;
                }
                outputs.push(v);
            }
            SC_UNIFORM | SC_STORAGE_BUFFER | SC_UNIFORM_CONSTANT if live_vars.contains(&v.id) => {
                if v.set != 0 {
                    return None;
                }
                resources.push(v);
            }
            _ => {}
        }
    }

    // discard_late (blend.rs, #4235): single-exit PS with discard and outputs must go through MSL so
    // discard_late can defer post-discard output writes (if unchanged, try_emit_air_for_shader still emits AIR).
    if stage == "ps" && has_discard && !outputs.is_empty() {
        return None;
    }

    // VS guards: bail on `[[stage_in]]` inputs (would emit `refl["pull"]`) and generic outputs alongside `gl_Position` (would emit `raster["screen"]`)
    let vertex_inputs_arr: Vec<J> = Vec::new();
    if stage == "vs" {
        if !sbuf_written.is_empty() {
            return None;
        }
        // `finish` gives a vertex shader that writes a position its bias-clamp depth library (`<key>_bd`, the reflection's `bias_depth`), which is compiled
        // from the Metal source this path never makes
        if outputs.iter().any(|v| {
            v.builtin == BI_POSITION
                || decos
                    .get(&v.pointee_type_id)
                    .is_some_and(|d| d.member_builtins.values().any(|&b| b == BI_POSITION))
        }) {
            return None;
        }
        if inputs.iter().any(|v| v.builtin < 0) {
            return None;
        }
        if outputs.iter().any(|v| {
            v.builtin < 0
                && decos
                    .get(&v.pointee_type_id)
                    .is_none_or(|d| d.member_builtins.is_empty())
        }) {
            return None;
        }
    }

    // Sort resources in set 0 identically to spv_to_air.cpp (`res_cat`, `binding`, `id`)
    let res_as = |rv: &SpvVar| -> u8 {
        if rv.storage_class == SC_STORAGE_BUFFER {
            return 1;
        }
        if rv.storage_class == SC_UNIFORM
            && types
                .get(&rv.pointee_type_id)
                .is_some_and(|t| t.is_buffer_block)
        {
            return 1;
        }
        2
    };
    resources.sort_by_key(|rv| {
        let cat = if rv.storage_class == SC_UNIFORM_CONSTANT {
            2u8
        } else if res_as(rv) == 1 {
            1u8
        } else {
            0u8
        };
        (cat, rv.binding, rv.id)
    });

    // Check for any writable SSBO (if present on PS with explicit early_fragment_tests, bail conservatively)
    let has_writable_ssbo = resources
        .iter()
        .any(|rv| res_as(rv) == 1 && !rv.non_writable)
        || !sbuf_written.is_empty();
    if stage == "ps" && has_writable_ssbo && spv_early_fragment_tests {
        return None;
    }

    let has_any_live_image = resources.iter().any(|rv| {
        types
            .get(&rv.pointee_type_id)
            .is_some_and(|t| matches!(t.kind, TypeKind::Image | TypeKind::SampledImage))
    });
    let has_any_live_texture2d_float = resources.iter().any(|rv| {
        let Some(t) = types.get(&rv.pointee_type_id) else {
            return false;
        };
        let img_t = match t.kind {
            TypeKind::Image => Some(t),
            TypeKind::SampledImage => types.get(&t.elem_id),
            _ => None,
        };
        img_t.is_some_and(|it| image_msl_type(&types, it).as_deref() == Some("texture2d<float>"))
    });
    if stage == "ps" && has_sample_mask_out {
        return None;
    }
    if stage == "ps" && !ctx.lazy_variants && has_any_live_texture2d_float {
        return None;
    }
    if stage == "ps" && has_frag_coord && (has_any_live_image || !ctx.lazy_variants) {
        // Avoid `dm_zsnap` or `fetch::fold` complexity on direct path
        return None;
    }

    // Check descriptor arrays (bail conservatively)
    for rv in &resources {
        let pt = types.get(&rv.pointee_type_id)?;
        if pt.kind == TypeKind::Array {
            return None;
        }
    }

    // Build bindings list (`spvDescriptorSetBuffer0` layout matching spv_to_air.cpp + reflect.rs)
    let mut sbufs_json: Vec<&Value> = res
        .get("sbufs")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().collect())
        .unwrap_or_default();
    sbufs_json.sort_by_key(|b| jint(b, "binding").unwrap_or(0));

    let mut binds: Vec<J> = Vec::new();
    let mut aid: u32 = 0;
    let mut pending_border_twins: Vec<(String, J)> = Vec::new();
    let mut cbuf_regs_for_meta: Vec<(u32, i64, String)> = Vec::new();
    let mut unwritten_sbuf_regs: Vec<i64> = Vec::new();

    for rv in &resources {
        let pt = types.get(&rv.pointee_type_id)?;
        // SPIRV-Cross names a buffer's type after its struct: `_<id>` when the struct has no name, as the translator leaves it (a named one would be
        // written under a name of SPIRV-Cross's choosing)
        if rv.storage_class != SC_UNIFORM_CONSTANT && names.contains_key(&rv.pointee_type_id) {
            return None;
        }
        if rv.storage_class == SC_UNIFORM_CONSTANT {
            match pt.kind {
                TypeKind::Image => {
                    if (rv.name.contains("_i") && !rv.name.starts_with("fp_"))
                        || reflected_otherwise(&rv.name)
                    {
                        return None;
                    }
                    let msl_ty = image_msl_type(&types, pt)?;
                    let mut e = J::obj()
                        .with("msl_name", rv.name.as_str())
                        .with("msl_type", msl_ty)
                        .with("arg_id", i64::from(aid));
                    if let Some((ut, us)) = decode_ubo_tex(&rv.name) {
                        apply_ubo_tex_samp(&mut e, ut, us, false, false);
                    } else if let Some((t_reg, _, _)) = decode_tex(&rv.name) {
                        e.set("kind", abi::KIND_TEX);
                        e.set("reg", t_reg);
                    } else {
                        return None;
                    }
                    binds.push(e);
                    aid += 1;
                }
                TypeKind::Sampler => {
                    let mut e = J::obj()
                        .with("msl_name", rv.name.as_str())
                        .with("msl_type", "sampler")
                        .with("arg_id", i64::from(aid));
                    let base_nm = rv.name.strip_suffix("Smplr").unwrap_or(&rv.name);
                    if let Some((texture, (r, o))) = decode_ubo_samp_id(base_nm) {
                        e.set("kind", abi::KIND_SAMP_UBO);
                        e.set("reg", r);
                        e.set("off", o);
                        e.set("raw_id", true);
                        if let Some((tr, to)) = texture {
                            e.set("sreg", tr);
                            e.set("soff", to);
                        }
                    } else if let Some((ut, us)) = decode_ubo_tex(base_nm) {
                        apply_ubo_tex_samp(&mut e, ut, us, true, false);
                    } else if let Some((t, s, tyc)) = decode_tex(base_nm) {
                        // as reflect() (nxnative c01f2964): a type-0 handle with only a c2 sampler slot is that sampler
                        let c2_samp =
                            tyc == 0 && t.is_none() && s.is_some_and(|s| s < abi::C2_SEP_SLOTS);
                        apply_tex_samp(&mut e, base_nm, t, s, if c2_samp { 1 } else { tyc });
                    } else {
                        return None;
                    }
                    if border_used_smp_vars.contains(&rv.id) && pending_border_twins.len() < 32 {
                        pending_border_twins
                            .push((format!("{}{}", rv.name, abi::BORDER_TWIN), e.clone()));
                    }
                    binds.push(e);
                    aid += 1;
                }
                TypeKind::SampledImage => {
                    let img_t = types.get(&pt.elem_id)?;
                    let msl_ty = image_msl_type(&types, img_t)?;
                    let mut te = J::obj()
                        .with("msl_name", rv.name.as_str())
                        .with("msl_type", msl_ty)
                        .with("arg_id", i64::from(aid));
                    let mut se = J::obj()
                        .with("msl_name", format!("{}Smplr", rv.name))
                        .with("msl_type", "sampler")
                        .with("arg_id", i64::from(aid + 1));

                    // the sampler half of a combined one is also read otherwise when only the sampler ID is in a uniform buffer
                    if reflected_otherwise(&rv.name) || decode_ubo_samp_id(&rv.name).is_some() {
                        return None;
                    }
                    if let Some((ut, us)) = decode_ubo_tex(&rv.name) {
                        apply_ubo_tex_samp(&mut te, ut, us, false, false);
                        apply_ubo_tex_samp(&mut se, ut, us, true, false);
                    } else if let Some((t, s, tyc)) = decode_tex(&rv.name) {
                        te.set("kind", abi::KIND_TEX);
                        te.set("reg", t);
                        apply_tex_samp(&mut se, &rv.name, t, s, tyc);
                    } else {
                        return None;
                    }
                    if border_used_smp_vars.contains(&rv.id) && pending_border_twins.len() < 32 {
                        pending_border_twins
                            .push((format!("{}Smplr{}", rv.name, abi::BORDER_TWIN), se.clone()));
                    }
                    binds.push(te);
                    binds.push(se);
                    aid += 2;
                }
                _ => return None,
            }
            continue;
        }

        if res_as(rv) == 1 {
            // SSBO
            let s_idx = is_s_bank_name(&rv.name)?;
            let b = usize::try_from(s_idx)
                .ok()
                .and_then(|i| sbufs_json.get(i).copied());
            let cb_slot = b.and_then(|x| jint(x, "cb_slot"));
            let cb_off = b.and_then(|x| jint(x, "cb_offset"));
            let flags = b.and_then(|x| jint(x, "flags")).unwrap_or(0);
            let rw = b.is_some() && (flags & 1 != 0);
            if stage == "vs" && rw {
                return None;
            }
            // every buffer is `const` when the module writes none, whatever its NonWritable decoration says
            let ty_prefix = if sbuf_written.is_empty() {
                "const device"
            } else {
                "device"
            };
            let mut e = J::obj()
                .with("msl_name", rv.name.as_str())
                .with("msl_type", format!("{ty_prefix} _{}*", rv.pointee_type_id))
                .with("arg_id", i64::from(aid))
                .with("index", s_idx);
            let off = if cb_slot == Some(0) {
                cb_off.map(|o| o * 4)
            } else {
                None
            };
            let base = ssbo_base(stage);
            if stage == "cs"
                && off.is_some_and(|o| {
                    (abi::C0_CS_UBO..abi::C0_CS_UBO + abi::C0_ROW * abi::C0_CS_UBO_SLOTS)
                        .contains(&o)
                        && (o - abi::C0_CS_UBO) % abi::C0_ROW == 0
                })
            {
                e.set("kind", abi::KIND_UBO_PTR);
                e.set("reg", (off.unwrap() - abi::C0_CS_UBO) / abi::C0_ROW);
            } else if cb_slot == Some(abi::PUSH_BANK) {
                e.set("kind", abi::KIND_SBUF_PUSH);
                e.set("off", cb_off.unwrap_or(0) * 4);
            } else if cb_slot.is_some_and(|s| s >= 3) {
                e.set("kind", abi::KIND_SBUF_UBO);
                e.set("reg", cb_slot.unwrap() - 3);
                e.set("off", cb_off.unwrap_or(0) * 4);
            } else {
                let reg = match (off, base) {
                    (Some(o), Some(bs))
                        if 0 <= o - bs
                            && o - bs < abi::C0_ROW * abi::C0_SSBO_SLOTS
                            && (o - bs) % abi::C0_ROW == 0 =>
                    {
                        let r = (o - bs) / abi::C0_ROW;
                        if !sbuf_written.contains(&rv.id) {
                            unwritten_sbuf_regs.push(r);
                        }
                        J::Int(r)
                    }
                    _ => J::Null,
                };
                e.set("kind", abi::KIND_SBUF);
                e.set("reg", reg);
            }
            e.set("rw", rw);
            binds.push(e);
            aid += 1;
        } else {
            // UBO / cbuf / c1 / fp_c0 / fp_c2
            let mut e = J::obj()
                .with("msl_name", rv.name.as_str())
                .with("msl_type", format!("constant _{}*", rv.pointee_type_id))
                .with("arg_id", i64::from(aid));
            if let Some(bank) = is_c_bank_name(&rv.name) {
                if (3..=16).contains(&bank) {
                    let reg = bank - 3;
                    let fixed = res
                        .get("cbufs")
                        .and_then(|v| v.as_array())
                        .and_then(|a| a.iter().find(|b| jint(b, "slot") == Some(bank)))
                        .and_then(|b| jint(b, "fixed"))
                        .unwrap_or(0);
                    e.set("kind", abi::KIND_CBUF);
                    e.set("reg", reg);
                    e.set("fixed", fixed);
                    let bytes = cbuf_meta_bytes(cbuf_max_row.get(&rv.id).copied());
                    if bytes < 65536 {
                        cbuf_regs_for_meta.push((rv.id, reg, format!("{reg}:{bytes}")));
                    }
                } else if bank == 1 {
                    e.set("kind", abi::KIND_C1);
                    e.set("bank", 1);
                } else if bank == 0 {
                    e.set("kind", abi::KIND_DRVCB);
                    e.set("bank", 0);
                } else if bank == 2 {
                    e.set("kind", abi::KIND_DRVCB);
                    e.set("bank", 2);
                } else {
                    return None;
                }
            } else if rv.name == "fp_c0" {
                e.set("kind", abi::KIND_DRVCB);
                e.set("bank", 0);
            } else if rv.name == "fp_c2" {
                e.set("kind", abi::KIND_DRVCB);
                e.set("bank", 2);
            } else {
                return None;
            }
            binds.push(e);
            aid += 1;
        }
    }

    let border_needed = !pending_border_twins.is_empty();
    if border_needed {
        for (bit_idx, (twin_name, src_bind)) in pending_border_twins.into_iter().enumerate() {
            let mut be = J::obj()
                .with("msl_name", twin_name)
                .with("msl_type", "sampler")
                .with("arg_id", i64::from(aid))
                .with("border_bit", bit_idx as i64);
            for fk in ["kind", "reg", "off", "sreg", "soff", "raw_id"] {
                if let Some(v) = src_bind.get(fk) {
                    be.set(fk, v.clone());
                }
            }
            binds.push(be);
            aid += 1;
        }
        binds.push(
            J::obj()
                .with("msl_name", abi::BORDER_MEMBER)
                .with("msl_type", "constant dm_border_t*")
                .with("arg_id", i64::from(aid))
                .with("kind", abi::KIND_BORDER),
        );
        aid += 1;
    }

    // drv_reads & drv_unfillable
    let mut dr = J::obj();
    for bank in [0usize, 2usize] {
        if !drv_offs[bank].is_empty() {
            dr.set(
                &bank.to_string(),
                J::obj()
                    .with(
                        "vec4_offsets",
                        J::Arr(drv_offs[bank].iter().map(|&x| J::Int(x)).collect()),
                    )
                    .with("dynamic", false),
            );
        }
    }
    let drv_unfillable: Vec<J> = unfillable(&dr, stage).into_iter().map(J::Str).collect();

    // PS outputs -> ps_locs, raster facts, blend_zero, fs_uint (main0_u), alpha/logic (main0_a/main0_l -> _bx)
    let mut ps_locs = BTreeSet::new();
    let mut colors_set: BTreeSet<i64> = BTreeSet::new();
    let mut float_colors: i64 = 0;
    let mut uint_colors: i64 = 0;
    let mut sint_colors: i64 = 0;
    let mut has_any_float4_color = false;
    let mut has_float4_color_0 = false;
    let mut typed_cols: BTreeMap<u32, (String, u32)> = BTreeMap::new(); // color -> (scalar_kind, width)

    if stage == "ps" {
        for v in &inputs {
            if v.location >= 0 {
                ps_locs.insert(v.location as u32);
            }
        }
        for v in &outputs {
            if v.builtin >= 0 || v.location < 0 {
                continue;
            }
            let c = v.location;
            if !(0..=7).contains(&c) {
                return None;
            }
            colors_set.insert(i64::from(c));
            let pt = types.get(&v.pointee_type_id)?;
            let elem_t = if pt.kind == TypeKind::Vector {
                types.get(&pt.elem_id)?
            } else {
                pt
            };
            if !matches!(elem_t.kind, TypeKind::Float | TypeKind::Int) || elem_t.width != 32 {
                return None;
            }
            let ty_name = msl_scalar_type_name(&types, v.pointee_type_id)?;
            let width = if pt.kind == TypeKind::Vector {
                pt.count
            } else {
                1
            };
            let (base_k, mask_bit) = if ty_name.starts_with("float") {
                if ty_name == "float4" {
                    has_any_float4_color = true;
                    if c == 0 {
                        has_float4_color_0 = true;
                    }
                }
                (&mut float_colors, "float")
            } else if ty_name.starts_with("uint") {
                (&mut uint_colors, "uint")
            } else {
                (&mut sint_colors, "int")
            };
            *base_k |= 1i64 << c;
            typed_cols.insert(c as u32, (mask_bit.to_string(), width));
        }
    }

    let enable_blend_zero = stage == "ps" && has_any_float4_color;
    let fs_uint = stage == "ps" && (!typed_cols.is_empty() || has_depth_out);
    if stage == "ps" && fs_uint && has_any_live_texture2d_float {
        return None;
    }
    let typed_dual = fs_uint
        && matches!((typed_cols.get(&0), typed_cols.get(&1)), (Some(a), Some(b)) if a.1 == b.1);
    let typed_alpha = fs_uint && has_float4_color_0;
    let typed_logic = fs_uint && !typed_cols.is_empty();
    let typed_depth = fs_uint && has_depth_out;

    let mut bx_mask: u8 = 0;
    if stage == "ps" && !(ctx.lazy_variants && !fs_uint) {
        if has_float4_color_0 {
            bx_mask |= 0x01; // main0_a
        }
        if !fs_uint && !typed_cols.is_empty() {
            bx_mask |= 0x02; // main0_l
        }
        if fs_uint {
            bx_mask |= 0x04; // main0_u
            if typed_alpha {
                bx_mask |= 0x08;
            }
            if typed_logic {
                bx_mask |= 0x10;
            }
            if typed_dual {
                bx_mask |= 0x20;
            }
            if typed_depth {
                bx_mask |= 0x40;
            }
        }
    }
    let has_bx = bx_mask != 0;

    // c1 unproven check
    let c1_span = ((c1.len() as i64 + 255) / 256) * 256 + 256;
    let c1_unproven = match c1_max_row {
        Some(max_r) => max_r < 0 || (max_r + 1).saturating_mul(16) > c1_span,
        None => false,
    };

    // cb_extent tokens (`reg:bytes` sorted by reg, then `s<reg>` sorted by reg)
    let cb_tokens = if need_tables
        && binds.iter().any(|b| {
            matches!(
                b.get("kind").and_then(|k| k.as_str()),
                Some(abi::KIND_CBUF | abi::KIND_SBUF)
            )
        }) {
        cbuf_regs_for_meta.sort_by_key(|x| x.1);
        unwritten_sbuf_regs.sort();
        unwritten_sbuf_regs.dedup();
        let mut parts: Vec<String> = cbuf_regs_for_meta.into_iter().map(|x| x.2).collect();
        parts.extend(unwritten_sbuf_regs.into_iter().map(|r| format!("s{r}")));
        if parts.is_empty() {
            None
        } else {
            Some(parts.join(" "))
        }
    } else {
        None
    };

    // Build reflection JSON matching `finish_with_mem` + `finalize`
    let msl_entry_kind = match stage {
        "vs" => "vertex",
        "ps" => "fragment",
        "cs" => "kernel",
        _ => return None,
    };
    let local: Option<Vec<i64>> = spv_local_size.map(|a| a.to_vec()).or_else(|| {
        job.get("local")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_i64()).collect())
    });

    let mut refl = ctx
        .refl_names(key, &source)
        .with("stage", stage)
        .with("entry", "main0")
        .with("msl_entry_kind", msl_entry_kind);

    if stage == "vs" {
        refl.set("entry_z", "main0_z");
        refl.set("entry_geometry_capture", "main0_gs");
    }
    if fs_uint {
        refl.set("entry_u", "main0_u");
        if typed_alpha {
            refl.set("entry_u_alpha", true);
        }
        if typed_logic {
            refl.set("entry_u_logic", true);
        }
        if typed_dual {
            refl.set("entry_u_dual", true);
        }
        if typed_depth {
            refl.set("entry_u_depth", true);
        }
    }
    if enable_blend_zero {
        refl.set("blend_zero", true);
    }

    refl.set(
        "threadgroup_size",
        match &local {
            Some(l) => J::Arr(l.iter().map(|x| J::Int(*x)).collect()),
            None => J::Null,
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
    refl.set("drv_reads", dr);
    refl.set("drv_unfillable", J::Arr(drv_unfillable));
    refl.set("bindings", J::Arr(binds.clone()));
    refl.set("vertex_inputs", J::Arr(vertex_inputs_arr));

    let raster = match stage {
        "ps" => {
            let omap = if code.len() >= 0x50 {
                J::Int(i64::from(u32::from_le_bytes([
                    code[72], code[73], code[74], code[75],
                ])))
            } else {
                J::Null
            };
            J::obj()
                .with("discard", i64::from(has_discard))
                .with("sample_mask", i64::from(has_sample_mask_out))
                .with("primitive_id", i64::from(has_primitive_id_in))
                // Reflect OpExecutionMode EarlyFragmentTests so raster.early_z matches early_fragment_tests
                .with("early_z", i64::from(spv_early_fragment_tests))
                .with("writes_depth", i64::from(has_depth_out))
                .with(
                    "colors",
                    J::Arr(colors_set.into_iter().map(J::Int).collect()),
                )
                .with("float_colors", float_colors)
                .with("uint_colors", uint_colors)
                .with("sint_colors", sint_colors)
                .with("omap", omap)
        }
        "vs" => J::obj()
            .with("pos_attr", -1)
            .with("screen", J::Arr(Vec::new())),
        _ => J::obj(),
    };
    let vs_pad_locs: Vec<u32> = if stage == "vs"
        && let Some(pl) = partner_locs
        && !pl.is_empty()
    {
        let mut declared = BTreeSet::new();
        for v in &outputs {
            if v.builtin < 0 && v.location >= 0 {
                declared.insert(v.location as u32);
            }
        }
        pl.iter()
            .copied()
            .filter(|loc| !declared.contains(loc))
            .collect()
    } else {
        Vec::new()
    };
    refl.set("raster", raster);
    refl.set(
        "vs_pad",
        J::Arr(vs_pad_locs.iter().map(|&x| J::Int(i64::from(x))).collect()),
    );

    // Side metadata for PS (_bx)
    if (bx_mask & 0x01) != 0 {
        refl.set(
            "alpha",
            J::obj().with("entries", J::Arr(vec![J::from("main0_a")])),
        );
    }
    if (bx_mask & 0x02) != 0 {
        refl.set(
            "logic",
            J::obj().with("entries", J::Arr(vec![J::from("main0_l")])),
        );
    }
    if fs_uint && has_bx {
        refl.set("entry_u_side", true);
    }

    let refl_val = refl.to_value();
    let mut w = refl;
    w.set("chain_metal", ctx.opts.chain_metal.as_str());
    w.set("chain_compiler", ctx.opts.chain_compiler.as_str());
    let json_bytes = w.dump().into_bytes();

    let argbuf0_layout: Vec<DirectArgSlot> = binds
        .iter()
        .filter_map(|b| {
            let name = b.get("msl_name").and_then(|v| v.as_str())?.to_string();
            let arg_id = b.get("arg_id").and_then(|v| v.as_i64())? as u32;
            Some(DirectArgSlot { name, arg_id, n: 0 })
        })
        .collect();
    let expected_argbuf0_slots = Some(aid);

    Some(DirectAirPlan {
        stage: stage.to_string(),
        spv: spv_cow.into_owned(),
        refl: refl_val,
        json_bytes,
        ps_locs,
        c1_unproven,
        cb_tokens,
        flags: DirectAirFlags {
            enable_border_emu: border_needed,
            enable_blend_zero,
            emit_ps_early_variant: false,
            early_fragment_tests: stage == "ps" && spv_early_fragment_tests,
            emit_vs_depth_variants: stage == "vs",
            rewrite_vp_base_instance: stage == "vs",
            vs_pad_locs,
            // never set here: CS loops bail above (no `loop_sites` in this path's reflection)
            enable_loop_guard: false,
            expected_argbuf0_slots,
            argbuf0_layout,
            has_bx,
            bx_mask,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cbuf_row_at_i64_max_saturates_its_byte_count() {
        assert_eq!(cbuf_meta_bytes(Some(i64::MAX)), i64::MAX);
        assert_eq!(cbuf_meta_bytes(Some(1 << 59)), i64::MAX);
        assert_eq!(cbuf_meta_bytes(Some(3)), 64);
        assert_eq!(cbuf_meta_bytes(Some(-1)), 0);
        assert_eq!(cbuf_meta_bytes(None), 0);
    }
    use crate::finish::Options;

    fn test_ctx(key: &str) -> Ctx {
        Ctx::from_tables(
            "test-chain",
            Options::ios_source_mode(false),
            &format!("pack\tidx\tstage\tkey\tpc\ngame.bin\t0\tvs\t{key}\tfrag\n"),
            "",
            &[],
            "",
        )
    }

    fn push_str_words(out: &mut Vec<u32>, s: &str) {
        let mut bytes = s.as_bytes().to_vec();
        bytes.push(0);
        while !bytes.len().is_multiple_of(4) {
            bytes.push(0);
        }
        for c in bytes.as_chunks::<4>().0 {
            out.push(u32::from_le_bytes([c[0], c[1], c[2], c[3]]));
        }
    }

    fn insn(op: u16, operands: &[u32]) -> Vec<u32> {
        let wc = (1 + operands.len()) as u32;
        let mut v = Vec::with_capacity(wc as usize);
        v.push((wc << 16) | u32::from(op));
        v.extend_from_slice(operands);
        v
    }

    fn spv_bytes(bound: u32, body: &[u32]) -> Vec<u8> {
        let mut words = vec![0x0723_0203, 0x0001_0000, 0, bound, 0];
        words.extend_from_slice(body);
        words.iter().flat_map(|w| w.to_le_bytes()).collect()
    }

    fn op_name_words(id: u32, name: &str) -> Vec<u32> {
        let mut ops = vec![id];
        push_str_words(&mut ops, name);
        insn(OP_NAME, &ops)
    }

    fn minimal_ps_spv(extra_op: Option<u16>, frag_coord: bool) -> Vec<u8> {
        // IDs: 1=main, 2=void, 3=fn_ty, 4=f32, 5=v4f32, 6=ptr_out_v4, 7=out_var,
        // 8=label, 9=ubo_struct, 10=ptr_ubo, 11=ubo_var, 12=u32, 13=c0,
        // 14=ptr_f32_ubo, 15=arr_v4, 16=ptr_v4_ubo, 17=v4_zero, 18=frag_coord_ptr, 19=frag_coord_var
        let mut b = Vec::new();
        b.extend(insn(OP_ENTRY_POINT, &[4, 1, 0x6E69_616D, 0])); // Fragment, "main"
        b.extend(op_name_words(7, "m_0"));
        b.extend(op_name_words(11, "fp_c3"));
        b.extend(insn(OP_DECORATE, &[7, DEC_LOCATION, 0]));
        b.extend(insn(OP_DECORATE, &[11, DEC_DESCRIPTOR_SET, 0]));
        b.extend(insn(OP_DECORATE, &[11, DEC_BINDING, 0]));
        if frag_coord {
            b.extend(insn(OP_DECORATE, &[19, DEC_BUILTIN, BI_FRAG_COORD as u32]));
        }
        b.extend(insn(OP_TYPE_VOID, &[2]));
        b.extend(insn(21 /* OpTypeInt */, &[12, 32, 0]));
        b.extend(insn(OP_TYPE_FLOAT, &[4, 32]));
        b.extend(insn(OP_TYPE_VECTOR, &[5, 4, 4]));
        b.extend(insn(OP_TYPE_POINTER, &[6, SC_OUTPUT, 5]));
        b.extend(insn(OP_CONSTANT, &[12, 13, 0]));
        b.extend(insn(OP_CONSTANT, &[12, 20, 2])); // row index 2 -> 48 bytes
        b.extend(insn(OP_TYPE_ARRAY, &[15, 5, 20]));
        b.extend(insn(OP_TYPE_STRUCT, &[9, 15]));
        b.extend(insn(OP_TYPE_POINTER, &[10, SC_UNIFORM, 9]));
        b.extend(insn(OP_TYPE_POINTER, &[16, SC_UNIFORM, 5]));
        b.extend(insn(OP_TYPE_POINTER, &[18, SC_INPUT, 5]));
        b.extend(insn(33 /* OpTypeFunction */, &[3, 2]));
        b.extend(insn(OP_VARIABLE, &[6, 7, SC_OUTPUT]));
        b.extend(insn(OP_VARIABLE, &[10, 11, SC_UNIFORM]));
        if frag_coord {
            b.extend(insn(OP_VARIABLE, &[18, 19, SC_INPUT]));
        }
        b.extend(insn(OP_FUNCTION, &[2, 1, 0, 3]));
        b.extend(insn(248 /* OpLabel */, &[8]));
        b.extend(insn(OP_ACCESS_CHAIN, &[16, 17, 11, 13, 20]));
        if let Some(op) = extra_op {
            b.extend(insn(op, &[4, 21, 13]));
        }
        b.extend(insn(253 /* OpReturn */, &[]));
        b.extend(insn(OP_FUNCTION_END, &[]));
        spv_bytes(24, &b)
    }

    #[test]
    fn direct_ps_plan_emits_expected_refl_cb_and_bx_flags() {
        let key = "0123456789abcdef";
        let ctx = test_ctx(key);
        let spv = minimal_ps_spv(None, false);
        let job = serde_json::json!({ "stage": "ps" });
        let res = br#"{"cbufs":[{"slot":3,"fixed":1}],"notes":[]}"#;
        let code = vec![0u8; 0x50];
        let plan = try_direct_air_plan(&ctx, key, &job, &[0u8; 16], &spv, res, &code, true)
            .expect("eligible PS should succeed");

        assert_eq!(plan.stage, "ps");
        assert!(!plan.c1_unproven);
        assert_eq!(plan.cb_tokens.as_deref(), Some("0:48"));
        assert!(plan.flags.enable_blend_zero);
        assert!(plan.flags.has_bx);
        assert_eq!(plan.flags.bx_mask, 0x01 | 0x04 | 0x08 | 0x10);
        assert_eq!(plan.refl.get("logic"), None);
        assert_eq!(plan.flags.expected_argbuf0_slots, Some(1));
        assert_eq!(plan.refl["entry_u"], "main0_u");
        assert_eq!(plan.refl["blend_zero"], true);
        assert_eq!(plan.refl["raster"]["float_colors"], 1);
        assert_eq!(plan.refl["bindings"][0]["kind"], "cbuf");
        assert_eq!(plan.refl["bindings"][0]["fixed"], 1);
    }

    #[test]
    fn direct_bails_on_subgroup_metalwa_and_cs_loop() {
        let key = "0123456789abcdef";
        let ctx = test_ctx(key);
        let spv_sub = minimal_ps_spv(Some(339 /* OpGroupNonUniformAll */), false);
        let job_ps = serde_json::json!({ "stage": "ps" });
        let res = br#"{"notes":[]}"#;
        assert!(try_direct_air_plan(&ctx, key, &job_ps, &[], &spv_sub, res, &[], true).is_none());

        // CS with OpLoopMerge bails: the guard needs `loop_sites` in the reflection, which only the MSL path writes
        let mut b = Vec::new();
        b.extend(insn(OP_ENTRY_POINT, &[5, 1, 0x6E69_616D, 0])); // GLCompute
        b.extend(insn(OP_TYPE_VOID, &[2]));
        b.extend(insn(33, &[3, 2]));
        b.extend(insn(OP_FUNCTION, &[2, 1, 0, 3]));
        b.extend(insn(248, &[4]));
        b.extend(insn(OP_LOOP_MERGE, &[5, 4, 0]));
        b.extend(insn(249 /* OpBranch */, &[5]));
        b.extend(insn(248, &[5]));
        b.extend(insn(253, &[]));
        b.extend(insn(OP_FUNCTION_END, &[]));
        let spv_cs = spv_bytes(8, &b);
        let job_cs = serde_json::json!({ "stage": "cs", "local": [32, 1, 1] });
        assert!(try_direct_air_plan(&ctx, key, &job_cs, &[], &spv_cs, res, &[], true).is_none());
    }

    #[test]
    fn direct_ps_border_twins_follow_all_resources_and_float2_omits_blend_zero_and_alpha() {
        let key = "0123456789abcdef";
        let ctx = test_ctx(key);
        // PS with separate 3D texture (fp_t_tcb_0), separate sampler (fp_t_tcb_0Smplr), UBO (fp_c3),
        // OpSampledImage + OpImageSampleImplicitLod, and float2 output at color(0).
        // (2D float textures in PS bail when !lazy_variants so fetch::fold / _bf.metallib are never dropped.)
        // IDs:
        // 1=main, 2=void, 3=fn_ty, 4=f32, 5=v2f32, 6=v4f32, 7=ptr_out_v2, 8=out_var,
        // 9=u32, 10=c0, 11=img_ty, 12=ptr_img, 13=tex_var, 14=smp_ty, 15=ptr_smp, 16=smp_var,
        // 17=si_ty, 18=arr_v4, 19=ubo_st, 20=ptr_ubo, 21=ubo_var,
        // 22=label, 23=ld_img, 24=ld_smp, 25=si_val, 26=coord, 27=sampled
        let mut b = Vec::new();
        b.extend(insn(OP_ENTRY_POINT, &[4, 1, 0x6E69_616D, 0]));
        b.extend(op_name_words(8, "m_0"));
        b.extend(op_name_words(13, "fp_t_tcb_0"));
        b.extend(op_name_words(16, "fp_t_tcb_0Smplr"));
        b.extend(op_name_words(21, "fp_c3"));
        b.extend(insn(OP_DECORATE, &[8, DEC_LOCATION, 0]));
        b.extend(insn(OP_DECORATE, &[21, DEC_DESCRIPTOR_SET, 0]));
        b.extend(insn(OP_DECORATE, &[21, DEC_BINDING, 0]));
        b.extend(insn(OP_DECORATE, &[13, DEC_DESCRIPTOR_SET, 0]));
        b.extend(insn(OP_DECORATE, &[13, DEC_BINDING, 1]));
        b.extend(insn(OP_DECORATE, &[16, DEC_DESCRIPTOR_SET, 0]));
        b.extend(insn(OP_DECORATE, &[16, DEC_BINDING, 2]));
        b.extend(insn(OP_TYPE_VOID, &[2]));
        b.extend(insn(21, &[9, 32, 0]));
        b.extend(insn(OP_TYPE_FLOAT, &[4, 32]));
        b.extend(insn(OP_TYPE_VECTOR, &[5, 4, 2]));
        b.extend(insn(OP_TYPE_VECTOR, &[6, 4, 4]));
        b.extend(insn(OP_TYPE_POINTER, &[7, SC_OUTPUT, 5]));
        b.extend(insn(OP_CONSTANT, &[9, 10, 1]));
        b.extend(insn(OP_TYPE_IMAGE, &[11, 4, 2 /*3D*/, 0, 0, 0, 1, 0]));
        b.extend(insn(OP_TYPE_POINTER, &[12, SC_UNIFORM_CONSTANT, 11]));
        b.extend(insn(OP_TYPE_SAMPLER, &[14]));
        b.extend(insn(OP_TYPE_POINTER, &[15, SC_UNIFORM_CONSTANT, 14]));
        b.extend(insn(OP_TYPE_SAMPLED_IMAGE, &[17, 11]));
        b.extend(insn(OP_TYPE_ARRAY, &[18, 6, 10]));
        b.extend(insn(OP_TYPE_STRUCT, &[19, 18]));
        b.extend(insn(OP_TYPE_POINTER, &[20, SC_UNIFORM, 19]));
        b.extend(insn(33, &[3, 2]));
        b.extend(insn(OP_VARIABLE, &[7, 8, SC_OUTPUT]));
        b.extend(insn(OP_VARIABLE, &[12, 13, SC_UNIFORM_CONSTANT]));
        b.extend(insn(OP_VARIABLE, &[15, 16, SC_UNIFORM_CONSTANT]));
        b.extend(insn(OP_VARIABLE, &[20, 21, SC_UNIFORM]));
        b.extend(insn(43 /* OpConstant */, &[9, 28, 0]));
        b.extend(insn(
            44, /* OpConstantComposite */
            &[6, 26, 10, 10, 10, 10],
        ));
        b.extend(insn(OP_FUNCTION, &[2, 1, 0, 3]));
        b.extend(insn(248, &[22]));
        b.extend(insn(OP_ACCESS_CHAIN, &[20, 29, 21, 28, 28]));
        b.extend(insn(OP_LOAD, &[11, 23, 13]));
        b.extend(insn(OP_LOAD, &[14, 24, 16]));
        b.extend(insn(OP_SAMPLED_IMAGE, &[17, 25, 23, 24]));
        b.extend(insn(OP_IMAGE_SAMPLE_IMPLICIT_LOD, &[6, 27, 25, 26]));
        b.extend(insn(253, &[]));
        b.extend(insn(OP_FUNCTION_END, &[]));
        let spv = spv_bytes(30, &b);

        let job = serde_json::json!({ "stage": "ps" });
        let res = br#"{"cbufs":[{"slot":3,"fixed":0}],"notes":[]}"#;
        let plan = try_direct_air_plan(&ctx, key, &job, &[], &spv, res, &[], true)
            .expect("PS with separate texture+sampler+OpSampledImage should succeed");

        assert!(!plan.flags.enable_blend_zero);
        assert_eq!(plan.refl.get("blend_zero"), None);
        assert_eq!(plan.refl.get("entry_u_alpha"), None);
        assert_eq!(plan.refl["entry_u_logic"], true);
        assert!(plan.flags.enable_border_emu);
        // Order: fp_c3 (id 0), fp_t_tcb_0 (id 1), fp_t_tcb_0Smplr (id 2),
        // then border twin fp_t_tcb_0Smplr_w (id 3), then dm_border (id 4).
        let binds = plan.refl["bindings"].as_array().unwrap();
        assert_eq!(binds.len(), 5);
        assert_eq!(binds[0]["msl_name"], "fp_c3");
        assert_eq!(binds[1]["msl_name"], "fp_t_tcb_0");
        assert_eq!(binds[2]["msl_name"], "fp_t_tcb_0Smplr");
        assert_eq!(binds[3]["msl_name"], "fp_t_tcb_0Smplr_w");
        assert_eq!(binds[3]["arg_id"], 3);
        assert_eq!(binds[3]["border_bit"], 0);
        assert_eq!(binds[4]["msl_name"], "dm_border");
        assert_eq!(binds[4]["msl_type"], "constant dm_border_t*");
        assert_eq!(binds[4]["arg_id"], 4);
    }

    #[test]
    fn direct_ps_bails_on_live_texture2d_float_and_sample_mask_and_half_output() {
        let key = "0123456789abcdef";
        let ctx = test_ctx(key);
        let job = serde_json::json!({ "stage": "ps" });
        let res = br#"{"notes":[]}"#;

        // 1. Live texture2d<float> in PS with !lazy_variants bails so _bf.metallib / refl["fetch"] are not dropped
        let mut b = Vec::new();
        b.extend(insn(OP_ENTRY_POINT, &[4, 1, 0x6E69_616D, 0]));
        b.extend(op_name_words(8, "m_0"));
        b.extend(op_name_words(13, "fp_t_tcb_0"));
        b.extend(insn(OP_DECORATE, &[8, DEC_LOCATION, 0]));
        b.extend(insn(OP_DECORATE, &[13, DEC_DESCRIPTOR_SET, 0]));
        b.extend(insn(OP_DECORATE, &[13, DEC_BINDING, 0]));
        b.extend(insn(OP_TYPE_VOID, &[2]));
        b.extend(insn(OP_TYPE_FLOAT, &[4, 32]));
        b.extend(insn(OP_TYPE_VECTOR, &[6, 4, 4]));
        b.extend(insn(OP_TYPE_POINTER, &[7, SC_OUTPUT, 6]));
        b.extend(insn(OP_TYPE_IMAGE, &[11, 4, 1 /*2D*/, 0, 0, 0, 1, 0]));
        b.extend(insn(OP_TYPE_POINTER, &[12, SC_UNIFORM_CONSTANT, 11]));
        b.extend(insn(33, &[3, 2]));
        b.extend(insn(OP_VARIABLE, &[7, 8, SC_OUTPUT]));
        b.extend(insn(OP_VARIABLE, &[12, 13, SC_UNIFORM_CONSTANT]));
        b.extend(insn(OP_FUNCTION, &[2, 1, 0, 3]));
        b.extend(insn(248, &[14]));
        b.extend(insn(OP_LOAD, &[11, 15, 13]));
        b.extend(insn(253, &[]));
        b.extend(insn(OP_FUNCTION_END, &[]));
        assert!(
            try_direct_air_plan(&ctx, key, &job, &[], &spv_bytes(16, &b), res, &[], true).is_none()
        );

        // 2. PS with SampleMask output bails
        let mut b2 = Vec::new();
        b2.extend(insn(OP_ENTRY_POINT, &[4, 1, 0x6E69_616D, 0]));
        b2.extend(insn(OP_DECORATE, &[7, DEC_BUILTIN, BI_SAMPLE_MASK as u32]));
        b2.extend(insn(OP_TYPE_VOID, &[2]));
        b2.extend(insn(OP_TYPE_INT, &[4, 32, 0]));
        b2.extend(insn(OP_TYPE_POINTER, &[6, SC_OUTPUT, 4]));
        b2.extend(insn(33, &[3, 2]));
        b2.extend(insn(OP_VARIABLE, &[6, 7, SC_OUTPUT]));
        b2.extend(insn(OP_FUNCTION, &[2, 1, 0, 3]));
        b2.extend(insn(248, &[8]));
        b2.extend(insn(253, &[]));
        b2.extend(insn(OP_FUNCTION_END, &[]));
        assert!(
            try_direct_air_plan(&ctx, key, &job, &[], &spv_bytes(9, &b2), res, &[], true).is_none()
        );

        // 3. PS with 16-bit half4 output bails
        let mut b3 = Vec::new();
        b3.extend(insn(OP_ENTRY_POINT, &[4, 1, 0x6E69_616D, 0]));
        b3.extend(insn(OP_DECORATE, &[7, DEC_LOCATION, 0]));
        b3.extend(insn(OP_TYPE_VOID, &[2]));
        b3.extend(insn(OP_TYPE_FLOAT, &[4, 16]));
        b3.extend(insn(OP_TYPE_VECTOR, &[5, 4, 4]));
        b3.extend(insn(OP_TYPE_POINTER, &[6, SC_OUTPUT, 5]));
        b3.extend(insn(33, &[3, 2]));
        b3.extend(insn(OP_VARIABLE, &[6, 7, SC_OUTPUT]));
        b3.extend(insn(OP_FUNCTION, &[2, 1, 0, 3]));
        b3.extend(insn(248, &[8]));
        b3.extend(insn(253, &[]));
        b3.extend(insn(OP_FUNCTION_END, &[]));
        assert!(
            try_direct_air_plan(&ctx, key, &job, &[], &spv_bytes(9, &b3), res, &[], true).is_none()
        );
    }

    #[test]
    fn direct_vs_bails_on_stage_in_and_generic_outputs_and_ps_bails_on_atomic_xor() {
        let key = "0123456789abcdef";
        let ctx = test_ctx(key);
        let job_vs = serde_json::json!({ "stage": "vs" });
        let res = br#"{"notes":[]}"#;

        // VS with [[stage_in]] input bails
        let mut b = Vec::new();
        b.extend(insn(OP_ENTRY_POINT, &[0, 1, 0x6E69_616D, 0]));
        b.extend(insn(OP_DECORATE, &[7, DEC_LOCATION, 0]));
        b.extend(insn(OP_TYPE_VOID, &[2]));
        b.extend(insn(OP_TYPE_FLOAT, &[4, 32]));
        b.extend(insn(OP_TYPE_VECTOR, &[5, 4, 4]));
        b.extend(insn(OP_TYPE_POINTER, &[6, SC_INPUT, 5]));
        b.extend(insn(33, &[3, 2]));
        b.extend(insn(OP_VARIABLE, &[6, 7, SC_INPUT]));
        b.extend(insn(OP_FUNCTION, &[2, 1, 0, 3]));
        b.extend(insn(248, &[8]));
        b.extend(insn(OP_SELECTION_MERGE, &[9, 0]));
        b.extend(insn(249, &[9]));
        b.extend(insn(248, &[9]));
        b.extend(insn(253, &[]));
        b.extend(insn(OP_FUNCTION_END, &[]));
        assert!(
            try_direct_air_plan(&ctx, key, &job_vs, &[], &spv_bytes(10, &b), res, &[], true)
                .is_none()
        );

        // VS with generic output alongside gl_Position bails
        let mut b2 = Vec::new();
        b2.extend(insn(OP_ENTRY_POINT, &[0, 1, 0x6E69_616D, 0]));
        b2.extend(insn(OP_DECORATE, &[7, DEC_LOCATION, 0]));
        b2.extend(insn(OP_TYPE_VOID, &[2]));
        b2.extend(insn(OP_TYPE_FLOAT, &[4, 32]));
        b2.extend(insn(OP_TYPE_VECTOR, &[5, 4, 4]));
        b2.extend(insn(OP_TYPE_POINTER, &[6, SC_OUTPUT, 5]));
        b2.extend(insn(33, &[3, 2]));
        b2.extend(insn(OP_VARIABLE, &[6, 7, SC_OUTPUT]));
        b2.extend(insn(OP_FUNCTION, &[2, 1, 0, 3]));
        b2.extend(insn(248, &[8]));
        b2.extend(insn(OP_SELECTION_MERGE, &[9, 0]));
        b2.extend(insn(249, &[9]));
        b2.extend(insn(248, &[9]));
        b2.extend(insn(253, &[]));
        b2.extend(insn(OP_FUNCTION_END, &[]));
        assert!(
            try_direct_air_plan(&ctx, key, &job_vs, &[], &spv_bytes(10, &b2), res, &[], true)
                .is_none()
        );

        // PS with OP_ATOMIC_XOR (242) bails
        let spv_xor = minimal_ps_spv(Some(242), false);
        let job_ps = serde_json::json!({ "stage": "ps" });
        assert!(try_direct_air_plan(&ctx, key, &job_ps, &[], &spv_xor, res, &[], true).is_none());
    }

    #[test]
    fn direct_ubo_sampler_and_cbuf_unread_extent_match_reflect() {
        let key = "0123456789abcdef";
        let ctx = test_ctx(key);
        let job = serde_json::json!({ "stage": "ps" });
        let res = br#"{"cbufs":[{"slot":3,"fixed":0}],"notes":[]}"#;

        // PS with UBO sampler (different tex/samp UBO slots: fp_t_cb3_10_cb4_20Smplr),
        // const_sampler (fp_t_30004005Smplr), and an unread cbuf (fp_c3) accessed via 2-idx?
        // Actually test unread cbuf via OpCopyObject (not OpAccessChain) -> cb_tokens = "0:0"
        let mut b = Vec::new();
        b.extend(insn(OP_ENTRY_POINT, &[4, 1, 0x6E69_616D, 0]));
        b.extend(op_name_words(8, "m_0"));
        b.extend(op_name_words(11, "fp_c3"));
        b.extend(op_name_words(14, "fp_t_cb327683_1000004005Smplr"));
        b.extend(op_name_words(17, "fp_t_tcb_30004005Smplr"));
        b.extend(insn(OP_DECORATE, &[8, DEC_LOCATION, 0]));
        b.extend(insn(OP_DECORATE, &[11, DEC_DESCRIPTOR_SET, 0]));
        b.extend(insn(OP_DECORATE, &[11, DEC_BINDING, 0]));
        b.extend(insn(OP_DECORATE, &[14, DEC_DESCRIPTOR_SET, 0]));
        b.extend(insn(OP_DECORATE, &[14, DEC_BINDING, 1]));
        b.extend(insn(OP_DECORATE, &[17, DEC_DESCRIPTOR_SET, 0]));
        b.extend(insn(OP_DECORATE, &[17, DEC_BINDING, 2]));
        b.extend(insn(OP_TYPE_VOID, &[2]));
        b.extend(insn(OP_TYPE_FLOAT, &[4, 32]));
        b.extend(insn(OP_TYPE_VECTOR, &[5, 4, 4]));
        b.extend(insn(OP_TYPE_POINTER, &[6, SC_OUTPUT, 5]));
        b.extend(insn(OP_TYPE_STRUCT, &[9, 5]));
        b.extend(insn(OP_TYPE_POINTER, &[10, SC_UNIFORM, 9]));
        b.extend(insn(OP_TYPE_SAMPLER, &[12]));
        b.extend(insn(OP_TYPE_POINTER, &[13, SC_UNIFORM_CONSTANT, 12]));
        b.extend(insn(33, &[3, 2]));
        b.extend(insn(OP_VARIABLE, &[6, 8, SC_OUTPUT]));
        b.extend(insn(OP_VARIABLE, &[10, 11, SC_UNIFORM]));
        b.extend(insn(OP_VARIABLE, &[13, 14, SC_UNIFORM_CONSTANT]));
        b.extend(insn(OP_VARIABLE, &[13, 17, SC_UNIFORM_CONSTANT]));
        b.extend(insn(OP_FUNCTION, &[2, 1, 0, 3]));
        b.extend(insn(248, &[18]));
        b.extend(insn(OP_COPY_OBJECT, &[10, 19, 11]));
        b.extend(insn(OP_LOAD, &[12, 20, 14]));
        b.extend(insn(OP_LOAD, &[12, 21, 17]));
        b.extend(insn(253, &[]));
        b.extend(insn(OP_FUNCTION_END, &[]));

        let plan = try_direct_air_plan(&ctx, key, &job, &[], &spv_bytes(22, &b), res, &[], true)
            .expect("PS with UBO sampler + const_sampler + unread cbuf should succeed");
        assert_eq!(plan.cb_tokens.as_deref(), Some("0:0"));

        // Compare bindings directly against `reflect::reflect` on equivalent MSL
        let msl = "\
struct spvDescriptorSetBuffer0 {\n\
    constant fp_c3* fp_c3 [[id(0)]];\n\
    sampler fp_t_cb327683_1000004005Smplr [[id(1)]];\n\
    sampler fp_t_tcb_30004005Smplr [[id(2)]];\n\
};\n";
        let expected_binds: Vec<Value> =
            crate::finish::reflect::reflect(key, "ps", msl, &serde_json::json!({}))
                .unwrap()
                .into_iter()
                .map(|j| j.to_value())
                .collect();
        let actual_binds = plan.refl["bindings"].as_array().unwrap();
        assert_eq!(actual_binds.len(), expected_binds.len());
        assert_eq!(actual_binds[1], expected_binds[1]);
        assert_eq!(actual_binds[2], expected_binds[2]);

        // Direct OpLoad of fp_c3 bails
        let mut b_load = b.clone();
        // Append OpLoad of fp_c3 before OpReturn (replace last 2 insns)
        b_load.truncate(b_load.len() - 2);
        b_load.extend(insn(OP_LOAD, &[9, 22, 11]));
        b_load.extend(insn(253, &[]));
        b_load.extend(insn(OP_FUNCTION_END, &[]));
        assert!(
            try_direct_air_plan(
                &ctx,
                key,
                &job,
                &[],
                &spv_bytes(23, &b_load),
                res,
                &[],
                true
            )
            .is_none()
        );

        // 1-index OpAccessChain on fp_c3 bails
        let spv_ptr = minimal_ps_spv(Some(OP_PTR_ACCESS_CHAIN), false);
        assert!(try_direct_air_plan(&ctx, key, &job, &[], &spv_ptr, res, &[], true).is_none());
    }

    #[test]
    fn ps_early_fragment_tests_sets_raster_early_z() {
        let key = "0123456789abcdef";
        let ctx = test_ctx(key);
        let job = serde_json::json!({ "stage": "ps" });
        let res = br#"{"cbufs":[],"notes":[]}"#;

        let build_ps = |early_z: bool| -> Vec<u8> {
            let mut b = Vec::new();
            b.extend(insn(OP_ENTRY_POINT, &[4, 1, 0x6E69_616D, 0]));
            if early_z {
                b.extend(insn(OP_EXECUTION_MODE, &[1, 9])); // EarlyFragmentTests = 9
            }
            b.extend(op_name_words(8, "m_0"));
            b.extend(insn(OP_DECORATE, &[8, DEC_LOCATION, 0]));
            b.extend(insn(OP_TYPE_VOID, &[2]));
            b.extend(insn(OP_TYPE_FLOAT, &[4, 32]));
            b.extend(insn(OP_TYPE_VECTOR, &[5, 4, 4]));
            b.extend(insn(OP_TYPE_POINTER, &[6, SC_OUTPUT, 5]));
            b.extend(insn(33, &[3, 2]));
            b.extend(insn(OP_VARIABLE, &[6, 8, SC_OUTPUT]));
            b.extend(insn(OP_FUNCTION, &[2, 1, 0, 3]));
            b.extend(insn(248, &[9]));
            b.extend(insn(253, &[]));
            b.extend(insn(OP_FUNCTION_END, &[]));
            spv_bytes(10, &b)
        };

        let plan_off = try_direct_air_plan(&ctx, key, &job, &[], &build_ps(false), res, &[], true)
            .expect("PS without EarlyFragmentTests should plan");
        assert_eq!(plan_off.refl["raster"]["early_z"], 0);
        assert!(!plan_off.flags.early_fragment_tests);

        let plan_on = try_direct_air_plan(&ctx, key, &job, &[], &build_ps(true), res, &[], true)
            .expect("PS with EarlyFragmentTests should plan");
        assert_eq!(plan_on.refl["raster"]["early_z"], 1);
        assert!(plan_on.flags.early_fragment_tests);
    }

    #[test]
    fn cs_loop_merge_bails_direct_path_without_loop_sites() {
        let key = "0123456789abcdef";
        let ctx = Ctx::from_tables(
            "test-chain",
            Options::ios_source_mode(false),
            &format!("pack\tidx\tstage\tkey\tpc\ngame.bin\t0\tcs\t{key}\tcomp\n"),
            "",
            &[],
            "",
        );
        let job = serde_json::json!({ "stage": "cs", "local": [8, 8, 1] });
        let res = br#"{"cbufs":[],"notes":[]}"#;
        let mut b = Vec::new();
        b.extend(insn(OP_ENTRY_POINT, &[5, 1, 0x6E69_616D, 0]));
        b.extend(insn(OP_EXECUTION_MODE, &[1, 17, 8, 8, 1]));
        b.extend(insn(OP_TYPE_VOID, &[2]));
        b.extend(insn(33, &[3, 2]));
        b.extend(insn(OP_FUNCTION, &[2, 1, 0, 3]));
        b.extend(insn(248, &[9]));
        b.extend(insn(OP_LOOP_MERGE, &[10, 11, 0]));
        b.extend(insn(253, &[]));
        b.extend(insn(OP_FUNCTION_END, &[]));
        let spv = spv_bytes(12, &b);

        // a direct plan would carry the loop guard without `loop_sites`, so the engine would not bind buffer(28)
        assert!(try_direct_air_plan(&ctx, key, &job, &[], &spv, res, &[], true).is_none());
    }

    #[test]
    fn paired_vs_with_partner_locs_takes_direct_path_and_sets_vs_pad() {
        let vs_key = "1111111111111111";
        let ps_key = "2222222222222222";
        let ctx = Ctx::from_tables(
            "test-chain",
            Options::ios_source_mode(false),
            &format!(
                "pack\tidx\tstage\tkey\tpc\ngame.bin\t0\tvs\t{vs_key}\tvert\ngame.bin\t1\tps\t{ps_key}\tfrag\n"
            ),
            "",
            &[format!("vs\tps\n{vs_key}\t{ps_key}\n").as_str()],
            "",
        );
        let job = serde_json::json!({ "stage": "vs" });
        let res = br#"{"cbufs":[],"notes":[]}"#;
        let mut b = Vec::new();
        b.extend(insn(OP_ENTRY_POINT, &[0, 1, 0x6E69_616D, 0]));
        b.extend(insn(OP_TYPE_VOID, &[2]));
        b.extend(insn(33, &[3, 2]));
        b.extend(insn(OP_FUNCTION, &[2, 1, 0, 3]));
        b.extend(insn(248, &[9]));
        b.extend(insn(OP_SELECTION_MERGE, &[10, 0]));
        b.extend(insn(253, &[]));
        b.extend(insn(OP_FUNCTION_END, &[]));
        let spv = spv_bytes(12, &b);

        // Without partner_locs, paired VS conservatively returns None.
        assert!(try_direct_air_plan(&ctx, vs_key, &job, &[], &spv, res, &[], true).is_none());

        // With partner_locs provided, paired VS takes the direct AIR path and populates vs_pad.
        let partner = BTreeSet::from([0u32, 3u32]);
        let plan = try_direct_air_plan_with_partners(
            &ctx,
            vs_key,
            &job,
            &[],
            &spv,
            res,
            &[],
            true,
            Some(&partner),
        )
        .expect("Paired VS with partner_locs should take direct AIR path");
        assert_eq!(plan.flags.vs_pad_locs, vec![0, 3]);
        assert_eq!(plan.refl["vs_pad"], serde_json::json!([0, 3]));
    }

    #[test]
    fn direct_ps_writable_ssbo_plan_and_early_z_bail() {
        let key = "0123456789abcdef";
        let ctx = test_ctx(key);
        let job = serde_json::json!({ "stage": "ps" });

        let build_ps_ssbo = |writable: bool, early_z: bool| -> Vec<u8> {
            let mut b = Vec::new();
            b.extend(insn(OP_ENTRY_POINT, &[4, 1, 0x6E69_616D, 0]));
            if early_z {
                b.extend(insn(OP_EXECUTION_MODE, &[1, 9])); // EarlyFragmentTests = 9
            }
            b.extend(op_name_words(8, "m_0"));
            b.extend(op_name_words(13, "fp_s0"));
            b.extend(insn(OP_DECORATE, &[8, DEC_LOCATION, 0]));
            b.extend(insn(OP_DECORATE, &[11, DEC_BLOCK]));
            b.extend(insn(OP_DECORATE, &[13, DEC_DESCRIPTOR_SET, 0]));
            b.extend(insn(OP_DECORATE, &[13, DEC_BINDING, 0]));
            if !writable {
                b.extend(insn(OP_DECORATE, &[13, DEC_NON_WRITABLE]));
            }
            b.extend(insn(OP_TYPE_VOID, &[2]));
            b.extend(insn(OP_TYPE_FLOAT, &[4, 32]));
            b.extend(insn(OP_TYPE_VECTOR, &[5, 4, 4]));
            b.extend(insn(OP_TYPE_POINTER, &[6, SC_OUTPUT, 5]));
            b.extend(insn(OP_TYPE_INT, &[9, 32, 0]));
            b.extend(insn(OP_TYPE_RUNTIME_ARRAY, &[10, 9]));
            b.extend(insn(OP_TYPE_STRUCT, &[11, 10]));
            b.extend(insn(OP_TYPE_POINTER, &[12, SC_STORAGE_BUFFER, 11]));
            b.extend(insn(OP_TYPE_POINTER, &[14, SC_STORAGE_BUFFER, 9]));
            b.extend(insn(33, &[3, 2]));
            b.extend(insn(OP_VARIABLE, &[6, 8, SC_OUTPUT]));
            b.extend(insn(OP_VARIABLE, &[12, 13, SC_STORAGE_BUFFER]));
            b.extend(insn(OP_CONSTANT, &[9, 15, 0]));
            b.extend(insn(OP_FUNCTION, &[2, 1, 0, 3]));
            b.extend(insn(248, &[16]));
            b.extend(insn(OP_ACCESS_CHAIN, &[14, 17, 13, 15, 15]));
            if writable {
                b.extend(insn(OP_STORE, &[17, 15]));
            } else {
                b.extend(insn(OP_LOAD, &[9, 18, 17]));
            }
            b.extend(insn(253, &[]));
            b.extend(insn(OP_FUNCTION_END, &[]));
            spv_bytes(20, &b)
        };

        let res_rw = serde_json::to_vec(&serde_json::json!({
            "cbufs": [],
            "sbufs": [{"binding": 0, "cb_slot": 0, "cb_offset": abi::C0_SSBO_PS / 4, "flags": 1}],
            "notes": []
        }))
        .unwrap();
        let res_ro = serde_json::to_vec(&serde_json::json!({
            "cbufs": [],
            "sbufs": [{"binding": 0, "cb_slot": 0, "cb_offset": abi::C0_SSBO_PS / 4, "flags": 0}],
            "notes": []
        }))
        .unwrap();

        // 1. Writable SSBO without EarlyFragmentTests: direct path succeeds, marks rw=true, omits s0 from cb_tokens
        let spv_rw = build_ps_ssbo(true, false);
        let plan_rw = try_direct_air_plan(&ctx, key, &job, &[], &spv_rw, &res_rw, &[], true)
            .expect("PS with writable SSBO (no EarlyFragmentTests) should take direct AIR path");
        let binds_rw = plan_rw.refl["bindings"].as_array().unwrap();
        assert_eq!(binds_rw.len(), 1);
        assert_eq!(binds_rw[0]["kind"], abi::KIND_SBUF);
        assert_eq!(binds_rw[0]["msl_name"], "fp_s0");
        assert_eq!(binds_rw[0]["msl_type"], "device _11*");
        assert_eq!(binds_rw[0]["reg"], 0);
        assert_eq!(binds_rw[0]["rw"], true);
        assert_eq!(plan_rw.cb_tokens, None);
        assert_eq!(plan_rw.refl["raster"]["early_z"], 0);
        assert!(!plan_rw.flags.early_fragment_tests);

        // 2. Writable SSBO with EarlyFragmentTests: bails conservatively to the MSL path
        let spv_rw_ez = build_ps_ssbo(true, true);
        assert!(
            try_direct_air_plan(&ctx, key, &job, &[], &spv_rw_ez, &res_rw, &[], true).is_none(),
            "PS with writable SSBO + EarlyFragmentTests must fall back to MSL path"
        );

        // 3. Read-only SSBO (NonWritable, no stores) with EarlyFragmentTests: direct path succeeds and emits s0
        let spv_ro_ez = build_ps_ssbo(false, true);
        let plan_ro = try_direct_air_plan(&ctx, key, &job, &[], &spv_ro_ez, &res_ro, &[], true)
            .expect("PS with read-only SSBO + EarlyFragmentTests should take direct AIR path");
        let binds_ro = plan_ro.refl["bindings"].as_array().unwrap();
        assert_eq!(binds_ro.len(), 1);
        assert_eq!(binds_ro[0]["msl_type"], "const device _11*");
        assert_eq!(binds_ro[0]["rw"], false);
        assert_eq!(plan_ro.cb_tokens.as_deref(), Some("s0"));
        assert_eq!(plan_ro.refl["raster"]["early_z"], 1);
        assert!(plan_ro.flags.early_fragment_tests);
    }

    #[test]
    fn a_shader_whose_first_stores_the_translator_took_out_keeps_its_source() {
        let key = "0123456789abcdef";
        let ctx = test_ctx(key);
        let job = serde_json::json!({ "stage": "cs" });
        // one store to storage buffer 0; the constant ones are no longer in the shader, `first_store` carries them
        let mut b = Vec::new();
        b.extend(insn(OP_ENTRY_POINT, &[5, 1, 0x6E69_616D, 0]));
        b.extend(insn(OP_EXECUTION_MODE, &[1, 17, 1, 1, 1]));
        b.extend(op_name_words(13, "cs_s0"));
        b.extend(insn(OP_DECORATE, &[11, DEC_BLOCK]));
        b.extend(insn(OP_DECORATE, &[13, DEC_DESCRIPTOR_SET, 0]));
        b.extend(insn(OP_DECORATE, &[13, DEC_BINDING, 0]));
        b.extend(insn(OP_TYPE_VOID, &[2]));
        b.extend(insn(OP_TYPE_INT, &[9, 32, 0]));
        b.extend(insn(OP_TYPE_RUNTIME_ARRAY, &[10, 9]));
        b.extend(insn(OP_TYPE_STRUCT, &[11, 10]));
        b.extend(insn(OP_TYPE_POINTER, &[12, SC_STORAGE_BUFFER, 11]));
        b.extend(insn(OP_TYPE_POINTER, &[14, SC_STORAGE_BUFFER, 9]));
        b.extend(insn(33, &[3, 2]));
        b.extend(insn(OP_VARIABLE, &[12, 13, SC_STORAGE_BUFFER]));
        b.extend(insn(OP_CONSTANT, &[9, 15, 0]));
        b.extend(insn(OP_FUNCTION, &[2, 1, 0, 3]));
        b.extend(insn(248, &[16]));
        b.extend(insn(OP_ACCESS_CHAIN, &[14, 17, 13, 15, 15]));
        b.extend(insn(OP_STORE, &[17, 15]));
        b.extend(insn(253, &[]));
        b.extend(insn(OP_FUNCTION_END, &[]));
        let spv = spv_bytes(20, &b);
        let plan = |first_store: serde_json::Value| {
            let res = serde_json::to_vec(&serde_json::json!({
                "sbufs": [{"binding": 0, "cb_slot": 0, "cb_offset": abi::C0_SSBO_PS / 4, "flags": 1}],
                "first_store": first_store,
                "notes": []
            }))
            .unwrap();
            try_direct_air_plan(&ctx, key, &job, &[], &spv, &res, &[], true)
        };
        assert!(plan(serde_json::json!([])).is_some());
        // the direct path's reflection has no `first_store`: the host would never write those words
        assert!(plan(serde_json::json!([{"reg": 0, "word": 1, "value": 7}])).is_none());
    }

    #[test]
    fn a_separate_image_that_reflect_reads_otherwise_leaves_the_direct_path() {
        let key = "0123456789abcdef";
        let ctx = test_ctx(key);
        let job = serde_json::json!({ "stage": "ps" });
        let res = br#"{"notes":[]}"#;
        // a 3D texture loaded alone, without a sampler in the same variable
        let spv = |name: &str| {
            let mut b = Vec::new();
            b.extend(insn(OP_ENTRY_POINT, &[4, 1, 0x6E69_616D, 0]));
            b.extend(op_name_words(13, name));
            b.extend(insn(OP_DECORATE, &[13, DEC_DESCRIPTOR_SET, 0]));
            b.extend(insn(OP_DECORATE, &[13, DEC_BINDING, 0]));
            b.extend(insn(OP_TYPE_VOID, &[2]));
            b.extend(insn(OP_TYPE_FLOAT, &[4, 32]));
            b.extend(insn(OP_TYPE_IMAGE, &[11, 4, 2, 0, 0, 0, 1, 0]));
            b.extend(insn(OP_TYPE_POINTER, &[12, SC_UNIFORM_CONSTANT, 11]));
            b.extend(insn(33, &[3, 2]));
            b.extend(insn(OP_VARIABLE, &[12, 13, SC_UNIFORM_CONSTANT]));
            b.extend(insn(OP_FUNCTION, &[2, 1, 0, 3]));
            b.extend(insn(248, &[14]));
            b.extend(insn(OP_LOAD, &[11, 15, 13]));
            b.extend(insn(253, &[]));
            b.extend(insn(OP_FUNCTION_END, &[]));
            spv_bytes(16, &b)
        };
        let reflected = |name: &str| {
            let msl = format!(
                "struct spvDescriptorSetBuffer0 {{\n    texture3d<float> {name} [[id(0)]];\n}};\n"
            );
            crate::finish::reflect::reflect(key, "ps", &msl, &serde_json::json!({}))
                .unwrap()
                .remove(0)
                .to_value()
        };
        let plan =
            |name: &str| try_direct_air_plan(&ctx, key, &job, &[], &spv(name), res, &[], true);
        // an ordinary bound texture: the same binding on both paths
        let ordinary = plan("fp_t_tcb_8").expect("direct");
        assert_eq!(ordinary.refl["bindings"][0], reflected("fp_t_tcb_8"));
        // a texture word and a sampler ID in a uniform buffer; a whole handle in c2's sampler table
        for name in ["fp_t_cb262147_20010008", "fp_t_cb2_164"] {
            assert_ne!(reflected(name)["kind"], "tex", "{name}");
            assert!(plan(name).is_none(), "{name}");
        }
        // the combined form of a texture in c2 with its sampler ID in a uniform buffer: reflect() reads the sampler half from the ID
        let name = "fp_t_cb262146_20010008";
        let mut combined = spv(name);
        // the same module with the variable's image type made a sampled image
        let words: Vec<u32> = combined
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| u32::from_le_bytes(*c))
            .collect();
        let ptr = insn(OP_TYPE_POINTER, &[12, SC_UNIFORM_CONSTANT, 11]);
        let at = words.windows(ptr.len()).position(|w| w == ptr).unwrap();
        let mut body = words[5..at].to_vec();
        body.extend(insn(OP_TYPE_SAMPLED_IMAGE, &[16, 11]));
        body.extend(insn(OP_TYPE_POINTER, &[12, SC_UNIFORM_CONSTANT, 16]));
        body.extend_from_slice(&words[at + ptr.len()..]);
        combined = spv_bytes(17, &body);
        assert!(
            try_direct_air_plan(&ctx, key, &job, &[], &combined, res, &[], true).is_none(),
            "{name}"
        );
    }

    #[test]
    fn a_vertex_shader_that_writes_a_position_leaves_the_direct_path() {
        let key = "0123456789abcdef";
        let ctx = test_ctx(key);
        let job = serde_json::json!({ "stage": "vs" });
        let res = br#"{"notes":[]}"#;
        // gl_Position from a gl_PerVertex block, as the translator writes it: `finish` gives it `bias_depth` and `_bd.metal`
        let mut b = Vec::new();
        b.extend(insn(OP_ENTRY_POINT, &[0, 1, 0x6E69_616D, 0]));
        b.extend(insn(OP_MEMBER_DECORATE, &[6, 0, DEC_BUILTIN, 0]));
        b.extend(insn(OP_DECORATE, &[6, DEC_BLOCK]));
        b.extend(insn(OP_TYPE_VOID, &[2]));
        b.extend(insn(OP_TYPE_FLOAT, &[4, 32]));
        b.extend(insn(OP_TYPE_VECTOR, &[5, 4, 4]));
        b.extend(insn(OP_TYPE_STRUCT, &[6, 5]));
        b.extend(insn(OP_TYPE_POINTER, &[9, SC_OUTPUT, 6]));
        b.extend(insn(33, &[3, 2]));
        b.extend(insn(OP_VARIABLE, &[9, 7, SC_OUTPUT]));
        b.extend(insn(OP_FUNCTION, &[2, 1, 0, 3]));
        b.extend(insn(248, &[8]));
        b.extend(insn(OP_SELECTION_MERGE, &[10, 0]));
        b.extend(insn(249, &[10]));
        b.extend(insn(248, &[10]));
        b.extend(insn(253, &[]));
        b.extend(insn(OP_FUNCTION_END, &[]));
        assert!(
            try_direct_air_plan(&ctx, key, &job, &[], &spv_bytes(11, &b), res, &[], true).is_none()
        );
    }

    #[test]
    fn msl_types_are_the_ones_spirv_cross_writes() {
        let key = "0123456789abcdef";
        let ctx = test_ctx(key);
        let job = serde_json::json!({ "stage": "cs" });
        // two storage buffers of one struct, a uniform buffer and a depth cube image, the structs unnamed as the translator leaves them
        let spv = |write: bool, named: bool| {
            let mut b = Vec::new();
            b.extend(insn(OP_ENTRY_POINT, &[5, 1, 0x6E69_616D, 0]));
            b.extend(insn(OP_EXECUTION_MODE, &[1, 17, 1, 1, 1]));
            b.extend(op_name_words(13, "cp_s0"));
            b.extend(op_name_words(14, "cp_s1"));
            b.extend(op_name_words(18, "cp_c3"));
            b.extend(op_name_words(23, "cp_t_tcb_8"));
            if named {
                b.extend(op_name_words(16, "block"));
            }
            b.extend(insn(OP_DECORATE, &[11, DEC_BUFFER_BLOCK]));
            b.extend(insn(OP_DECORATE, &[16, DEC_BLOCK]));
            for (binding, var) in [13, 14, 18, 23].into_iter().enumerate() {
                b.extend(insn(OP_DECORATE, &[var, DEC_DESCRIPTOR_SET, 0]));
                b.extend(insn(OP_DECORATE, &[var, DEC_BINDING, binding as u32]));
            }
            b.extend(insn(OP_TYPE_VOID, &[2]));
            b.extend(insn(OP_TYPE_INT, &[9, 32, 0]));
            b.extend(insn(OP_TYPE_FLOAT, &[4, 32]));
            b.extend(insn(OP_TYPE_VECTOR, &[5, 4, 4]));
            b.extend(insn(OP_TYPE_RUNTIME_ARRAY, &[10, 9]));
            b.extend(insn(OP_TYPE_STRUCT, &[11, 10]));
            b.extend(insn(OP_TYPE_POINTER, &[12, SC_UNIFORM, 11]));
            b.extend(insn(OP_TYPE_POINTER, &[15, SC_UNIFORM, 9]));
            b.extend(insn(OP_CONSTANT, &[9, 24, 4]));
            b.extend(insn(OP_TYPE_ARRAY, &[19, 5, 24]));
            b.extend(insn(OP_TYPE_STRUCT, &[16, 19]));
            b.extend(insn(OP_TYPE_POINTER, &[17, SC_UNIFORM, 16]));
            b.extend(insn(OP_TYPE_IMAGE, &[20, 4, 3, 1, 0, 0, 1, 0]));
            b.extend(insn(OP_TYPE_SAMPLED_IMAGE, &[21, 20]));
            b.extend(insn(OP_TYPE_POINTER, &[22, SC_UNIFORM_CONSTANT, 21]));
            b.extend(insn(33, &[3, 2]));
            b.extend(insn(OP_VARIABLE, &[12, 13, SC_UNIFORM]));
            b.extend(insn(OP_VARIABLE, &[12, 14, SC_UNIFORM]));
            b.extend(insn(OP_VARIABLE, &[17, 18, SC_UNIFORM]));
            b.extend(insn(OP_VARIABLE, &[22, 23, SC_UNIFORM_CONSTANT]));
            b.extend(insn(OP_CONSTANT, &[9, 25, 0]));
            b.extend(insn(OP_FUNCTION, &[2, 1, 0, 3]));
            b.extend(insn(248, &[26]));
            b.extend(insn(OP_ACCESS_CHAIN, &[15, 27, 13, 25, 25]));
            b.extend(insn(OP_LOAD, &[9, 28, 27]));
            b.extend(insn(OP_ACCESS_CHAIN, &[15, 29, 14, 25, 25]));
            b.extend(insn(OP_LOAD, &[9, 30, 29]));
            if write {
                b.extend(insn(OP_STORE, &[29, 28]));
            }
            b.extend(insn(OP_ACCESS_CHAIN, &[17, 31, 18, 25, 25]));
            b.extend(insn(OP_LOAD, &[21, 32, 23]));
            b.extend(insn(253, &[]));
            b.extend(insn(OP_FUNCTION_END, &[]));
            spv_bytes(40, &b)
        };
        let res = br#"{"notes":[]}"#;
        let plan = |write, named| {
            try_direct_air_plan(&ctx, key, &job, &[], &spv(write, named), res, &[], true)
        };
        let types = |p: DirectAirPlan| -> Vec<String> {
            p.refl["bindings"]
                .as_array()
                .unwrap()
                .iter()
                .map(|b| b["msl_type"].as_str().unwrap().to_string())
                .collect()
        };
        // a buffer is `const` when the module writes none
        assert_eq!(
            types(plan(false, false).expect("direct")),
            [
                "constant _16*",
                "const device _11*",
                "const device _11*",
                "texturecube<float>",
                "sampler"
            ]
        );
        assert_eq!(
            types(plan(true, false).expect("direct"))[1..3],
            ["device _11*", "device _11*"]
        );
        // a named struct is written under a name of SPIRV-Cross's choosing: the source path takes it
        assert!(plan(false, true).is_none());
    }

    #[test]
    fn pixel_shader_with_discard_and_output_or_loop_leaves_the_direct_path() {
        let key = "0123456789abcdef";
        let ctx = test_ctx(key);
        let job = serde_json::json!({ "stage": "ps" });
        let res = br#"{"notes":[]}"#;

        let spv = |with_kill: bool, with_output: bool, with_loop: bool| {
            let mut b = Vec::new();
            if with_output {
                b.extend(insn(OP_ENTRY_POINT, &[4, 1, 0x6E69_616D, 0, 7]));
                b.extend(insn(OP_DECORATE, &[7, DEC_LOCATION, 0]));
            } else {
                b.extend(insn(OP_ENTRY_POINT, &[4, 1, 0x6E69_616D, 0]));
            }
            b.extend(insn(OP_TYPE_VOID, &[2]));
            b.extend(insn(OP_TYPE_FLOAT, &[4, 32]));
            b.extend(insn(OP_TYPE_VECTOR, &[5, 4, 4]));
            b.extend(insn(OP_TYPE_POINTER, &[6, SC_OUTPUT, 5]));
            b.extend(insn(33, &[3, 2]));
            if with_output {
                b.extend(insn(OP_VARIABLE, &[6, 7, SC_OUTPUT]));
            }
            b.extend(insn(OP_FUNCTION, &[2, 1, 0, 3]));
            b.extend(insn(248, &[8]));
            if with_loop {
                b.extend(insn(OP_LOOP_MERGE, &[10, 9, 0]));
                b.extend(insn(249, &[9]));
                b.extend(insn(248, &[9]));
                b.extend(insn(249, &[10]));
                b.extend(insn(248, &[10]));
            }
            if with_kill {
                b.extend(insn(OP_KILL, &[]));
                b.extend(insn(248, &[11]));
            }
            b.extend(insn(253, &[]));
            b.extend(insn(OP_FUNCTION_END, &[]));
            spv_bytes(12, &b)
        };

        // Control: discard alone without outputs or loops, and output without discard, stay on direct path.
        assert!(
            try_direct_air_plan(
                &ctx,
                key,
                &job,
                &[],
                &spv(true, false, false),
                res,
                &[],
                true
            )
            .is_some()
        );
        assert!(
            try_direct_air_plan(
                &ctx,
                key,
                &job,
                &[],
                &spv(false, true, false),
                res,
                &[],
                true
            )
            .is_some()
        );
        // discard_late (#4235): PS with discard + output must take the MSL rewrite path.
        assert!(
            try_direct_air_plan(
                &ctx,
                key,
                &job,
                &[],
                &spv(true, true, false),
                res,
                &[],
                true
            )
            .is_none()
        );
        // discard_unify simd_all (#4513): PS with discard + loop must take the MSL rewrite path.
        assert!(
            try_direct_air_plan(
                &ctx,
                key,
                &job,
                &[],
                &spv(true, false, true),
                res,
                &[],
                true
            )
            .is_none()
        );
        // early_killer (upstream 1ac400bca): PS with early_killer must take finish_with_mem for fragment_stores / main0_early.
        let killer_job = serde_json::json!({ "stage": "ps", "early_killer": true });
        assert!(
            try_direct_air_plan(
                &ctx,
                key,
                &killer_job,
                &[],
                &spv(false, true, false),
                res,
                &[],
                true
            )
            .is_none()
        );
    }
}
