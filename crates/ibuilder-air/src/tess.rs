//! Tessellation shaders (`hs` / `ds`) for the AIR emitter: a SPIR-V -> SPIR-V lowering to the shapes the translator already
//! emits (a compute kernel, a vertex function), with the ABI the engine gives the MSL path's rewritten shaders.
//!
//! The engine has no Metal tessellator (Metal 4 render encoders have none). `nvn_tess.inc` replays a patch draw as: the
//! vertex shader's capture entry (144-word records) -> the hull shader as a compute kernel, one threadgroup a patch -> an
//! expansion kernel listing each patch's triangles -> the domain shader as the vertex function of one indirect draw. The MSL
//! path gets there by rewriting SPIRV-Cross's output (`dmsh_tess.py`, ported as `ibuilder_shader::finish::tess`). This
//! module gives the AIR path the same contract from the translator's SPIR-V:
//!
//! * hull (`TessellationControl` -> `GLCompute` `main0`): `gl_InvocationID` = `[[thread_index_in_threadgroup]]`,
//!   `gl_PrimitiveID` = `[[threadgroup_position_in_grid]]`, `gl_PatchVerticesIn` = `spvIndirectParams[0]`
//!   (`[[buffer(29)]]`). Input control point `j` (< `spvIndirectParams[0]`, else zero, as `dmsh_tess`'s `dm_gin`) is the
//!   capture record `dm_tcap[dm_tidx[gl_PrimitiveID * n + j] * 144]` (`[[buffer(25)]]`, `[[buffer(24)]]`): location `L` at
//!   words `16 + 4L`, the position at words 0..3. Output control point `i` of the patch is the 33 float4 slots at
//!   `spvOut[(gl_PrimitiveID * out_cp + i) * 33]` (`[[buffer(28)]]`: location `L` in slot `L`, the position in slot 32), a
//!   patch output at `spvPatchOut[gl_PrimitiveID * 32 + L]` (`[[buffer(27)]]`), the factors in SPIRV-Cross's
//!   `MTLQuadTessellationFactorsHalf` at `spvTessLevel[gl_PrimitiveID]` (`[[buffer(26)]]`: outer `i` = half `i`, inner `i` =
//!   half `4 + i`). Invocations at or past `out_cp` return first, as SPIRV-Cross's kernel does after its input barrier. The
//!   inputs are read where they are used instead of through the MSL's threadgroup copy (same values; the host's
//!   `[[threadgroup(0)]]` length is then unused).
//! * domain (`TessellationEvaluation` -> `Vertex` `main0`, plus `main0_z` / `main0_gs` from the vertex options): vertex
//!   `dm_vid` (`[[vertex_id]]`) is corner `dm_vid % 6` of list entry `dm_vid / 6`, read at byte `dm_tinfo[1].y` of `dm_tbuf`
//!   (`[[buffer(14)]]`, `dm_tinfo` = `[[buffer(15)]]`): `gl_PrimitiveID` = entry `>> 12`, `gl_TessCoord` = `dm_tvert(entry &
//!   4095, corner, factors, float(dm_tinfo[1].w), md)` (the `TESS_MSL` subdivision, `tess/dm_tvert.comp`; the factors are the
//!   patch's six halves at byte `dm_tinfo[1].x`), `gl_PatchVerticesIn` = `dm_tinfo[0].y`. Input control point `j` (<
//!   `gl_PatchVerticesIn` and < 32, else zero, as `dm_cps`) is slot `L` (the position: 32) of the 33 at `dm_tbuf +
//!   (gl_PrimitiveID * gl_PatchVerticesIn + j) * 33`, a patch input slot `L` of the 32 at `dm_tbuf + dm_tinfo[0].z / 16 +
//!   gl_PrimitiveID * 32`.
//!
//! The engine's buffers are direct arguments: the translator takes a buffer variable decorated `DescriptorSet`
//! [`DIRECT_SET`] as `[[buffer(Binding)]]`. A shape this does not lower (one `dmsh_tess` also refuses, or one it accepts that
//! this module was not shown to reproduce) is an error `hs:<feature>` / `ds:<feature>`: the shader keeps its `.metal`.
use crate::spirv_grammar::{
    HAS_RESULT_TYPE, built_in as bi, capability, decoration as deco, execution_mode as emode,
    execution_model as emodel, glsl, op, storage_class as sc,
};
use std::collections::{HashMap, HashSet};

/// The `DescriptorSet` of a buffer the translator binds as a direct `[[buffer(Binding)]]` argument (`spv_to_air.cpp`
/// `kAirDirectBufferSet`).
pub const DIRECT_SET: u32 = 0x7d00_0000;
/// float4 slots per output control point (`dmsh_tess.CP_SLOTS`): locations 0..31, the position last
pub const CP_SLOTS: u32 = 33;
/// float4 slots per patch (`dmsh_tess.PATCH_SLOTS`)
pub const PATCH_SLOTS: u32 = 32;
/// words per capture record (`dmsh_tess.CAPTURE_WORDS`, `GEO_CAPTURE_WORDS`)
const CAPTURE_WORDS: u32 = 144;
/// `nvn_tess.inc` hull buffers: `dm_tidx`, `dm_tcap`, `spvTessLevel`, `spvPatchOut`, `spvOut`, `spvIndirectParams`
const HS_INDEX: u32 = 24;
const HS_CAPTURE: u32 = 25;
const HS_LEVELS: u32 = 26;
const HS_PATCH: u32 = 27;
const HS_OUT: u32 = 28;
const HS_PARAMS: u32 = 29;
/// `nvn_tess.inc` domain buffers: `dm_tbuf` (control points, patch slots, factors, the list), `dm_tinfo`
const DS_BUF: u32 = 14;
const DS_INFO: u32 = 15;

/// The GLSL port of `TESS_MSL`'s `dm_tvert` (`tess/dm_tvert.comp`, compiled by glslang)
const TVERT_SPV: &[u8] = include_bytes!("tess/dm_tvert.spv");

/// What the engine reads off a lowered hull shader (the reflection's `tess.out_cp`)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HullFacts {
    pub out_cp: u32,
}

type R<T> = Result<T, String>;

fn ins(opc: u16, ops: &[u32]) -> Vec<u32> {
    let mut v = Vec::with_capacity(ops.len() + 1);
    v.push(((ops.len() as u32 + 1) << 16) | opc as u32);
    v.extend_from_slice(ops);
    v
}

fn opc(i: &[u32]) -> u16 {
    (i[0] & 0xffff) as u16
}

fn str_words(s: &str) -> Vec<u32> {
    let mut b = s.as_bytes().to_vec();
    b.push(0);
    while !b.len().is_multiple_of(4) {
        b.push(0);
    }
    b.chunks(4)
        .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect()
}

fn decode_str(w: &[u32]) -> String {
    let mut b = Vec::new();
    'o: for x in w {
        for k in 0..4 {
            let c = (x >> (8 * k)) as u8;
            if c == 0 {
                break 'o;
            }
            b.push(c);
        }
    }
    String::from_utf8_lossy(&b).into_owned()
}

/// A module split in its logical sections (SPIR-V 2.4), so instructions can be added to each
#[derive(Clone, Default)]
struct Module {
    header: [u32; 5],
    caps: Vec<Vec<u32>>,
    exts: Vec<Vec<u32>>,
    imports: Vec<Vec<u32>>,
    memmodel: Vec<Vec<u32>>,
    entries: Vec<Vec<u32>>,
    modes: Vec<Vec<u32>>,
    debug: Vec<Vec<u32>>,
    annos: Vec<Vec<u32>>,
    globals: Vec<Vec<u32>>,
    funcs: Vec<Vec<Vec<u32>>>,
}

impl Module {
    fn parse(bytes: &[u8]) -> R<Module> {
        if bytes.len() < 20 || !bytes.len().is_multiple_of(4) {
            return Err("spv:length".into());
        }
        let w: Vec<u32> = bytes
            .chunks(4)
            .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect();
        if w[0] != 0x0723_0203 {
            return Err("spv:magic".into());
        }
        let mut m = Module {
            header: [w[0], w[1], w[2], w[3], w[4]],
            ..Default::default()
        };
        let mut i = 5;
        let mut cur: Option<Vec<Vec<u32>>> = None;
        while i < w.len() {
            let n = (w[i] >> 16) as usize;
            if n == 0 || i + n > w.len() {
                return Err("spv:truncated".into());
            }
            let o = (w[i] & 0xffff) as u16;
            if let Some(&(_, min_w)) = crate::spirv_grammar::MIN_WORDS
                .iter()
                .find(|&&(k, _)| k == o)
                && n < min_w as usize
            {
                return Err("spv:truncated".into());
            }
            let x = w[i..i + n].to_vec();
            i += n;
            if let Some(f) = cur.as_mut() {
                f.push(x);
                if o == op::OpFunctionEnd {
                    m.funcs.push(cur.take().unwrap());
                }
                continue;
            }
            match o {
                op::OpCapability => m.caps.push(x),
                op::OpExtension => m.exts.push(x),
                op::OpExtInstImport => m.imports.push(x),
                op::OpMemoryModel => m.memmodel.push(x),
                op::OpEntryPoint => m.entries.push(x),
                op::OpExecutionMode | op::OpExecutionModeId => m.modes.push(x),
                op::OpString
                | op::OpSourceExtension
                | op::OpSource
                | op::OpSourceContinued
                | op::OpName
                | op::OpMemberName
                | op::OpModuleProcessed => m.debug.push(x),
                op::OpDecorate
                | op::OpMemberDecorate
                | op::OpDecorationGroup
                | op::OpGroupDecorate
                | op::OpGroupMemberDecorate
                | op::OpDecorateId
                | op::OpDecorateString
                | op::OpMemberDecorateString => m.annos.push(x),
                op::OpFunction => cur = Some(vec![x]),
                _ => m.globals.push(x),
            }
        }
        if cur.is_some() {
            return Err("spv:unterminated function".into());
        }
        Ok(m)
    }

    fn words(&self) -> Vec<u32> {
        let mut v = self.header.to_vec();
        for s in [
            &self.caps,
            &self.exts,
            &self.imports,
            &self.memmodel,
            &self.entries,
            &self.modes,
            &self.debug,
            &self.annos,
            &self.globals,
        ] {
            for x in s {
                v.extend_from_slice(x);
            }
        }
        for f in &self.funcs {
            for x in f {
                v.extend_from_slice(x);
            }
        }
        v
    }

    fn id(&mut self) -> u32 {
        let i = self.header[3];
        self.header[3] += 1;
        i
    }

    /// A type (no aggregate) or constant by its opcode and operands after the result id, declared once
    fn intern(&mut self, o: u16, ops: &[u32]) -> u32 {
        if let Some(x) = self
            .globals
            .iter()
            .find(|x| x.len() >= 2 && opc(x) == o && x[2..] == *ops)
        {
            return x[1];
        }
        let id = self.id();
        let mut v = vec![id];
        v.extend_from_slice(ops);
        self.globals.push(ins(o, &v));
        id
    }

    fn constant(&mut self, ty: u32, value: u32) -> u32 {
        if let Some(x) = self
            .globals
            .iter()
            .find(|x| opc(x) == op::OpConstant && x.len() == 4 && x[1] == ty && x[3] == value)
        {
            return x[2];
        }
        let id = self.id();
        self.globals.push(ins(op::OpConstant, &[ty, id, value]));
        id
    }

    fn t_u32(&mut self) -> u32 {
        self.intern(op::OpTypeInt, &[32, 0])
    }
    fn t_bool(&mut self) -> u32 {
        self.intern(op::OpTypeBool, &[])
    }
    fn t_f32(&mut self) -> u32 {
        self.intern(op::OpTypeFloat, &[32])
    }
    fn t_vec(&mut self, c: u32, n: u32) -> u32 {
        self.intern(op::OpTypeVector, &[c, n])
    }
    fn t_ptr(&mut self, s: u32, t: u32) -> u32 {
        self.intern(op::OpTypePointer, &[s, t])
    }
    fn u(&mut self, v: u32) -> u32 {
        let t = self.t_u32();
        self.constant(t, v)
    }

    fn decorate(&mut self, id: u32, d: u32, lits: &[u32]) {
        let mut v = vec![id, d];
        v.extend_from_slice(lits);
        self.annos.push(ins(op::OpDecorate, &v));
    }

    fn name(&mut self, id: u32, s: &str) {
        let mut v = vec![id];
        v.extend(str_words(s));
        self.debug.push(ins(op::OpName, &v));
    }

    /// A buffer variable `{ elem member[] }` (runtime array of `stride` bytes) bound directly at `[[buffer(binding)]]`
    fn direct_array(
        &mut self,
        name: &str,
        elem: u32,
        stride: u32,
        binding: u32,
        read_only: bool,
    ) -> u32 {
        let arr = self.id();
        self.globals.push(ins(op::OpTypeRuntimeArray, &[arr, elem]));
        self.decorate(arr, deco::ArrayStride, &[stride]);
        let st = self.id();
        self.globals.push(ins(op::OpTypeStruct, &[st, arr]));
        self.decorate(st, deco::Block, &[]);
        self.annos
            .push(ins(op::OpMemberDecorate, &[st, 0, deco::Offset, 0]));
        if read_only {
            self.annos
                .push(ins(op::OpMemberDecorate, &[st, 0, deco::NonWritable]));
        }
        let pt = self.t_ptr(sc::StorageBuffer, st);
        let v = self.id();
        self.globals
            .push(ins(op::OpVariable, &[pt, v, sc::StorageBuffer]));
        self.decorate(v, deco::DescriptorSet, &[DIRECT_SET]);
        self.decorate(v, deco::Binding, &[binding]);
        if read_only {
            self.decorate(v, deco::NonWritable, &[]);
        }
        self.name(v, name);
        v
    }

    /// A constant buffer `{ member_ty m0; member_ty m1; ... }` bound directly at `[[buffer(binding)]]`
    fn direct_uniform(&mut self, name: &str, members: &[(u32, u32)], binding: u32) -> u32 {
        let st = self.id();
        let mut v = vec![st];
        v.extend(members.iter().map(|m| m.0));
        self.globals.push(ins(op::OpTypeStruct, &v));
        self.decorate(st, deco::Block, &[]);
        for (k, m) in members.iter().enumerate() {
            self.annos.push(ins(
                op::OpMemberDecorate,
                &[st, k as u32, deco::Offset, m.1],
            ));
        }
        let pt = self.t_ptr(sc::Uniform, st);
        let var = self.id();
        self.globals
            .push(ins(op::OpVariable, &[pt, var, sc::Uniform]));
        self.decorate(var, deco::DescriptorSet, &[DIRECT_SET]);
        self.decorate(var, deco::Binding, &[binding]);
        self.name(var, name);
        var
    }

    fn private_var(&mut self, ty: u32, name: &str) -> u32 {
        let pt = self.t_ptr(sc::Private, ty);
        let v = self.id();
        self.globals
            .push(ins(op::OpVariable, &[pt, v, sc::Private]));
        self.name(v, name);
        v
    }

    fn builtin_input(&mut self, ty: u32, b: u32, name: &str) -> u32 {
        let pt = self.t_ptr(sc::Input, ty);
        let v = self.id();
        self.globals.push(ins(op::OpVariable, &[pt, v, sc::Input]));
        self.decorate(v, deco::BuiltIn, &[b]);
        self.name(v, name);
        v
    }

    fn add_capability(&mut self, c: u32) {
        if !self.caps.iter().any(|x| x[1] == c) {
            self.caps.push(ins(op::OpCapability, &[c]));
        }
    }

    fn add_extension(&mut self, e: &str) {
        if !self.exts.iter().any(|x| decode_str(&x[1..]) == e) {
            self.exts.push(ins(op::OpExtension, &str_words(e)));
        }
    }

    fn glsl_import(&mut self) -> u32 {
        if let Some(x) = self
            .imports
            .iter()
            .find(|x| decode_str(&x[2..]) == "GLSL.std.450")
        {
            return x[1];
        }
        let id = self.id();
        let mut v = vec![id];
        v.extend(str_words("GLSL.std.450"));
        self.imports.push(ins(op::OpExtInstImport, &v));
        id
    }

    fn global(&self, id: u32) -> Option<&Vec<u32>> {
        self.globals
            .iter()
            .find(|x| x.len() > 1 && result_id(x) == Some(id))
    }
}

fn result_id(x: &[u32]) -> Option<u32> {
    let o = opc(x);
    if HAS_RESULT_TYPE.contains(&o) {
        x.get(2).copied()
    } else if matches!(
        o,
        op::OpTypeVoid
            | op::OpTypeBool
            | op::OpTypeInt
            | op::OpTypeFloat
            | op::OpTypeVector
            | op::OpTypeMatrix
            | op::OpTypeImage
            | op::OpTypeSampler
            | op::OpTypeSampledImage
            | op::OpTypeArray
            | op::OpTypeRuntimeArray
            | op::OpTypeStruct
            | op::OpTypePointer
            | op::OpTypeFunction
            | op::OpLabel
            | op::OpExtInstImport
            | op::OpString
            | op::OpDecorationGroup
    ) {
        x.get(1).copied()
    } else {
        None
    }
}

/// Decorations of the module's ids
#[derive(Default)]
struct Decos {
    location: HashMap<u32, u32>,
    builtin: HashMap<u32, u32>,
    patch: HashSet<u32>,
    /// (struct type, member) -> BuiltIn
    member_builtin: HashMap<(u32, u32), u32>,
    /// ids with a Component decoration (refused: packed locations)
    component: HashSet<u32>,
}

fn decos(m: &Module) -> Decos {
    let mut d = Decos::default();
    for x in &m.annos {
        if opc(x) == op::OpDecorate && x.len() >= 3 {
            match x[2] {
                deco::Location if x.len() >= 4 => {
                    d.location.insert(x[1], x[3]);
                }
                deco::BuiltIn if x.len() >= 4 => {
                    d.builtin.insert(x[1], x[3]);
                }
                deco::Patch => {
                    d.patch.insert(x[1]);
                }
                deco::Component => {
                    d.component.insert(x[1]);
                }
                _ => {}
            }
        } else if opc(x) == op::OpMemberDecorate && x.len() >= 5 && x[3] == deco::BuiltIn {
            d.member_builtin.insert((x[1], x[2]), x[4]);
        }
    }
    d
}

/// Scalar kind of a 32-bit numeric type: (type id, is float)
#[derive(Clone, Copy)]
struct Num {
    /// the vector (or scalar) type id
    ty: u32,
    /// components (1 = scalar)
    n: u32,
    float: bool,
    signed: bool,
}

fn num_type(m: &Module, t: u32) -> Option<Num> {
    let x = m.global(t)?;
    match opc(x) {
        op::OpTypeFloat if x.len() >= 3 && x[2] == 32 => Some(Num {
            ty: t,
            n: 1,
            float: true,
            signed: false,
        }),
        op::OpTypeInt if x.len() >= 4 && x[2] == 32 => Some(Num {
            ty: t,
            n: 1,
            float: false,
            signed: x[3] == 1,
        }),
        op::OpTypeVector if x.len() >= 4 => {
            let c = num_type(m, x[2])?;
            (c.n == 1 && (2..=4).contains(&x[3])).then_some(Num {
                ty: t,
                n: x[3],
                ..c
            })
        }
        _ => None,
    }
}

fn const_value(m: &Module, id: u32) -> Option<u32> {
    let x = m.global(id)?;
    (opc(x) == op::OpConstant && x.len() == 4).then(|| x[3])
}

/// pointee of a pointer type, with its storage class
fn pointee(m: &Module, pt: u32) -> Option<(u32, u32)> {
    let x = m.global(pt)?;
    (opc(x) == op::OpTypePointer && x.len() >= 4).then(|| (x[3], x[2]))
}

/// (element type, length) of an OpTypeArray with a constant length
fn array_of(m: &Module, t: u32) -> Option<(u32, u32)> {
    let x = m.global(t)?;
    if opc(x) != op::OpTypeArray || x.len() < 4 {
        return None;
    }
    Some((x[2], const_value(m, x[3])?))
}

/// The Position member of a gl_PerVertex block struct (its members are BuiltIns), or None when `t` is not one
fn per_vertex_position(m: &Module, d: &Decos, t: u32) -> Option<Option<u32>> {
    let x = m.global(t)?;
    if opc(x) != op::OpTypeStruct || x.len() < 2 {
        return None;
    }
    let members = (x.len() - 2) as u32;
    if !(0..members).all(|k| d.member_builtin.contains_key(&(t, k))) {
        return None;
    }
    Some((0..members).find(|k| d.member_builtin.get(&(t, *k)) == Some(&bi::Position)))
}

/// What a tessellation interface variable became
#[derive(Clone, Copy, Debug)]
enum Io {
    /// hull input control points at capture word `base`
    HullIn { base: u32 },
    /// hull or domain input gl_PerVertex array: only `pos_member` (the Position) may be read
    PerVertexIn { pos_member: u32 },
    /// domain input control points in float4 slot `slot`
    DomIn { slot: u32 },
    /// domain patch input in patch slot `slot`
    DomPatchIn { slot: u32, ty: u32 },
    /// hull output control points in slot `slot` (`ty` the vec4 type)
    HullOut { slot: u32, ty: u32 },
    /// hull output gl_PerVertex array: Position -> slot 32
    PerVertexOut { pos_member: u32 },
    /// hull patch output in patch slot `slot`
    PatchOut { slot: u32, ty: u32 },
    /// hull TessLevelOuter (`base` 0) / TessLevelInner (`base` 4)
    Level { base: u32 },
}

/// An access chain into a lowered variable, decoded: (control point index id, member, component index id)
struct Chain {
    io: Io,
    cp: Option<u32>,
    comp: Option<u32>,
    /// the value type a load through it gives
    ty: u32,
}

/// Lowering state shared by the hull and the domain
struct Low {
    m: Module,
    d: Decos,
    /// id -> its type (results of instructions with a Result Type, constants, variables)
    id_ty: HashMap<u32, u32>,
    io: HashMap<u32, Io>,
    /// stage prefix for the error reasons
    stage: &'static str,
}

impl Low {
    fn err<T>(&self, what: impl AsRef<str>) -> R<T> {
        Err(format!("{}:{}", self.stage, what.as_ref()))
    }

    fn new(bytes: &[u8], stage: &'static str, model: u32) -> R<Low> {
        let m = Module::parse(bytes).map_err(|e| format!("{stage}:{e}"))?;
        if m.entries.len() != 1 || m.entries[0].len() < 3 || m.entries[0][1] != model {
            return Err(format!("{stage}:entry_point"));
        }
        let d = decos(&m);
        let mut id_ty = HashMap::new();
        for x in m.globals.iter().chain(m.funcs.iter().flatten()) {
            if HAS_RESULT_TYPE.contains(&opc(x)) && x.len() >= 3 {
                id_ty.insert(x[2], x[1]);
            }
        }
        Ok(Low {
            m,
            d,
            id_ty,
            io: HashMap::new(),
            stage,
        })
    }

    fn entry_fn(&self) -> u32 {
        self.m.entries[0][2]
    }

    /// `id` as a uint (an int is bitcast), appending to `out`
    fn as_uint(&mut self, id: u32, out: &mut Vec<Vec<u32>>) -> R<u32> {
        let u = self.m.t_u32();
        let t = self.id_ty.get(&id).copied().unwrap_or(0);
        if t == u {
            return Ok(id);
        }
        match num_type(&self.m, t) {
            Some(n) if n.n == 1 && !n.float => {
                let r = self.m.id();
                out.push(ins(op::OpBitcast, &[u, r, id]));
                self.id_ty.insert(r, u);
                Ok(r)
            }
            _ => self.err("index_type"),
        }
    }

    fn bin(&mut self, o: u16, ty: u32, a: u32, b: u32, out: &mut Vec<Vec<u32>>) -> u32 {
        let r = self.m.id();
        out.push(ins(o, &[ty, r, a, b]));
        self.id_ty.insert(r, ty);
        r
    }

    fn load(&mut self, ty: u32, ptr: u32, out: &mut Vec<Vec<u32>>) -> u32 {
        let r = self.m.id();
        out.push(ins(op::OpLoad, &[ty, r, ptr]));
        self.id_ty.insert(r, ty);
        r
    }

    /// `a * k + b` in uint (`k` a literal, `b` an id)
    fn mad(&mut self, a: u32, k: u32, b: u32, out: &mut Vec<Vec<u32>>) -> u32 {
        let u = self.m.t_u32();
        let kc = self.m.u(k);
        let t = self.bin(op::OpIMul, u, a, kc, out);
        self.bin(op::OpIAdd, u, t, b, out)
    }

    /// Decode an access chain `base[indices...]` on a lowered variable
    fn chain(&mut self, io: Io, idx: &[u32], result_ptr_ty: u32) -> R<Chain> {
        let Some((ty, _)) = pointee(&self.m, result_ptr_ty) else {
            return self.err("chain_type");
        };
        let (cp, rest) = match io {
            Io::DomPatchIn { .. } | Io::PatchOut { .. } | Io::Level { .. } => (None, idx),
            _ => match idx.split_first() {
                Some((c, r)) => (Some(*c), r),
                None => return self.err("whole_array_access"),
            },
        };
        let rest = match io {
            Io::PerVertexIn { pos_member } | Io::PerVertexOut { pos_member } => {
                match rest.split_first() {
                    Some((mbr, r)) if const_value(&self.m, *mbr) == Some(pos_member) => r,
                    Some(_) => return self.err("per_vertex_member"),
                    None => return self.err("whole_per_vertex_access"),
                }
            }
            _ => rest,
        };
        let comp = match (io, rest) {
            (Io::Level { .. }, [i]) => Some(*i),
            (Io::Level { .. }, _) => return self.err("level_access"),
            (_, []) => None,
            (_, [c]) => Some(*c),
            _ => return self.err("chain_depth"),
        };
        Ok(Chain { io, cp, comp, ty })
    }
}

/// The literal operand positions (word indices) of the instructions the dm_tvert helper uses; any other word after the
/// opcode is an id. None: an opcode the merge does not know (the helper must not use it).
fn helper_literals(x: &[u32]) -> Option<Vec<usize>> {
    let n = x.len();
    Some(match opc(x) {
        op::OpTypeVoid
        | op::OpTypeBool
        | op::OpTypeFunction
        | op::OpTypeArray
        | op::OpTypeStruct
        | op::OpTypeRuntimeArray => vec![],
        op::OpTypeInt => vec![2, 3],
        op::OpTypeFloat => vec![2],
        op::OpTypeVector => vec![3],
        op::OpTypePointer => vec![2],
        op::OpConstant => (3..n).collect(),
        op::OpConstantTrue | op::OpConstantFalse | op::OpConstantComposite | op::OpConstantNull => {
            vec![]
        }
        op::OpVariable => vec![3],
        op::OpFunction => vec![3],
        op::OpFunctionParameter
        | op::OpFunctionEnd
        | op::OpFunctionCall
        | op::OpLabel
        | op::OpBranch
        | op::OpBranchConditional
        | op::OpReturn
        | op::OpReturnValue
        | op::OpPhi => vec![],
        op::OpLoad | op::OpStore | op::OpAccessChain => vec![],
        op::OpSelectionMerge => vec![2],
        op::OpLoopMerge => (3..n).collect(),
        op::OpCompositeExtract => (4..n).collect(),
        op::OpCompositeConstruct
        | op::OpSelect
        | op::OpBitcast
        | op::OpConvertUToF
        | op::OpConvertFToU => vec![],
        op::OpExtInst => vec![4],
        op::OpIAdd
        | op::OpISub
        | op::OpIMul
        | op::OpUDiv
        | op::OpUMod
        | op::OpFAdd
        | op::OpFSub
        | op::OpFMul
        | op::OpFDiv
        | op::OpIEqual
        | op::OpINotEqual
        | op::OpULessThan
        | op::OpULessThanEqual
        | op::OpUGreaterThan
        | op::OpUGreaterThanEqual
        | op::OpFOrdGreaterThanEqual
        | op::OpBitwiseAnd
        | op::OpShiftRightLogical
        | op::OpLogicalAnd
        | op::OpLogicalNot
        | op::OpLogicalOr => vec![],
        _ => return None,
    })
}

/// The merged `dm_tvert`: its function id and type, the `dm_L` factor array (Private float[6]) and the parameter types
struct Tvert {
    func: u32,
    ret: u32,
    params: Vec<u32>,
    levels: u32,
}

/// Merge `dm_tvert` and what it calls (and the globals they use) from the glslang module into `m`
fn merge_tvert(m: &mut Module) -> R<Tvert> {
    let h = Module::parse(TVERT_SPV)?;
    let name_of = |id: u32| -> Option<String> {
        h.debug
            .iter()
            .find(|x| opc(x) == op::OpName && x[1] == id)
            .map(|x| decode_str(&x[2..]))
    };
    let fid_of = |f: &Vec<Vec<u32>>| f[0][2];
    let root = h
        .funcs
        .iter()
        .map(fid_of)
        .find(|id| name_of(*id).is_some_and(|n| n.starts_with("dm_tvert(")))
        .ok_or("ds:tvert_missing")?;
    let levels_var = h
        .globals
        .iter()
        .find(|x| opc(x) == op::OpVariable && name_of(x[2]).as_deref() == Some("dm_L"))
        .map(|x| x[2])
        .ok_or("ds:tvert_levels")?;
    // functions reachable from dm_tvert
    let mut keep_f: Vec<u32> = vec![root];
    let mut k = 0;
    while k < keep_f.len() {
        let f = h
            .funcs
            .iter()
            .find(|f| fid_of(f) == keep_f[k])
            .ok_or("ds:tvert_call")?;
        for x in f {
            if opc(x) == op::OpFunctionCall && !keep_f.contains(&x[3]) {
                keep_f.push(x[3]);
            }
        }
        k += 1;
    }
    let funcs: Vec<&Vec<Vec<u32>>> = h
        .funcs
        .iter()
        .filter(|f| keep_f.contains(&fid_of(f)))
        .collect();
    // the globals they use, transitively
    let mut used: HashSet<u32> = HashSet::new();
    let ids_of = |x: &Vec<u32>, used: &mut HashSet<u32>| -> R<()> {
        let lits = helper_literals(x).ok_or_else(|| format!("ds:tvert_opcode:{}", opc(x)))?;
        for (p, w) in x.iter().enumerate().skip(1) {
            if !lits.contains(&p) {
                used.insert(*w);
            }
        }
        Ok(())
    };
    for f in &funcs {
        for x in f.iter() {
            ids_of(x, &mut used)?;
        }
    }
    for x in h.globals.iter().rev() {
        if let Some(r) = result_id(x)
            && used.contains(&r)
        {
            ids_of(x, &mut used)?;
        }
    }
    let glsl_h = h
        .imports
        .iter()
        .find(|x| decode_str(&x[2..]) == "GLSL.std.450")
        .map(|x| x[1]);
    let glsl_m = m.glsl_import();
    let mut map: HashMap<u32, u32> = HashMap::new();
    if let Some(g) = glsl_h {
        map.insert(g, glsl_m);
    }
    let remap = |x: &Vec<u32>,
                 map: &mut HashMap<u32, u32>,
                 m: &mut Module,
                 skip_result: bool|
     -> R<Vec<u32>> {
        let lits = helper_literals(x).ok_or_else(|| format!("ds:tvert_opcode:{}", opc(x)))?;
        let rid = result_id(x);
        let mut y = x.clone();
        for (p, yp) in y.iter_mut().enumerate().skip(1) {
            if lits.contains(&p) || (skip_result && Some(*yp) == rid && rid_pos(x) == Some(p)) {
                continue;
            }
            *yp = *map.entry(*yp).or_insert_with(|| m.id());
        }
        Ok(y)
    };
    for x in &h.globals {
        let Some(r) = result_id(x) else { continue };
        if !used.contains(&r) {
            continue;
        }
        if opc(x) == op::OpVariable && x[3] != sc::Private {
            return Err("ds:tvert_global".into());
        }
        // operands first, the result id: an existing equal type or constant, else a new id
        let y = remap(x, &mut map, m, true)?;
        let o = opc(&y);
        let dedup = matches!(
            o,
            op::OpTypeVoid
                | op::OpTypeBool
                | op::OpTypeInt
                | op::OpTypeFloat
                | op::OpTypeVector
                | op::OpTypePointer
                | op::OpTypeFunction
                | op::OpConstantTrue
                | op::OpConstantFalse
                | op::OpConstantComposite
                | op::OpConstantNull
        );
        let new_id = if o == op::OpConstant {
            m.constant(y[1], y[3])
        } else if dedup
            && matches!(
                o,
                op::OpTypeVoid
                    | op::OpTypeBool
                    | op::OpTypeInt
                    | op::OpTypeFloat
                    | op::OpTypeVector
                    | op::OpTypePointer
                    | op::OpTypeFunction
            )
        {
            m.intern(o, &y[2..])
        } else if dedup {
            // constants: type + operands after the result id
            let found = m
                .globals
                .iter()
                .find(|g| opc(g) == o && g[1] == y[1] && g[3..] == y[3..])
                .map(|g| g[2]);
            match found {
                Some(f) => f,
                None => {
                    let id = m.id();
                    let mut z = y.clone();
                    z[2] = id;
                    m.globals.push(z);
                    id
                }
            }
        } else {
            let id = m.id();
            let mut z = y.clone();
            let p = rid_pos(&z).unwrap();
            z[p] = id;
            m.globals.push(z);
            id
        };
        if map.insert(r, new_id).is_some_and(|prev| prev != new_id) {
            // an id used before its declaration in the helper (a forward reference): not expected from glslang
            return Err("ds:tvert_forward".into());
        }
    }
    let mut out_funcs = Vec::new();
    for f in &funcs {
        let mut nf = Vec::new();
        for x in f.iter() {
            nf.push(remap(x, &mut map, m, false)?);
        }
        out_funcs.push(nf);
    }
    let root_def = &h.funcs.iter().find(|f| fid_of(f) == root).unwrap();
    let params: Vec<u32> = root_def
        .iter()
        .filter(|x| opc(x) == op::OpFunctionParameter)
        .map(|x| map[&x[1]])
        .collect();
    let ret = map[&root_def[0][1]];
    let func = map[&root];
    let levels = map[&levels_var];
    m.funcs.extend(out_funcs);
    Ok(Tvert {
        func,
        ret,
        params,
        levels,
    })
}

fn rid_pos(x: &[u32]) -> Option<usize> {
    let o = opc(x);
    if HAS_RESULT_TYPE.contains(&o) {
        Some(2)
    } else if result_id(x).is_some() {
        Some(1)
    } else {
        None
    }
}

/// Whether an operand word of the function-body instruction `x` is the id `id`. The literal operands of the instructions
/// that carry them in the translator's output are skipped; a literal elsewhere that equals the id counts as a use, which
/// only refuses more.
fn mentions(x: &[u32], id: u32) -> bool {
    let n = x.len();
    let lit = |p: usize| -> bool {
        match opc(x) {
            op::OpExtInst => p == 4,
            op::OpCompositeExtract => p >= 4,
            op::OpCompositeInsert | op::OpVectorShuffle => p >= 5,
            op::OpSwitch => p >= 3 && p % 2 == 1,
            op::OpSelectionMerge => p == 2,
            op::OpLoopMerge => p >= 3,
            op::OpBranchConditional => p >= 4,
            op::OpLoad => p >= 4,
            op::OpStore | op::OpCopyMemory => p >= 3,
            op::OpGroupNonUniformIAdd
            | op::OpGroupNonUniformFAdd
            | op::OpGroupNonUniformIMul
            | op::OpGroupNonUniformFMul
            | op::OpGroupNonUniformSMin
            | op::OpGroupNonUniformUMin
            | op::OpGroupNonUniformFMin
            | op::OpGroupNonUniformSMax
            | op::OpGroupNonUniformUMax
            | op::OpGroupNonUniformFMax
            | op::OpGroupNonUniformBitwiseAnd
            | op::OpGroupNonUniformBitwiseOr
            | op::OpGroupNonUniformBitwiseXor
            | op::OpGroupNonUniformLogicalAnd
            | op::OpGroupNonUniformLogicalOr
            | op::OpGroupNonUniformLogicalXor
            | op::OpGroupNonUniformBallotBitCount => p == 4,
            _ => false,
        }
    };
    (1..n).any(|p| x[p] == id && !lit(p))
}

/// How one access chain on a lowered variable is rewritten (its new instructions go to the `Vec`).
type LowerChain<'a> = dyn FnMut(&mut Low, &Chain, &mut Vec<Vec<u32>>) -> R<Access> + 'a;

/// Rewrites every function's instructions: access chains and loads / stores through the lowered variables
fn rewrite_bodies(lw: &mut Low, lower_chain: &mut LowerChain<'_>) -> R<()> {
    let funcs = std::mem::take(&mut lw.m.funcs);
    let mut out_funcs = Vec::with_capacity(funcs.len());
    for f in funcs {
        // the chains of this function on lowered variables: id -> (how it is accessed)
        let mut chains: HashMap<u32, Access> = HashMap::new();
        let mut nf: Vec<Vec<u32>> = Vec::with_capacity(f.len());
        for x in f {
            let o = opc(&x);
            if (o == op::OpAccessChain || o == op::OpInBoundsAccessChain) && x.len() >= 4 {
                if let Some(io) = lw.io.get(&x[3]).copied() {
                    let c = lw.chain(io, &x[4..], x[1])?;
                    let a = lower_chain(lw, &c, &mut nf)?;
                    if let Access::Ptr {
                        ptr_ty,
                        base,
                        ref idx,
                        ..
                    } = a
                    {
                        let mut v = vec![ptr_ty, x[2], base];
                        v.extend(idx);
                        nf.push(ins(op::OpAccessChain, &v));
                    }
                    chains.insert(x[2], a);
                    continue;
                }
                if chains.contains_key(&x[3]) {
                    return lw.err("chain_of_chain");
                }
            }
            if o == op::OpLoad && x.len() >= 4 {
                let ptr = x[3];
                let a = match chains.get(&ptr) {
                    Some(a) => Some(a.clone()),
                    None => match lw.io.get(&ptr).copied() {
                        // a whole patch variable (a vec4) loaded or stored without a chain
                        Some(io @ (Io::DomPatchIn { ty, .. } | Io::PatchOut { ty, .. })) => {
                            let c = Chain {
                                io,
                                cp: None,
                                comp: None,
                                ty,
                            };
                            Some(lower_chain(lw, &c, &mut nf)?)
                        }
                        Some(_) => return lw.err("whole_variable_load"),
                        None => None,
                    },
                };
                match a {
                    Some(Access::Read { value }) => {
                        // `value` computes into a fresh id: alias it to the load's id
                        let (vty, vid) = value;
                        if vty != x[1] {
                            return lw.err("load_type");
                        }
                        nf.push(ins(op::OpCopyObject, &[x[1], x[2], vid]));
                    }
                    Some(Access::Ptr {
                        ptr_ty,
                        base,
                        idx,
                        conv,
                    }) => {
                        let p = if lw.io.contains_key(&ptr) {
                            let p = lw.m.id();
                            let mut v = vec![ptr_ty, p, base];
                            v.extend(&idx);
                            nf.push(ins(op::OpAccessChain, &v));
                            p
                        } else {
                            ptr
                        };
                        match conv {
                            None => nf.push(ins(op::OpLoad, &[x[1], x[2], p])),
                            Some((stored_ty, conv_op)) => {
                                let t = lw.load(stored_ty, p, &mut nf);
                                nf.push(ins(conv_op, &[x[1], x[2], t]));
                            }
                        }
                    }
                    None => nf.push(x),
                }
                continue;
            }
            if o == op::OpStore && x.len() >= 3 {
                let ptr = x[1];
                let a = match chains.get(&ptr) {
                    Some(a) => Some(a.clone()),
                    None => match lw.io.get(&ptr).copied() {
                        Some(io @ Io::PatchOut { ty, .. }) => {
                            let c = Chain {
                                io,
                                cp: None,
                                comp: None,
                                ty,
                            };
                            Some(lower_chain(lw, &c, &mut nf)?)
                        }
                        Some(_) => return lw.err("whole_variable_store"),
                        None => None,
                    },
                };
                match a {
                    Some(Access::Read { .. }) => return lw.err("input_store"),
                    Some(Access::Ptr {
                        ptr_ty,
                        base,
                        idx,
                        conv,
                    }) => {
                        let p = if lw.io.contains_key(&ptr) {
                            let p = lw.m.id();
                            let mut v = vec![ptr_ty, p, base];
                            v.extend(&idx);
                            nf.push(ins(op::OpAccessChain, &v));
                            p
                        } else {
                            ptr
                        };
                        let val = match conv {
                            None => x[2],
                            Some((stored_ty, _)) => {
                                let r = lw.m.id();
                                let conv_op = if lw
                                    .m
                                    .global(stored_ty)
                                    .is_some_and(|t| opc(t) == op::OpTypeFloat && t[2] == 16)
                                {
                                    op::OpFConvert
                                } else {
                                    op::OpBitcast
                                };
                                nf.push(ins(conv_op, &[stored_ty, r, x[2]]));
                                r
                            }
                        };
                        let mut v = vec![p, val];
                        v.extend(&x[3..]);
                        nf.push(ins(op::OpStore, &v));
                    }
                    None => nf.push(x),
                }
                continue;
            }
            // any other use of a lowered variable or of a chain on one
            if lw.io.keys().any(|v| mentions(&x, *v)) && o != op::OpName {
                return lw.err(format!("variable_use:{o}"));
            }
            if chains.keys().any(|c| mentions(&x, *c)) {
                return lw.err(format!("chain_use:{o}"));
            }
            nf.push(x);
        }
        out_funcs.push(nf);
    }
    lw.m.funcs = out_funcs;
    Ok(())
}

/// How a lowered chain is accessed
#[derive(Clone)]
enum Access {
    /// an input: the value is computed where the chain was (`(type, id)`), loads through it become copies of it
    Read { value: (u32, u32) },
    /// an output: a chain `base[idx...]` of type `ptr_ty`; `conv`: the stored type and the conversion a load needs
    /// (stores convert the other way)
    Ptr {
        ptr_ty: u32,
        base: u32,
        idx: Vec<u32>,
        conv: Option<(u32, u16)>,
    },
}

/// Removes the given variables (their declarations, names, decorations and entry-point interface entries)
fn drop_vars(m: &mut Module, gone: &HashSet<u32>) {
    m.globals
        .retain(|x| !(opc(x) == op::OpVariable && gone.contains(&x[2])));
    m.debug
        .retain(|x| !(matches!(opc(x), op::OpName) && gone.contains(&x[1])));
    m.annos
        .retain(|x| !(opc(x) == op::OpDecorate && gone.contains(&x[1])));
    for e in &mut m.entries {
        let nw = crate::tess::name_words(e);
        let mut v: Vec<u32> = e[1..3 + nw].to_vec();
        v.extend(e[3 + nw..].iter().filter(|i| !gone.contains(i)));
        *e = ins(op::OpEntryPoint, &v);
    }
}

fn name_words(e: &[u32]) -> usize {
    let mut k = 0;
    for w in &e[3..] {
        k += 1;
        if (w >> 24) == 0 {
            break;
        }
    }
    k
}

/// Retypes builtin input variables into Private ones (their decorations go): the prologue stores their values
fn to_private(m: &mut Module, vars: &[u32]) -> R<()> {
    for v in vars {
        let k = m
            .globals
            .iter()
            .position(|x| opc(x) == op::OpVariable && x[2] == *v)
            .ok_or("spv:var")?;
        let (t, _) = pointee(m, m.globals[k][1]).ok_or("spv:var_type")?;
        let pt = m.t_ptr(sc::Private, t);
        // the pointer type may be declared after the variable: move the variable to the end of the globals
        let x = m.globals.remove(k);
        m.globals
            .push(ins(op::OpVariable, &[pt, x[2], sc::Private]));
        m.annos
            .retain(|x| !(opc(x) == op::OpDecorate && x[1] == *v));
        for e in &mut m.entries {
            let nw = name_words(e);
            let mut w: Vec<u32> = e[1..3 + nw].to_vec();
            w.extend(e[3 + nw..].iter().filter(|i| *i != v));
            *e = ins(op::OpEntryPoint, &w);
        }
    }
    Ok(())
}

/// Access chains of the Private (retyped) builtins keep their old storage class in their result type: fix it
fn retype_private_chains(m: &mut Module, vars: &HashSet<u32>) {
    let mut fixes: Vec<(usize, usize, u32)> = Vec::new();
    for (fi, f) in m.funcs.iter().enumerate() {
        for (k, x) in f.iter().enumerate() {
            if matches!(opc(x), op::OpAccessChain | op::OpInBoundsAccessChain)
                && vars.contains(&x[3])
                && let Some((t, s)) = pointee(m, x[1])
                && s != sc::Private
            {
                fixes.push((fi, k, t));
            }
        }
    }
    for (fi, k, t) in fixes {
        let pt = m.t_ptr(sc::Private, t);
        m.funcs[fi][k][1] = pt;
    }
}

/// Inserts `pro` at the start of the entry function's first block (after its OpVariables). With `exit_if` = Some(cond),
/// the block then ends `if (cond) return;` and the function's original first block follows under its own label.
fn insert_prologue(
    m: &mut Module,
    entry: u32,
    pro: Vec<Vec<u32>>,
    extra_vars: Vec<Vec<u32>>,
    exit_if: Option<u32>,
) -> R<()> {
    let fi = m
        .funcs
        .iter()
        .position(|f| f[0][2] == entry)
        .ok_or("spv:entry")?;
    let mut f = std::mem::take(&mut m.funcs[fi]);
    let lab = f
        .iter()
        .position(|x| opc(x) == op::OpLabel)
        .ok_or("spv:entry_label")?;
    let mut after = lab + 1;
    while after < f.len() && opc(&f[after]) == op::OpVariable {
        after += 1;
    }
    let orig_label = f[lab][1];
    let mut nf: Vec<Vec<u32>> = f.drain(..after).collect();
    nf.extend(extra_vars);
    if let Some(cond) = exit_if {
        let new_label = m.id();
        let ret = m.id();
        nf[lab][1] = new_label;
        nf.extend(pro);
        nf.push(ins(op::OpSelectionMerge, &[orig_label, 0]));
        nf.push(ins(op::OpBranchConditional, &[cond, ret, orig_label]));
        nf.push(ins(op::OpLabel, &[ret]));
        nf.push(ins(op::OpReturn, &[]));
        nf.push(ins(op::OpLabel, &[orig_label]));
    } else {
        nf.extend(pro);
    }
    nf.extend(f);
    m.funcs[fi] = nf;
    Ok(())
}

/// Lowers a hull shader's SPIR-V (the translator's, after `single_lane`, as the AIR emitter takes it) into a `GLCompute`
/// module the AIR translator emits as the engine's hull kernel. Errors are `hs:<feature>` reasons.
pub fn lower_hull(spv: &[u8]) -> R<(Vec<u8>, HullFacts)> {
    let mut lw = Low::new(spv, "hs", emodel::TessellationControl)?;
    let entry = lw.entry_fn();
    let mut out_cp = None;
    for x in &lw.m.modes {
        if x[1] != entry {
            continue;
        }
        match x[2] {
            emode::OutputVertices if x.len() >= 4 => out_cp = Some(x[3]),
            // SPIRV-Cross writes MTLQuadTessellationFactorsHalf only without a domain mode in the hull (dmsh_tess.py's
            // contract); with one it writes the triangle layout, which the engine's expansion kernel does not read
            m2 => return lw.err(format!("mode:{m2}")),
        }
    }
    let Some(k_out) = out_cp.filter(|k| (1..=32).contains(k)) else {
        return lw.err("output_vertices");
    };
    // the interface
    let mut retyped: Vec<(u32, u32)> = Vec::new(); // (var, builtin)
    let mut slots_cp: HashSet<u32> = HashSet::new();
    let mut slots_patch: HashSet<u32> = HashSet::new();
    let vars: Vec<Vec<u32>> =
        lw.m.globals
            .iter()
            .filter(|x| opc(x) == op::OpVariable && (x[3] == sc::Input || x[3] == sc::Output))
            .cloned()
            .collect();
    for v in &vars {
        let (id, input) = (v[2], v[3] == sc::Input);
        let (t, _) = pointee(&lw.m, v[1]).ok_or("hs:var_type")?;
        if lw.d.component.contains(&id) {
            return lw.err("component");
        }
        if let Some(b) = lw.d.builtin.get(&id).copied() {
            match (input, b) {
                (true, bi::InvocationId | bi::PrimitiveId | bi::PatchVertices) => {
                    if num_type(&lw.m, t).is_none_or(|n| n.n != 1 || n.float) {
                        return lw.err("builtin_type");
                    }
                    retyped.push((id, b));
                }
                (false, bi::TessLevelOuter | bi::TessLevelInner) => {
                    let want = if b == bi::TessLevelOuter { 4 } else { 2 };
                    match array_of(&lw.m, t) {
                        Some((e, n))
                            if n == want
                                && num_type(&lw.m, e).is_some_and(|x| x.float && x.n == 1) => {}
                        _ => return lw.err("level_type"),
                    }
                    lw.io.insert(
                        id,
                        Io::Level {
                            base: if b == bi::TessLevelOuter { 0 } else { 4 },
                        },
                    );
                }
                (true, b) => return lw.err(format!("builtin_in:{b}")),
                (false, b) => return lw.err(format!("builtin_out:{b}")),
            }
            continue;
        }
        let patch = lw.d.patch.contains(&id);
        let loc = lw.d.location.get(&id).copied();
        if patch {
            // a patch output: one 4-component slot (dmsh_tess _slot_struct)
            let (Some(l), false) = (loc, input) else {
                return lw.err("patch_input");
            };
            match num_type(&lw.m, t) {
                Some(n) if n.n == 4 && l < PATCH_SLOTS && slots_patch.insert(l) => {
                    lw.io.insert(id, Io::PatchOut { slot: l, ty: t });
                }
                _ => return lw.err("patch_out_type"),
            }
            continue;
        }
        let Some((elem, _len)) = array_of(&lw.m, t) else {
            return lw.err("io_not_array");
        };
        if let Some(pos) = per_vertex_position(&lw.m, &lw.d, elem) {
            let Some(pos_member) = pos else {
                return lw.err("per_vertex_no_position");
            };
            lw.io.insert(
                id,
                if input {
                    Io::PerVertexIn { pos_member }
                } else {
                    Io::PerVertexOut { pos_member }
                },
            );
            if !input && !slots_cp.insert(CP_SLOTS - 1) {
                return lw.err("out_slot_twice");
            }
            continue;
        }
        let Some(l) = loc.filter(|l| *l < 32) else {
            return lw.err("location");
        };
        let Some(n) = num_type(&lw.m, elem) else {
            return lw.err("io_type");
        };
        if input {
            lw.io.insert(id, Io::HullIn { base: 16 + 4 * l });
        } else {
            // dmsh_tess _slot_struct: every output control point member is one 4-component slot
            if n.n != 4 || !slots_cp.insert(l) {
                return lw.err("out_type");
            }
            lw.io.insert(id, Io::HullOut { slot: l, ty: elem });
        }
    }
    // the engine's buffers and the kernel's builtins
    let u = lw.m.t_u32();
    let f32t = lw.m.t_f32();
    let v4 = lw.m.t_vec(f32t, 4);
    let uv3 = lw.m.t_vec(u, 3);
    let f16 = lw.m.intern(op::OpTypeFloat, &[16]);
    lw.m.add_capability(capability::Float16);
    lw.m.add_capability(capability::StorageBuffer16BitAccess);
    lw.m.add_extension("SPV_KHR_16bit_storage");
    lw.m.add_extension("SPV_KHR_storage_buffer_storage_class");
    let b_idx = lw.m.direct_array("dm_tidx", u, 4, HS_INDEX, true);
    let b_cap = lw.m.direct_array("dm_tcap", u, 4, HS_CAPTURE, true);
    let b_lev = lw.m.direct_array("spvTessLevel", f16, 2, HS_LEVELS, false);
    let b_patch = lw.m.direct_array("spvPatchOut", v4, 16, HS_PATCH, false);
    let b_out = lw.m.direct_array("spvOut", v4, 16, HS_OUT, false);
    let b_par =
        lw.m.direct_uniform("spvIndirectParams", &[(u, 0), (u, 4)], HS_PARAMS);
    let v_lii =
        lw.m.builtin_input(u, bi::LocalInvocationIndex, "gl_InvocationID");
    let v_wg = lw.m.builtin_input(uv3, bi::WorkgroupId, "gl_PrimitiveID");
    let p_prim = lw.m.private_var(u, "dm_prim");
    let p_n = lw.m.private_var(u, "dm_n");
    let c0 = lw.m.u(0);
    // inputs: capture words of control point j (< n, else zero); outputs: slots of the patch's buffers
    let mut lower = |lw: &mut Low, c: &Chain, out: &mut Vec<Vec<u32>>| -> R<Access> {
        let u = lw.m.t_u32();
        let ptr_u_sb = lw.m.t_ptr(sc::StorageBuffer, u);
        let prim = lw.load(u, p_prim, out);
        match c.io {
            Io::HullIn { .. } | Io::PerVertexIn { .. } => {
                let base = if let Io::HullIn { base, .. } = c.io {
                    base
                } else {
                    0
                };
                let Some(want) = num_type(&lw.m, c.ty) else {
                    return lw.err("input_type");
                };
                let cp = lw.as_uint(c.cp.unwrap(), out)?;
                let n = lw.load(u, p_n, out);
                let b = lw.m.t_bool();
                let inb = lw.bin(op::OpULessThan, b, cp, n, out);
                let si = lw.m.id();
                out.push(ins(op::OpSelect, &[u, si, inb, cp, c0]));
                let ti = lw.bin(op::OpIMul, u, prim, n, out);
                let ti = lw.bin(op::OpIAdd, u, ti, si, out);
                let pi = lw.m.id();
                out.push(ins(op::OpAccessChain, &[ptr_u_sb, pi, b_idx, c0, ti]));
                let rec = lw.load(u, pi, out);
                let w0 = {
                    let bc = lw.m.u(base);
                    lw.mad(rec, CAPTURE_WORDS, bc, out)
                };
                let w0 = match c.comp {
                    None => w0,
                    Some(ci) => {
                        let ci = lw.as_uint(ci, out)?;
                        lw.bin(op::OpIAdd, u, w0, ci, out)
                    }
                };
                read_words(lw, b_cap, w0, want, inb, out)
            }
            Io::HullOut { slot, ty } | Io::PatchOut { slot, ty } => {
                let patch = matches!(c.io, Io::PatchOut { .. });
                let e = if patch {
                    let s = lw.m.u(slot);
                    lw.mad(prim, PATCH_SLOTS, s, out)
                } else {
                    let cp = lw.as_uint(c.cp.unwrap(), out)?;
                    let pc = lw.mad(prim, k_out, cp, out);
                    let s = lw.m.u(slot);
                    lw.mad(pc, CP_SLOTS, s, out)
                };
                out_slot(lw, if patch { b_patch } else { b_out }, e, ty, c, out)
            }
            Io::PerVertexOut { .. } => {
                let cp = lw.as_uint(c.cp.unwrap(), out)?;
                let pc = lw.mad(prim, k_out, cp, out);
                let s = lw.m.u(CP_SLOTS - 1);
                let e = lw.mad(pc, CP_SLOTS, s, out);
                let f32t = lw.m.t_f32();
                let v4 = lw.m.t_vec(f32t, 4);
                out_slot(lw, b_out, e, v4, c, out)
            }
            Io::Level { base } => {
                let i = lw.as_uint(c.comp.unwrap(), out)?;
                let bc = lw.m.u(base);
                let e = lw.mad(prim, 6, bc, out);
                let e = lw.bin(op::OpIAdd, u, e, i, out);
                let f16 = lw.m.intern(op::OpTypeFloat, &[16]);
                let pt = lw.m.t_ptr(sc::StorageBuffer, f16);
                Ok(Access::Ptr {
                    ptr_ty: pt,
                    base: b_lev,
                    idx: vec![c0, e],
                    conv: Some((f16, op::OpFConvert)),
                })
            }
            Io::DomIn { .. } | Io::DomPatchIn { .. } => unreachable!(),
        }
    };
    let retyped_ids: HashSet<u32> = retyped.iter().map(|r| r.0).collect();
    rewrite_bodies(&mut lw, &mut lower)?;
    // the prologue: the builtins, then `if (gl_InvocationID >= out_cp) return;`
    let mut pro = Vec::new();
    let lii = lw.load(u, v_lii, &mut pro);
    let wg = lw.load(uv3, v_wg, &mut pro);
    let prim = lw.m.id();
    pro.push(ins(op::OpCompositeExtract, &[u, prim, wg, 0]));
    pro.push(ins(op::OpStore, &[p_prim, prim]));
    let ptr_par = lw.m.t_ptr(sc::Uniform, u);
    let pn = lw.m.id();
    pro.push(ins(op::OpAccessChain, &[ptr_par, pn, b_par, c0]));
    let n = lw.load(u, pn, &mut pro);
    pro.push(ins(op::OpStore, &[p_n, n]));
    for (v, b) in &retyped {
        let (t, _) = pointee(
            &lw.m,
            lw.m.globals
                .iter()
                .find(|x| opc(x) == op::OpVariable && x[2] == *v)
                .unwrap()[1],
        )
        .unwrap();
        let val = match *b {
            bi::InvocationId => lii,
            bi::PrimitiveId => prim,
            _ => n,
        };
        let val = if t == u {
            val
        } else {
            let r = lw.m.id();
            pro.push(ins(op::OpBitcast, &[t, r, val]));
            r
        };
        pro.push(ins(op::OpStore, &[*v, val]));
    }
    let bt = lw.m.t_bool();
    let kc = lw.m.u(k_out);
    let exit = lw.bin(op::OpUGreaterThanEqual, bt, lii, kc, &mut pro);
    let retyped_list: Vec<u32> = retyped.iter().map(|r| r.0).collect();
    to_private(&mut lw.m, &retyped_list)?;
    retype_private_chains(&mut lw.m, &retyped_ids);
    insert_prologue(&mut lw.m, entry, pro, vec![], Some(exit))?;
    // the entry point: a kernel of the lowered interface
    let gone: HashSet<u32> = lw.io.keys().copied().collect();
    drop_vars(&mut lw.m, &gone);
    finish_entry(&mut lw.m, emodel::GLCompute, &[v_lii, v_wg]);
    lw.m.modes.retain(|x| x[1] != entry);
    lw.m.modes.push(ins(
        op::OpExecutionMode,
        &[entry, emode::LocalSize, 32, 1, 1],
    ));
    Ok((to_bytes(&lw.m.words()), HullFacts { out_cp: k_out }))
}

fn to_bytes(w: &[u32]) -> Vec<u8> {
    w.iter().flat_map(|x| x.to_le_bytes()).collect()
}

fn finish_entry(m: &mut Module, model: u32, add: &[u32]) {
    let e = &m.entries[0];
    let nw = name_words(e);
    let mut v: Vec<u32> = vec![model];
    v.extend(&e[2..3 + nw]);
    v.extend(&e[3 + nw..]);
    v.extend(add);
    m.entries[0] = ins(op::OpEntryPoint, &v);
}

/// Loads the value of type `want` (32-bit scalar or vector) from words `w0..` of the uint array buffer `buf`, each word
/// zero unless `inb`
fn read_words(
    lw: &mut Low,
    buf: u32,
    w0: u32,
    want: Num,
    inb: u32,
    out: &mut Vec<Vec<u32>>,
) -> R<Access> {
    let u = lw.m.t_u32();
    let c0 = lw.m.u(0);
    let ptr = lw.m.t_ptr(sc::StorageBuffer, u);
    let mut comps = Vec::new();
    for k in 0..want.n {
        let w = if k == 0 {
            w0
        } else {
            let kc = lw.m.u(k);
            lw.bin(op::OpIAdd, u, w0, kc, out)
        };
        let p = lw.m.id();
        out.push(ins(op::OpAccessChain, &[ptr, p, buf, c0, w]));
        let v = lw.load(u, p, out);
        let s = lw.m.id();
        out.push(ins(op::OpSelect, &[u, s, inb, v, c0]));
        comps.push(s);
    }
    let bits = if want.n == 1 {
        comps[0]
    } else {
        let uv = lw.m.t_vec(u, want.n);
        let r = lw.m.id();
        let mut v = vec![uv, r];
        v.extend(&comps);
        out.push(ins(op::OpCompositeConstruct, &v));
        r
    };
    let val = if want.float || want.signed {
        let r = lw.m.id();
        out.push(ins(op::OpBitcast, &[want.ty, r, bits]));
        r
    } else {
        bits
    };
    lw.id_ty.insert(val, want.ty);
    Ok(Access::Read {
        value: (want.ty, val),
    })
}

/// A chain into float4 slot `e` of the vec4 buffer `buf`, for a value of the slot's own type `ty` (bitcast when integer)
fn out_slot(
    lw: &mut Low,
    buf: u32,
    e: u32,
    ty: u32,
    c: &Chain,
    out: &mut Vec<Vec<u32>>,
) -> R<Access> {
    let c0 = lw.m.u(0);
    let f32t = lw.m.t_f32();
    let v4 = lw.m.t_vec(f32t, 4);
    let Some(want) = num_type(&lw.m, c.ty) else {
        return lw.err("output_type");
    };
    let Some(slot_ty) = num_type(&lw.m, ty) else {
        return lw.err("output_type");
    };
    let mut idx = vec![c0, e];
    let stored = match c.comp {
        None => v4,
        Some(ci) => {
            let ci = lw.as_uint(ci, out)?;
            idx.push(ci);
            f32t
        }
    };
    if (c.comp.is_none() && want.n != 4)
        || (c.comp.is_some() && want.n != 1)
        || want.float != slot_ty.float
    {
        return lw.err("output_access_type");
    }
    let pt = lw.m.t_ptr(sc::StorageBuffer, stored);
    let conv = (!want.float).then_some((stored, op::OpBitcast));
    Ok(Access::Ptr {
        ptr_ty: pt,
        base: buf,
        idx,
        conv,
    })
}

/// Lowers a domain shader's SPIR-V into a `Vertex` module the AIR translator emits as the engine's domain vertex function
/// (`main0`; the caller asks for `main0_z` / `main0_gs` as for a vertex shader). `md` is the domain's mode
/// (`dmsh_tess.mode_bits`: the reflection's `tess.md`, from the shader's control section). Errors are `ds:<feature>`.
pub fn lower_domain(spv: &[u8], md: u32) -> R<Vec<u8>> {
    if md & !0xf != 0 || (md >> 1) & 3 == 3 {
        return Err("ds:md".into());
    }
    let mut lw = Low::new(spv, "ds", emodel::TessellationEvaluation)?;
    let entry = lw.entry_fn();
    for x in &lw.m.modes {
        if x[1] != entry {
            continue;
        }
        match x[2] {
            // the mode is the control section's (md), as the MSL path takes it; SPIR-V's is the translator's default
            emode::Triangles
            | emode::Quads
            | emode::SpacingEqual
            | emode::SpacingFractionalEven
            | emode::SpacingFractionalOdd
            | emode::VertexOrderCw
            | emode::VertexOrderCcw
            | emode::PointMode => {}
            m2 => return lw.err(format!("mode:{m2}")),
        }
    }
    let mut retyped: Vec<(u32, u32)> = Vec::new();
    let vars: Vec<Vec<u32>> =
        lw.m.globals
            .iter()
            .filter(|x| opc(x) == op::OpVariable && x[3] == sc::Input)
            .cloned()
            .collect();
    for v in &vars {
        let id = v[2];
        let (t, _) = pointee(&lw.m, v[1]).ok_or("ds:var_type")?;
        if lw.d.component.contains(&id) {
            return lw.err("component");
        }
        if let Some(b) = lw.d.builtin.get(&id).copied() {
            match b {
                bi::PrimitiveId | bi::PatchVertices => {
                    if num_type(&lw.m, t).is_none_or(|n| n.n != 1 || n.float) {
                        return lw.err("builtin_type");
                    }
                }
                bi::TessCoord => {
                    if num_type(&lw.m, t).is_none_or(|n| n.n != 3 || !n.float) {
                        return lw.err("builtin_type");
                    }
                }
                // dmsh_tess: the factors are not a domain input it rewrites (SPIRV-Cross's patch attributes)
                bi::TessLevelOuter | bi::TessLevelInner => return lw.err("tess_level_in"),
                b => return lw.err(format!("builtin_in:{b}")),
            }
            retyped.push((id, b));
            continue;
        }
        let loc = lw.d.location.get(&id).copied();
        if lw.d.patch.contains(&id) {
            match (loc, num_type(&lw.m, t)) {
                (Some(l), Some(n)) if n.n == 4 && l < PATCH_SLOTS => {
                    lw.io.insert(id, Io::DomPatchIn { slot: l, ty: t });
                }
                _ => return lw.err("patch_in_type"),
            }
            continue;
        }
        let Some((elem, _)) = array_of(&lw.m, t) else {
            return lw.err("io_not_array");
        };
        if let Some(pos) = per_vertex_position(&lw.m, &lw.d, elem) {
            let Some(pos_member) = pos else {
                return lw.err("per_vertex_no_position");
            };
            lw.io.insert(id, Io::PerVertexIn { pos_member });
            continue;
        }
        let Some(l) = loc.filter(|l| *l < 32) else {
            return lw.err("location");
        };
        match num_type(&lw.m, elem) {
            // dmsh_tess.domain: every control point input is one 4-component slot
            Some(n) if n.n == 4 => {
                lw.io.insert(id, Io::DomIn { slot: l });
            }
            _ => return lw.err("in_type"),
        }
    }
    let tv = merge_tvert(&mut lw.m)?;
    let u = lw.m.t_u32();
    let f32t = lw.m.t_f32();
    let uv4 = lw.m.t_vec(u, 4);
    let b_buf = lw.m.direct_array("dm_tbuf", u, 4, DS_BUF, true);
    let b_info =
        lw.m.direct_uniform("dm_tinfo", &[(uv4, 0), (uv4, 16)], DS_INFO);
    let v_vid = lw.m.builtin_input(u, bi::VertexIndex, "dm_vid");
    let p_prim = lw.m.private_var(u, "dm_prim");
    let p_ncp = lw.m.private_var(u, "dm_ncp");
    let p_cp = lw.m.private_var(u, "dm_cp");
    let p_pp = lw.m.private_var(u, "dm_pp");
    let c0 = lw.m.u(0);
    let mut lower = |lw: &mut Low, c: &Chain, out: &mut Vec<Vec<u32>>| -> R<Access> {
        let u = lw.m.t_u32();
        let Some(want) = num_type(&lw.m, c.ty) else {
            return lw.err("input_type");
        };
        let (slot, patch) = match c.io {
            Io::DomIn { slot, .. } => (slot, false),
            Io::PerVertexIn { .. } => (CP_SLOTS - 1, false),
            Io::DomPatchIn { slot, .. } => (slot, true),
            _ => unreachable!(),
        };
        let b = lw.m.t_bool();
        let (w0, inb) = if patch {
            let pp = lw.load(u, p_pp, out);
            let sc4 = lw.m.u(slot * 4);
            let t = lw.m.constant_true();
            (lw.bin(op::OpIAdd, u, pp, sc4, out), t)
        } else {
            // dm_cps: control point j < gl_PatchVerticesIn and < 32, else zero
            let cp = lw.as_uint(c.cp.unwrap(), out)?;
            let n = lw.load(u, p_ncp, out);
            let a = lw.bin(op::OpULessThan, b, cp, n, out);
            let c32 = lw.m.u(32);
            let b2 = lw.bin(op::OpULessThan, b, cp, c32, out);
            let inb = lw.bin(op::OpLogicalAnd, b, a, b2, out);
            let si = lw.m.id();
            out.push(ins(op::OpSelect, &[u, si, inb, cp, c0]));
            let base = lw.load(u, p_cp, out);
            let sc4 = lw.m.u(slot * 4);
            let w = lw.mad(si, CP_SLOTS * 4, base, out);
            (lw.bin(op::OpIAdd, u, w, sc4, out), inb)
        };
        let w0 = match c.comp {
            None => w0,
            Some(ci) => {
                let ci = lw.as_uint(ci, out)?;
                lw.bin(op::OpIAdd, u, w0, ci, out)
            }
        };
        read_words(lw, b_buf, w0, want, inb, out)
    };
    let retyped_ids: HashSet<u32> = retyped.iter().map(|r| r.0).collect();
    rewrite_bodies(&mut lw, &mut lower)?;
    // the prologue: the list entry, gl_TessCoord and the patch's addresses
    let mut pro = Vec::new();
    let mut fvars = Vec::new();
    let ptr_info = lw.m.t_ptr(sc::Uniform, u);
    let c1 = lw.m.u(1);
    let c2 = lw.m.u(2);
    let c3 = lw.m.u(3);
    let info = |lw: &mut Low, member: u32, comp: u32, pro: &mut Vec<Vec<u32>>| -> u32 {
        let p = lw.m.id();
        pro.push(ins(op::OpAccessChain, &[ptr_info, p, b_info, member, comp]));
        lw.load(u, p, pro)
    };
    let ptr_buf = lw.m.t_ptr(sc::StorageBuffer, u);
    let word = |lw: &mut Low, w: u32, pro: &mut Vec<Vec<u32>>| -> u32 {
        let p = lw.m.id();
        pro.push(ins(op::OpAccessChain, &[ptr_buf, p, b_buf, c0, w]));
        lw.load(u, p, pro)
    };
    let vid = lw.load(u, v_vid, &mut pro);
    let list_off = info(&mut lw, c1, c1, &mut pro);
    let c2s = lw.m.u(2);
    let list_w = lw.bin(op::OpShiftRightLogical, u, list_off, c2s, &mut pro);
    let c6 = lw.m.u(6);
    let ent = lw.bin(op::OpUDiv, u, vid, c6, &mut pro);
    let ew = lw.bin(op::OpIAdd, u, list_w, ent, &mut pro);
    let e = word(&mut lw, ew, &mut pro);
    let c12 = lw.m.u(12);
    let prim = lw.bin(op::OpShiftRightLogical, u, e, c12, &mut pro);
    pro.push(ins(op::OpStore, &[p_prim, prim]));
    let k = lw.bin(op::OpUMod, u, vid, c6, &mut pro);
    // the factors: six halves at byte dm_tinfo[1].x + gl_PrimitiveID * 12
    let lev_off = info(&mut lw, c1, c0, &mut pro);
    let lev_w = lw.bin(op::OpShiftRightLogical, u, lev_off, c2s, &mut pro);
    let lw0 = lw.mad(prim, 3, lev_w, &mut pro);
    let glsl_id = lw.m.glsl_import();
    let v2 = lw.m.t_vec(f32t, 2);
    let ptr_lev = lw.m.t_ptr(sc::Private, f32t);
    for j in 0..3u32 {
        let wj = if j == 0 {
            lw0
        } else {
            let jc = lw.m.u(j);
            lw.bin(op::OpIAdd, u, lw0, jc, &mut pro)
        };
        let bits = word(&mut lw, wj, &mut pro);
        let h2 = lw.m.id();
        pro.push(ins(
            op::OpExtInst,
            &[v2, h2, glsl_id, glsl::UnpackHalf2x16, bits],
        ));
        for (h, cidx) in [(0u32, 2 * j), (1, 2 * j + 1)] {
            let x = lw.m.id();
            pro.push(ins(op::OpCompositeExtract, &[f32t, x, h2, h]));
            let ci = lw.m.u(cidx);
            let p = lw.m.id();
            pro.push(ins(op::OpAccessChain, &[ptr_lev, p, tv.levels, ci]));
            pro.push(ins(op::OpStore, &[p, x]));
        }
    }
    let lmax_u = info(&mut lw, c1, c3, &mut pro);
    let lmax = lw.m.id();
    pro.push(ins(op::OpConvertUToF, &[f32t, lmax, lmax_u]));
    let c4095 = lw.m.u(4095);
    let eidx = lw.bin(op::OpBitwiseAnd, u, e, c4095, &mut pro);
    let mdc = lw.m.u(md);
    // dm_tvert(e & 4095, k, lmax, md): glslang's functions take their arguments through Function variables
    let mut args = Vec::new();
    for (val, pty) in [eidx, k, lmax, mdc].into_iter().zip(tv.params.iter()) {
        let fv = lw.m.id();
        fvars.push(ins(op::OpVariable, &[*pty, fv, sc::Function]));
        pro.push(ins(op::OpStore, &[fv, val]));
        args.push(fv);
    }
    if tv.params.len() != 4 {
        return lw.err("tvert_params");
    }
    let tc = lw.m.id();
    let mut call = vec![tv.ret, tc, tv.func];
    call.extend(&args);
    pro.push(ins(op::OpFunctionCall, &call));
    // gl_PatchVerticesIn = dm_tinfo[0].y; the patch's control points at float4 gl_PrimitiveID * n * 33, its slots at
    // dm_tinfo[0].z / 16 + gl_PrimitiveID * 32
    let ncp = info(&mut lw, c0, c1, &mut pro);
    pro.push(ins(op::OpStore, &[p_ncp, ncp]));
    let pn = lw.bin(op::OpIMul, u, prim, ncp, &mut pro);
    let cpw = lw.mad(pn, CP_SLOTS * 4, c0, &mut pro);
    pro.push(ins(op::OpStore, &[p_cp, cpw]));
    let z = info(&mut lw, c0, c2, &mut pro);
    let c4s = lw.m.u(4);
    let z16 = lw.bin(op::OpShiftRightLogical, u, z, c4s, &mut pro);
    let z16 = lw.bin(op::OpShiftLeftLogical, u, z16, c2s, &mut pro);
    let ppw = lw.mad(prim, PATCH_SLOTS * 4, z16, &mut pro);
    pro.push(ins(op::OpStore, &[p_pp, ppw]));
    for (v, b) in &retyped {
        let (t, _) = pointee(
            &lw.m,
            lw.m.globals
                .iter()
                .find(|x| opc(x) == op::OpVariable && x[2] == *v)
                .unwrap()[1],
        )
        .unwrap();
        let val = match *b {
            bi::TessCoord => {
                if t != tv.ret {
                    return lw.err("tess_coord_type");
                }
                tc
            }
            bi::PrimitiveId => prim,
            _ => ncp,
        };
        let val = if t == u || *b == bi::TessCoord {
            val
        } else {
            let r = lw.m.id();
            pro.push(ins(op::OpBitcast, &[t, r, val]));
            r
        };
        pro.push(ins(op::OpStore, &[*v, val]));
    }
    let retyped_list: Vec<u32> = retyped.iter().map(|r| r.0).collect();
    to_private(&mut lw.m, &retyped_list)?;
    retype_private_chains(&mut lw.m, &retyped_ids);
    insert_prologue(&mut lw.m, entry, pro, fvars, None)?;
    let gone: HashSet<u32> = lw.io.keys().copied().collect();
    drop_vars(&mut lw.m, &gone);
    finish_entry(&mut lw.m, emodel::Vertex, &[v_vid]);
    lw.m.modes.retain(|x| x[1] != entry);
    // the merged helper's functions follow the shader's: move the entry function first is not needed (any order is valid)
    Ok(to_bytes(&lw.m.words()))
}

impl Module {
    fn constant_true(&mut self) -> u32 {
        let b = self.t_bool();
        if let Some(x) = self
            .globals
            .iter()
            .find(|x| opc(x) == op::OpConstantTrue && x[1] == b)
        {
            return x[2];
        }
        let id = self.id();
        self.globals.push(ins(op::OpConstantTrue, &[b, id]));
        id
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The synthetic hull and domain (`tess/syn_hs.tesc`, `tess/syn_ds.tese`, compiled by glslang): always tested
    const SYN_HS: &[u8] = include_bytes!("tess/syn_hs.spv");
    const SYN_DS: &[u8] = include_bytes!("tess/syn_ds.spv");

    /// Real games' hull and domain shaders as the AIR emitter takes them (`<key>.spv`: the translator's SPIR-V after
    /// `single_lane`), from the folder `IBUILDER_TESS_FIXTURES` names. They are a game's shaders, transformed: the repository
    /// does not carry them (README, scripts/check-forbidden-files.sh). Unset: the tests that need them say so and pass.
    fn real_fixtures(test: &str) -> Option<Vec<(String, Vec<u8>)>> {
        let Ok(dir) = std::env::var("IBUILDER_TESS_FIXTURES") else {
            eprintln!(
                "{test}: SKIP real-game shapes: IBUILDER_TESS_FIXTURES is not set (a folder of <key>.spv, <key>_b.metal, <key>_b.json)"
            );
            return None;
        };
        let mut v: Vec<(String, Vec<u8>)> = std::fs::read_dir(&dir)
            .unwrap_or_else(|e| panic!("IBUILDER_TESS_FIXTURES={dir}: {e}"))
            .filter_map(|e| {
                let p = e.ok()?.path();
                let key = p.file_name()?.to_str()?.strip_suffix(".spv")?.to_string();
                Some((key, std::fs::read(&p).ok()?))
            })
            .collect();
        v.sort();
        assert!(!v.is_empty(), "IBUILDER_TESS_FIXTURES={dir}: no <key>.spv");
        Some(v)
    }

    /// The hulls (`model` TessellationControl) or the domains to test: the synthetic one, then the real ones if any
    fn shapes(test: &str, model: u32) -> Vec<(String, Vec<u8>)> {
        let syn = if model == emodel::TessellationControl {
            SYN_HS
        } else {
            SYN_DS
        };
        let mut v = vec![("synthetic".to_string(), syn.to_vec())];
        v.extend(
            real_fixtures(test)
                .into_iter()
                .flatten()
                .filter(|(_, b)| model_and_modes(b).0 == model),
        );
        v
    }

    fn words(b: &[u8]) -> Vec<u32> {
        b.as_chunks::<4>()
            .0
            .iter()
            .map(|c| u32::from_le_bytes(*c))
            .collect()
    }

    /// The entry's execution model and the module's execution modes
    fn model_and_modes(spv: &[u8]) -> (u32, Vec<u32>) {
        let w = words(spv);
        let (mut i, mut model, mut modes) = (5, u32::MAX, Vec::new());
        while i < w.len() {
            let n = (w[i] >> 16) as usize;
            match (w[i] & 0xffff) as u16 {
                op::OpEntryPoint => model = w[i + 1],
                op::OpExecutionMode => modes.push(w[i + 2]),
                _ => {}
            }
            i += n.max(1);
        }
        (model, modes)
    }

    /// spirv-val on a lowered module, when the tool is installed (the lowering's output must be valid SPIR-V)
    fn spirv_val(spv: &[u8]) {
        let p = std::env::temp_dir().join(format!(
            "ibnx-tess-{}-{}.spv",
            std::process::id(),
            spv.len()
        ));
        std::fs::write(&p, spv).unwrap();
        let r = std::process::Command::new("spirv-val")
            .arg("--target-env")
            .arg("vulkan1.1")
            .arg(&p)
            .output();
        let _ = std::fs::remove_file(&p);
        if let Ok(o) = r {
            assert!(
                o.status.success(),
                "spirv-val: {}",
                String::from_utf8_lossy(&o.stderr)
            );
        }
    }

    #[test]
    fn hulls_lower_to_a_compute_kernel() {
        for (k, spv) in shapes(
            "hulls_lower_to_a_compute_kernel",
            emodel::TessellationControl,
        ) {
            let (low, facts) = lower_hull(&spv).unwrap_or_else(|e| panic!("{k}: {e}"));
            assert_eq!(facts.out_cp, 3, "{k}");
            let (model, modes) = model_and_modes(&low);
            assert_eq!(model, emodel::GLCompute, "{k}");
            assert_eq!(modes, vec![emode::LocalSize], "{k}");
            spirv_val(&low);
            // the hull is not a domain
            assert!(lower_domain(&spv, 1).unwrap_err().starts_with("ds:"), "{k}");
        }
    }

    #[test]
    fn domains_lower_to_a_vertex_function() {
        for (k, spv) in shapes(
            "domains_lower_to_a_vertex_function",
            emodel::TessellationEvaluation,
        ) {
            let low = lower_domain(&spv, 1).unwrap_or_else(|e| panic!("{k}: {e}"));
            let (model, modes) = model_and_modes(&low);
            assert_eq!(model, emodel::Vertex, "{k}");
            assert!(modes.is_empty(), "{k}: {modes:?}");
            spirv_val(&low);
            assert!(lower_hull(&spv).unwrap_err().starts_with("hs:"), "{k}");
        }
    }

    #[test]
    fn other_stages_are_refused_with_a_reason() {
        let cs = TVERT_SPV;
        assert!(lower_hull(cs).unwrap_err().starts_with("hs:"));
        assert!(lower_domain(cs, 1).unwrap_err().starts_with("ds:"));
        assert!(lower_hull(&[1, 2, 3]).unwrap_err().starts_with("hs:"));
    }

    /// Every lowered shape goes through the translator with the options build.rs gives it
    #[test]
    fn lowered_shapes_translate() {
        for (k, spv) in shapes("lowered_shapes_translate", emodel::TessellationControl) {
            let (low, _) = lower_hull(&spv).unwrap();
            let lib = crate::translate_spirv(&low, &crate::TranslateOptions::default())
                .unwrap_or_else(|e| panic!("{k}: {e}"));
            assert!(lib.starts_with(b"MTLB"), "{k}");
        }
        for (k, spv) in shapes("lowered_shapes_translate", emodel::TessellationEvaluation) {
            let low = lower_domain(&spv, 1).unwrap();
            let opts = crate::TranslateOptions {
                emit_vs_depth_variants: true,
                emit_vs_geometry_capture: true,
                ..Default::default()
            };
            let lib = crate::translate_spirv(&low, &opts).unwrap_or_else(|e| panic!("{k}: {e}"));
            assert!(lib.starts_with(b"MTLB"), "{k}");
        }
    }

    /// The committed SPIR-V is its GLSL source compiled (when glslangValidator is installed)
    #[test]
    fn committed_spv_is_current() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/src/tess");
        for (src, spv) in [
            ("dm_tvert.comp", TVERT_SPV),
            ("syn_hs.tesc", SYN_HS),
            ("syn_ds.tese", SYN_DS),
        ] {
            let out =
                std::env::temp_dir().join(format!("ibnx-tess-{}-{src}.spv", std::process::id()));
            let Ok(o) = std::process::Command::new("glslangValidator")
                .args([
                    "-V",
                    "--target-env",
                    "vulkan1.1",
                    &format!("{dir}/{src}"),
                    "-o",
                ])
                .arg(&out)
                .output()
            else {
                eprintln!("committed_spv_is_current: SKIP: no glslangValidator");
                return;
            };
            assert!(
                o.status.success(),
                "{src}: {}",
                String::from_utf8_lossy(&o.stdout)
            );
            let got = std::fs::read(&out).unwrap();
            let _ = std::fs::remove_file(&out);
            assert!(
                got == spv,
                "regenerate the .spv of src/tess/{src} (the command is in its header)"
            );
        }
    }

    /// TESS_MSL (the MSL path's and the engine's expansion kernel's subdivision), from ibuilder-shader's generated text
    #[cfg(target_os = "macos")]
    fn tess_msl() -> &'static str {
        let t = include_str!("../../ibuilder-shader/src/finish/tess_text.rs");
        let a = t.find("pub const TESS_MSL: &str = r#####\"").unwrap()
            + "pub const TESS_MSL: &str = r#####\"".len();
        let b = a + t[a..].find("\"#####").unwrap();
        &t[a..b]
    }

    /// exact for the test's factors (multiples of 1/8 below 128)
    #[cfg(target_os = "macos")]
    fn half_from_f32(x: f32) -> u16 {
        if x == 0.0 {
            return 0;
        }
        let b = x.to_bits();
        let e = ((b >> 23) & 0xff) as i32 - 127 + 15;
        assert!((1..31).contains(&e), "half range: {x}");
        let m = (b >> 13) & 0x3ff;
        assert_eq!(b & 0x1fff, 0, "half exact: {x}");
        (((b >> 16) & 0x8000) | ((e as u32) << 10) | m) as u16
    }

    #[cfg(target_os = "macos")]
    struct Rng(u32);
    #[cfg(target_os = "macos")]
    impl Rng {
        fn next(&mut self) -> u32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 17;
            self.0 ^= self.0 << 5;
            self.0
        }
    }

    /// dm_tvert's GLSL port, merged into every lowered domain, against TESS_MSL's on the GPU: the AIR from the harness of
    /// dm_tvert.comp and the MSL kernel compute the same tessellation coordinate for every corner of every list entry of
    /// random patches (all spacings, both domains, both windings, zero / fractional / clamped factors).
    #[cfg(target_os = "macos")]
    #[test]
    fn gpu_tvert_matches_tess_msl() {
        use crate::{OracleTessBuf, OracleTessRun, oracle_run_tess};
        // the harness with its two buffers moved to direct [[buffer(1)]], [[buffer(2)]]
        let mut w = words(TVERT_SPV);
        let mut i = 5;
        while i < w.len() {
            let n = (w[i] >> 16) as usize;
            if (w[i] & 0xffff) as u16 == op::OpDecorate {
                if w[i + 2] == deco::DescriptorSet {
                    w[i + 3] = DIRECT_SET;
                } else if w[i + 2] == deco::Binding {
                    w[i + 3] += 1;
                }
            }
            i += n;
        }
        let air = crate::translate_spirv(&to_bytes(&w), &crate::TranslateOptions::default())
            .expect("translate harness");
        let msl = format!(
            "#include <metal_stdlib>\nusing namespace metal;\n{}\nkernel void k(device const uint4* a [[buffer(1)]], device float4* o [[buffer(2)]], uint i [[thread_position_in_grid]])\n{{\n    device const half* L = (device const half*)((device const uint*)(a + 2u * i) + 2);\n    float lmax = as_type<float>(a[2u * i + 1u].y); uint md = a[2u * i + 1u].z;\n    o[i] = float4(dm_tvert(a[2u * i].x, a[2u * i].y, L, lmax, md), as_type<float>(dm_tcount(L, lmax, md)));\n}}\n",
            tess_msl()
        );
        const N: usize = 4096;
        let mut rng = Rng(0x1234_5678);
        let lvl = |r: &mut Rng| -> f32 {
            match r.next() % 8 {
                0 => 0.0,
                1 => 1.0,
                2 => 70.0, // past lmax: clamped
                _ => (r.next() % 160) as f32 / 8.0,
            }
        };
        // pass 1: each row's patch with e = 0, to learn the patch's entry count from dm_tcount
        let mut rows: Vec<[u32; 8]> = (0..N)
            .map(|_| {
                let md = [0u32, 1, 2, 3, 4, 5, 8, 9, 10, 11, 12, 13][(rng.next() % 12) as usize];
                let l: Vec<u16> = (0..6).map(|_| half_from_f32(lvl(&mut rng))).collect();
                let lmax: f32 = if rng.next().is_multiple_of(2) {
                    64.0
                } else {
                    16.0
                };
                [
                    0,
                    rng.next() % 6,
                    u32::from(l[0]) | u32::from(l[1]) << 16,
                    u32::from(l[2]) | u32::from(l[3]) << 16,
                    u32::from(l[4]) | u32::from(l[5]) << 16,
                    lmax.to_bits(),
                    md,
                    0,
                ]
            })
            .collect();
        let run = |lib: Result<&[u8], &str>, entry: &str, rows: &[[u32; 8]]| -> Vec<[f32; 4]> {
            let data: Vec<u8> = rows
                .iter()
                .flatten()
                .flat_map(|x| x.to_le_bytes())
                .collect();
            let mut bufs = vec![
                OracleTessBuf {
                    index: 1,
                    data,
                    out: false,
                    addr_of: None,
                },
                OracleTessBuf {
                    index: 2,
                    data: vec![0; N * 16],
                    out: true,
                    addr_of: None,
                },
            ];
            oracle_run_tess(
                lib,
                entry,
                OracleTessRun::Kernel {
                    groups: (N / 64) as u32,
                    threads: 64,
                    tg_mem: 0,
                },
                &mut bufs,
                1,
            )
            .unwrap_or_else(|e| panic!("{entry}: {e}"));
            words(&bufs[1].data)
                .chunks(4)
                .map(|c| [0, 1, 2, 3].map(|j| f32::from_bits(c[j])))
                .collect()
        };
        let counts = run(Err(&msl), "k", &rows);
        for (r, c) in rows.iter_mut().zip(&counts) {
            let n = c[3].to_bits();
            assert!(n >= 1, "dm_tcount 0");
            r[0] = rng.next() % n;
        }
        let want = run(Err(&msl), "k", &rows);
        let got = run(Ok(&air), "main0", &rows);
        let mut fracs = 0;
        for (j, (a, b)) in got.iter().zip(&want).enumerate() {
            for c in 0..3 {
                assert!(
                    (a[c] - b[c]).abs() <= 1e-5,
                    "row {j} {:?}: AIR {:?} MSL {:?}",
                    rows[j],
                    &a[..3],
                    &b[..3]
                );
                if b[c] != 0.0 && b[c] != 1.0 {
                    fracs += 1;
                }
            }
        }
        // the sample is not degenerate: most rows land inside the patch
        assert!(fracs > N, "only {fracs} interior coordinates");
    }

    #[cfg(target_os = "macos")]
    fn f32s(b: &[u8]) -> Vec<f32> {
        words(b).into_iter().map(f32::from_bits).collect()
    }

    #[cfg(target_os = "macos")]
    fn half_to_f32(h: u16) -> f32 {
        let (e, m) = (((h >> 10) & 0x1f) as i32, (h & 0x3ff) as f32);
        let v = if e == 0 {
            m / 1024.0 * 2f32.powi(-14)
        } else {
            (1.0 + m / 1024.0) * 2f32.powi(e - 15)
        };
        if h & 0x8000 != 0 { -v } else { v }
    }

    #[cfg(target_os = "macos")]
    fn assert_close(what: &str, got: &[f32], want: &[f32]) {
        for (i, (g, w)) in got.iter().zip(want).enumerate() {
            assert!(
                (g - w).abs() <= 1e-4 * w.abs().max(1.0),
                "{what}[{i}]: AIR {g}, expected {w}"
            );
        }
    }

    /// The synthetic hull, lowered and translated, run as nvn_tess.inc dispatches a hull: every factor, output control point
    /// and patch output is the one syn_hs.tesc computes from the capture records, recomputed here on the CPU (patches of 3
    /// and of 5 input control points: control point 4 reads as zero past the patch, as dmsh_tess's dm_gin).
    #[cfg(target_os = "macos")]
    #[test]
    fn gpu_synthetic_hull_follows_the_engine_abi() {
        use crate::{OracleTessBuf, OracleTessRun, oracle_run_tess};
        let (low, facts) = lower_hull(SYN_HS).unwrap();
        let lib = crate::translate_spirv(&low, &crate::TranslateOptions::default()).unwrap();
        let k = facts.out_cp;
        for ps in [3u32, 5] {
            let (np, records) = (4u32, 9u32);
            let mut rng = Rng(0xabcd_0123 ^ ps);
            let tidx: Vec<u32> = (0..np * ps).map(|_| rng.next() % records).collect();
            let tcap: Vec<f32> = (0..records * CAPTURE_WORDS)
                .map(|_| (rng.next() % 4096) as f32 / 256.0 - 8.0)
                .collect();
            let le = |v: &[u32]| -> Vec<u8> { v.iter().flat_map(|x| x.to_le_bytes()).collect() };
            let mut bufs = vec![
                OracleTessBuf {
                    index: HS_INDEX,
                    data: le(&tidx),
                    out: false,
                    addr_of: None,
                },
                OracleTessBuf {
                    index: HS_CAPTURE,
                    data: le(&tcap.iter().map(|f| f.to_bits()).collect::<Vec<_>>()),
                    out: false,
                    addr_of: None,
                },
                OracleTessBuf {
                    index: HS_LEVELS,
                    data: vec![0; (np * 12) as usize],
                    out: true,
                    addr_of: None,
                },
                OracleTessBuf {
                    index: HS_PATCH,
                    data: vec![0; (np * PATCH_SLOTS * 16) as usize],
                    out: true,
                    addr_of: None,
                },
                OracleTessBuf {
                    index: HS_OUT,
                    data: vec![0; (np * k * CP_SLOTS * 16) as usize],
                    out: true,
                    addr_of: None,
                },
                OracleTessBuf {
                    index: HS_PARAMS,
                    data: le(&[ps, np, 0, 0]),
                    out: false,
                    addr_of: None,
                },
            ];
            oracle_run_tess(
                Ok(&lib),
                "main0",
                OracleTessRun::Kernel {
                    groups: np,
                    threads: ps.max(k),
                    tg_mem: 0,
                },
                &mut bufs,
                1,
            )
            .unwrap();
            let (lev, patch, out) = (&bufs[2].data, f32s(&bufs[3].data), f32s(&bufs[4].data));
            for p in 0..np {
                // input control point j's capture words w..w+4 (zero past the patch)
                let rec = |j: u32, w: u32| -> [f32; 4] {
                    if j >= ps {
                        return [0.0; 4];
                    }
                    let r = (tidx[(p * ps + j) as usize] * CAPTURE_WORDS + w) as usize;
                    [tcap[r], tcap[r + 1], tcap[r + 2], tcap[r + 3]]
                };
                for i in 0..k {
                    let (a, c, a4, pos) = (rec(i, 16), rec((i + 1) % 3, 24), rec(4, 16), rec(i, 0));
                    let extra = [i as f32, p as f32, ps as f32, 0.0];
                    let b: Vec<f32> = (0..4)
                        .map(|n| a[n] * 2.0 + c[n] + extra[n] + a4[n])
                        .collect();
                    let base = ((p * k + i) * CP_SLOTS * 4) as usize;
                    assert_close(
                        &format!("ps={ps} patch {p} cp {i} location 0"),
                        &out[base..base + 4],
                        &b,
                    );
                    let pw = base + 32 * 4;
                    assert_close(
                        &format!("ps={ps} patch {p} cp {i} position"),
                        &out[pw..pw + 4],
                        &[pos[3], pos[2], pos[1], pos[0]],
                    );
                }
                let l: Vec<f32> = (0..6)
                    .map(|n| {
                        let o = (p * 12) as usize + 2 * n;
                        half_to_f32(u16::from_le_bytes([lev[o], lev[o + 1]]))
                    })
                    .collect();
                let want = [1.0 + rec(0, 16)[0].abs(), 2.0, 3.5, 7.0, 4.0, 5.0];
                for n in 0..6 {
                    assert!(
                        (l[n] - want[n]).abs() <= want[n] * 1e-3,
                        "ps={ps} patch {p} factor {n}: {} vs {}",
                        l[n],
                        want[n]
                    );
                }
                let pp = ((p * PATCH_SLOTS + 1) * 4) as usize;
                assert_close(
                    &format!("ps={ps} patch {p} patch output"),
                    &patch[pp..pp + 4],
                    &[p as f32, 1.0, 2.0, 3.0],
                );
            }
        }
    }

    /// The synthetic domain, lowered and translated, drawn through its capture entry as nvn_tess.inc draws a domain: for every
    /// corner of every list entry of its patches, the outputs are syn_ds.tese's of TESS_MSL's tessellation coordinate (the
    /// MSL path's and the expansion kernel's), recomputed here from the control points and patch outputs in dm_tbuf
    #[cfg(target_os = "macos")]
    #[test]
    fn gpu_synthetic_domain_follows_the_engine_abi() {
        use crate::{OracleTessBuf, OracleTessRun, oracle_run_tess};
        let low = lower_domain(SYN_DS, 1).unwrap();
        let opts = crate::TranslateOptions {
            emit_vs_depth_variants: true,
            emit_vs_geometry_capture: true,
            ..Default::default()
        };
        let lib = crate::translate_spirv(&low, &opts).unwrap();
        for e in ["main0", "main0_z"] {
            crate::oracle_verify_pso(&lib, e, None).unwrap_or_else(|x| panic!("{e}: {x}"));
        }
        let (np, ncp, lmax, md) = (3u32, 3u32, 64u32, 1u32);
        let mut rng = Rng(0x5eed_7e55);
        let cp: Vec<f32> = (0..np * ncp * CP_SLOTS * 4)
            .map(|_| (rng.next() % 4096) as f32 / 256.0 - 8.0)
            .collect();
        let patch: Vec<f32> = (0..np * PATCH_SLOTS * 4)
            .map(|_| (rng.next() % 4096) as f32 / 256.0 - 8.0)
            .collect();
        // factors 1, 2.5, 3, 4.25, 7, 5 as halves
        const H: [u16; 6] = [0x3c00, 0x4100, 0x4200, 0x4440, 0x4700, 0x4500];
        let levels: Vec<u16> = (0..np * 6).map(|_| H[(rng.next() % 6) as usize]).collect();
        let lv_bytes: Vec<u8> = levels.iter().flat_map(|h| h.to_le_bytes()).collect();
        // the list (TESS_MSL's dm_tcount entries a patch) and each vertex's coordinate (dm_tvert), from the MSL
        let msl = format!(
            "#include <metal_stdlib>\nusing namespace metal;\n{}\nkernel void c(device const half* L [[buffer(1)]], device uint* o [[buffer(2)]], uint i [[thread_position_in_grid]]) {{ o[i] = dm_tcount(L + 6u * i, {lmax}.0f, {md}u); }}\nkernel void v(device const half* L [[buffer(1)]], device const uint* list [[buffer(3)]], device float4* o [[buffer(2)]], uint i [[thread_position_in_grid]]) {{ uint e = list[i / 6u]; o[i] = float4(dm_tvert(e & 4095u, i % 6u, L + 6u * (e >> 12), {lmax}.0f, {md}u), 0.0f); }}\n",
            tess_msl()
        );
        let mut cb = vec![
            OracleTessBuf {
                index: 1,
                data: lv_bytes.clone(),
                out: false,
                addr_of: None,
            },
            OracleTessBuf {
                index: 2,
                data: vec![0; np as usize * 4],
                out: true,
                addr_of: None,
            },
        ];
        oracle_run_tess(
            Err(&msl),
            "c",
            OracleTessRun::Kernel {
                groups: np,
                threads: 1,
                tg_mem: 0,
            },
            &mut cb,
            0,
        )
        .unwrap();
        let list: Vec<u32> = words(&cb[1].data)
            .iter()
            .enumerate()
            .flat_map(|(p, &n)| (0..n).map(move |e| (p as u32) << 12 | e))
            .collect();
        let nv = list.len() as u32 * 6;
        assert!(nv > 6 * np, "degenerate patches");
        let list_bytes: Vec<u8> = list.iter().flat_map(|x| x.to_le_bytes()).collect();
        let mut vb = vec![
            OracleTessBuf {
                index: 1,
                data: lv_bytes.clone(),
                out: false,
                addr_of: None,
            },
            OracleTessBuf {
                index: 3,
                data: list_bytes.clone(),
                out: false,
                addr_of: None,
            },
            OracleTessBuf {
                index: 2,
                data: vec![0; nv as usize * 16],
                out: true,
                addr_of: None,
            },
        ];
        oracle_run_tess(
            Err(&msl),
            "v",
            OracleTessRun::Kernel {
                groups: nv,
                threads: 1,
                tg_mem: 0,
            },
            &mut vb,
            0,
        )
        .unwrap();
        let tc = f32s(&vb[2].data);
        // dm_tbuf: control points, patch outputs, factors, list; dm_tinfo: their offsets
        let mut tbuf: Vec<u8> = cp
            .iter()
            .chain(&patch)
            .flat_map(|f| f.to_le_bytes())
            .collect();
        let patch_off = (cp.len() * 4) as u32;
        let lev_off = tbuf.len() as u32;
        tbuf.extend(&lv_bytes);
        while !tbuf.len().is_multiple_of(16) {
            tbuf.push(0);
        }
        let list_off = tbuf.len() as u32;
        tbuf.extend(&list_bytes);
        let tinfo: Vec<u8> = [0, ncp, patch_off, 0, lev_off, list_off, 0, lmax]
            .iter()
            .flat_map(|x| x.to_le_bytes())
            .collect();
        // dm_geometry_capture { device uint* dst; uint4 info; uint stride; short slot[144]; }: word k of vertex v at v * 144 + k
        let mut gs = vec![0u8; 336];
        for (o, w) in [(16, 0u32), (20, nv), (24, 0), (28, 1), (32, CAPTURE_WORDS)] {
            gs[o..o + 4].copy_from_slice(&w.to_le_bytes());
        }
        for k in 0..CAPTURE_WORDS as usize {
            gs[36 + 2 * k..38 + 2 * k].copy_from_slice(&(k as i16).to_le_bytes());
        }
        let mut bufs = vec![
            OracleTessBuf {
                index: DS_BUF,
                data: tbuf,
                out: false,
                addr_of: None,
            },
            OracleTessBuf {
                index: DS_INFO,
                data: tinfo,
                out: false,
                addr_of: None,
            },
            OracleTessBuf {
                index: 13,
                data: gs,
                out: false,
                addr_of: Some(3),
            },
            OracleTessBuf {
                index: 30,
                data: vec![0; (nv * CAPTURE_WORDS * 4) as usize],
                out: true,
                addr_of: None,
            },
        ];
        oracle_run_tess(
            Ok(&lib),
            "main0_gs",
            OracleTessRun::Vertex { vertices: nv },
            &mut bufs,
            0,
        )
        .unwrap();
        let cap = f32s(&bufs[3].data);
        for v in 0..nv as usize {
            let p = list[v / 6] >> 12;
            let u = &tc[4 * v..4 * v + 3];
            let cps = |i: u32, slot: u32| -> &[f32] {
                let b = (((p * ncp + i) * CP_SLOTS + slot) * 4) as usize;
                &cp[b..b + 4]
            };
            let pp = &patch[((p * PATCH_SLOTS + 1) * 4) as usize..][..4];
            let blend = |slot: u32| -> Vec<f32> {
                (0..4)
                    .map(|n| {
                        u[0] * cps(0, slot)[n] + u[1] * cps(1, slot)[n] + u[2] * cps(2, slot)[n]
                    })
                    .collect()
            };
            let o: Vec<f32> = blend(0)
                .iter()
                .zip(pp)
                .map(|(b, q)| b + q * p as f32)
                .collect();
            let w = &cap[v * CAPTURE_WORDS as usize..];
            assert_close(&format!("vertex {v} location 0"), &w[16..20], &o);
            assert_close(
                &format!("vertex {v} location 1"),
                &w[20..24],
                &[u[0], u[1], u[2], ncp as f32],
            );
            let pos = blend(32);
            assert_close(
                &format!("vertex {v} position xyw"),
                &[w[0], w[1], w[3]],
                &[pos[0], pos[1], pos[3]],
            );
        }
    }

    #[test]
    fn truncated_type_opcodes_return_none_without_panicking() {
        let mut m = Module::parse(&make_minimal_spv()).unwrap_or_else(|_| Module {
            header: [0x07230203, 0x00010000, 0, 10, 0],
            caps: vec![],
            exts: vec![],
            imports: vec![],
            memmodel: vec![],
            entries: vec![],
            modes: vec![],
            debug: vec![],
            annos: vec![],
            globals: vec![],
            funcs: vec![],
        });
        // Truncated OpTypeInt (needs 4 words), OpTypeFloat (needs 3), OpTypeVector (needs 4), OpTypePointer (needs 4), OpTypeArray (needs 4).
        m.globals.push(vec![op::OpTypeInt as u32 | (2 << 16), 1]);
        m.globals.push(vec![op::OpTypeFloat as u32 | (2 << 16), 2]);
        m.globals.push(vec![op::OpTypeVector as u32 | (2 << 16), 3]);
        m.globals
            .push(vec![op::OpTypePointer as u32 | (2 << 16), 4]);
        m.globals.push(vec![op::OpTypeArray as u32 | (2 << 16), 5]);
        assert!(num_type(&m, 1).is_none());
        assert!(num_type(&m, 2).is_none());
        assert!(num_type(&m, 3).is_none());
        assert!(pointee(&m, 4).is_none());
        assert!(array_of(&m, 5).is_none());
    }

    #[test]
    fn domain_without_control_point_inputs_reading_patch_vertices_lowers_and_translates() {
        // upstream 29bcd404f: domain shader reading BuiltIn PatchVertices and BuiltIn TessCoord
        // with zero control-point inputs (and optional patch input) lowers via dm_tinfo[0].y and translates to AIR.
        for with_patch_in in [false, true] {
            let mut m = Module {
                header: [0x0723_0203, 0x0001_0300, 0, 30, 0],
                caps: vec![ins(op::OpCapability, &[1]), ins(op::OpCapability, &[10])], // Shader, Tessellation
                exts: vec![],
                imports: vec![],
                memmodel: vec![ins(op::OpMemoryModel, &[0, 1])], // Logical GLSL450
                entries: vec![],
                modes: vec![
                    ins(op::OpExecutionMode, &[1, emode::Triangles]),
                    ins(op::OpExecutionMode, &[1, emode::SpacingEqual]),
                    ins(op::OpExecutionMode, &[1, emode::VertexOrderCcw]),
                ],
                debug: vec![],
                annos: vec![
                    ins(op::OpDecorate, &[10, deco::BuiltIn, bi::TessCoord]),
                    ins(op::OpDecorate, &[11, deco::BuiltIn, bi::PatchVertices]),
                    ins(op::OpMemberDecorate, &[8, 0, deco::BuiltIn, bi::Position]),
                    ins(op::OpDecorate, &[8, deco::Block]),
                ],
                globals: vec![
                    ins(op::OpTypeVoid, &[2]),
                    ins(op::OpTypeFunction, &[3, 2]),
                    ins(op::OpTypeFloat, &[4, 32]),
                    ins(op::OpTypeInt, &[5, 32, 0]),
                    ins(op::OpTypeVector, &[6, 4, 3]),
                    ins(op::OpTypeVector, &[7, 4, 4]),
                    ins(op::OpTypeStruct, &[8, 7]),
                    ins(op::OpTypePointer, &[9, sc::Input, 6]),
                    ins(op::OpTypePointer, &[12, sc::Input, 5]),
                    ins(op::OpTypePointer, &[13, sc::Output, 8]),
                    ins(op::OpTypePointer, &[14, sc::Output, 7]),
                    ins(op::OpConstant, &[5, 15, 0]),
                    ins(op::OpVariable, &[9, 10, sc::Input]),
                    ins(op::OpVariable, &[12, 11, sc::Input]),
                    ins(op::OpVariable, &[13, 16, sc::Output]),
                ],
                funcs: vec![],
            };
            let mut iface = vec![10u32, 11, 16];
            if with_patch_in {
                m.annos.push(ins(op::OpDecorate, &[18, deco::Location, 3]));
                m.annos.push(ins(op::OpDecorate, &[18, deco::Patch]));
                m.globals.push(ins(op::OpTypePointer, &[17, sc::Input, 7]));
                m.globals.push(ins(op::OpVariable, &[17, 18, sc::Input]));
                iface.push(18);
            }
            let mut ep = vec![emodel::TessellationEvaluation, 1, 0x6E69_616D, 0]; // "main"
            ep.extend_from_slice(&iface);
            m.entries.push(ins(op::OpEntryPoint, &ep));
            let mut f = vec![
                ins(op::OpFunction, &[2, 1, 0, 3]),
                ins(op::OpLabel, &[20]),
                ins(op::OpLoad, &[6, 21, 10]),
                ins(op::OpLoad, &[5, 22, 11]),
                ins(op::OpConvertUToF, &[4, 23, 22]),
                ins(op::OpCompositeExtract, &[4, 24, 21, 0]),
                ins(op::OpCompositeExtract, &[4, 25, 21, 1]),
                ins(op::OpCompositeExtract, &[4, 26, 21, 2]),
                ins(op::OpCompositeConstruct, &[7, 27, 24, 25, 26, 23]),
            ];
            let pos_val = if with_patch_in {
                f.push(ins(op::OpLoad, &[7, 28, 18]));
                f.push(ins(op::OpFAdd, &[7, 29, 27, 28]));
                29
            } else {
                27
            };
            f.push(ins(op::OpAccessChain, &[14, 19, 16, 15]));
            f.push(ins(op::OpStore, &[19, pos_val]));
            f.push(ins(op::OpReturn, &[]));
            f.push(ins(op::OpFunctionEnd, &[]));
            m.funcs.push(f);
            let spv: Vec<u8> = m.words().iter().flat_map(|w| w.to_le_bytes()).collect();
            let low = lower_domain(&spv, 1).expect("lower_domain");
            spirv_val(&low);
            let opts = crate::TranslateOptions {
                emit_vs_depth_variants: true,
                emit_vs_geometry_capture: true,
                ..Default::default()
            };
            let lib = crate::translate_spirv(&low, &opts).expect("translate_spirv");
            assert!(lib.starts_with(b"MTLB"));
        }
    }

    fn make_minimal_spv() -> Vec<u8> {
        Vec::new()
    }
}
