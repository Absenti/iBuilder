//! AIR for the Vulkan and OpenGL layers: the SPIR-V of a function the AIR compiler (`ibuilder-air`) can translate with the same interface the MSL path gives the
//! host's layer (`dm/gfx/vk/hle_vk.m` binds directly by slot; `dm/gfx/gl/hle_gl.m` binds a Tier 1 argument buffer at `[[buffer(0)]]`), and nothing else. The host's
//! `layer_msl.h` (engine-patches-next/0647) loads `<DM_MSL_DIR>/<api>/air/<name>.metallib` before `<DM_MSL_DIR>/<api>/msl/<name>.metal`; a function without its
//! `.metallib` (or one that does not load, or lacks the function) keeps the Metal source, so every refusal here is safe.
//!
//! Vulkan (`vk_module`, `BindingMode::Direct`): compute, fragment, and base vertex shaders (`--flip-vert-y` via `flip_vert_y`). The push-constant block becomes a
//! uniform block at `[[buffer(pc_slot)]]`. Viewport variants (`_vp<n>`) and dual-source variants (`_d`) keep their Metal source.
//!
//! OpenGL (`gl_module`, `BindingMode::ArgumentBuffer`): vertex (`--fixup-clipspace` via `fixup_clipspace`) and fragment shaders, with `argbuf0_layout` matching
//! SPIRV-Cross's `spvDescriptorSetBuffer0` `[[id(N)]]` slots and `use_opname_for_user_attr` matching `gl.rs`'s `user(<name>)` varying names.

use std::collections::{HashMap, HashSet};

const OP_NAME: u32 = 5;
const OP_EXT_INST_IMPORT: u32 = 11;
const OP_CAPABILITY: u32 = 17;
const OP_EXTENSION: u32 = 10;
const OP_MEMORY_MODEL: u32 = 14;
const OP_ENTRY_POINT: u32 = 15;
const OP_EXECUTION_MODE: u32 = 16;
const OP_EXECUTION_MODE_ID: u32 = 331;
const OP_DEBUG: [u32; 7] = [2, 3, 4, 5, 6, 7, 330];
const OP_TYPE_BOOL: u32 = 20;
const OP_TYPE_INT: u32 = 21;
const OP_TYPE_FLOAT: u32 = 22;
const OP_TYPE_VECTOR: u32 = 23;
const OP_TYPE_IMAGE: u32 = 25;
const OP_TYPE_SAMPLED_IMAGE: u32 = 27;
const OP_TYPE_ARRAY: u32 = 28;
const OP_TYPE_RTARRAY: u32 = 29;
const OP_TYPE_STRUCT: u32 = 30;
const OP_TYPE_POINTER: u32 = 32;
const OP_SPEC_FIRST: u32 = 48; // OpSpecConstantTrue .. OpSpecConstantOp (52)
const OP_SPEC_LAST: u32 = 52;
const OP_VARIABLE: u32 = 59;
const OP_DECORATE: u32 = 71;
const OP_MEMBER_DECORATE: u32 = 72;

const DEC_BUILTIN: u32 = 11;
const DEC_NON_WRITABLE: u32 = 24;
const DEC_NON_READABLE: u32 = 25;
const DEC_COMPONENT: u32 = 31;
const DEC_BINDING: u32 = 33;
const DEC_SET: u32 = 34;

const BI_VERTEX_INDEX: u32 = 42;
const BI_INSTANCE_INDEX: u32 = 43;
const BI_BASE_VERTEX: u32 = 4424;
const BI_BASE_INSTANCE: u32 = 4425;

const SC_UNIFORM_CONSTANT: u32 = 0;
const SC_INPUT: u32 = 1;
const SC_UNIFORM: u32 = 2;
const SC_OUTPUT: u32 = 3;
const SC_WORKGROUP: u32 = 4;
const SC_PRIVATE: u32 = 6;
const SC_FUNCTION: u32 = 7;
const SC_PUSH_CONSTANT: u32 = 9;
const SC_STORAGE_BUFFER: u32 = 12;

const DIM_1D: u32 = 0;
const DIM_SUBPASS: u32 = 6;

const CAP_PHYSICAL_STORAGE_BUFFER: u32 = 5347;

/// One member of `spvDescriptorSetBuffer0` (`[[id(arg_id)]]`, array length `n` or 0).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AirArgSlot {
    pub name: String,
    pub arg_id: u32,
    pub n: u32,
}

/// The AIR compiler the caller brings: a job and its function name to the `.metallib`, or why not.
pub type TranslateFn<'a> = dyn Fn(&AirJob, &str) -> Result<Vec<u8>, String> + Sync + 'a;

/// One shader eligible for AIR compilation (`<out>/<api>/air/<name>.metallib`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AirJob {
    /// File stem (without `.metallib`), e.g. `<key>` for Vulkan or `<key>_v` / `<key>_f` for OpenGL.
    pub name: String,
    /// Validated SPIR-V bytes ready for `ibuilder-air`.
    pub spv: Vec<u8>,
    /// True for OpenGL (`BindingMode::ArgumentBuffer`), false for Vulkan (`BindingMode::Direct`).
    pub argument_buffer: bool,
    pub expected_argbuf0_slots: Option<u32>,
    pub argbuf0_layout: Option<Vec<AirArgSlot>>,
    /// Vulkan vertex shaders: negate `gl_Position.y`.
    pub flip_vert_y: bool,
    /// OpenGL vertex shaders: `gl_Position.z = 0.5*z + 0.5*w` on the entry point.
    pub fixup_clipspace: bool,
    /// OpenGL shaders: emit `user(<OpName>)` instead of `user(locn<N>)`.
    pub use_opname_for_user_attr: bool,
}

/// What `vk::one` knows of a module when it decides: the stage (`comp`, `frag`, `vert`), whether some set went to an argument buffer, the push constants' slot.
pub struct VkAirIn<'a> {
    pub words: &'a [u32],
    pub stage: &'a str,
    pub argument_buffers: bool,
    pub pc_slot: Option<usize>,
}

/// What `gl::translate` knows of a module when it decides: the SPIR-V words after `argument_names`, the stage (`vert` / `frag`), and the varying rename map.
pub struct GlAirIn<'a> {
    pub words: &'a [u32],
    pub stage: &'a str,
    pub renamed: &'a HashMap<String, String>,
}

fn instrs(words: &[u32]) -> Option<Vec<(usize, u32, usize)>> {
    let mut out = Vec::new();
    let mut i = 5;
    while i < words.len() {
        let (op, n) = (words[i] & 0xffff, (words[i] >> 16) as usize);
        if n == 0 || i + n > words.len() {
            return None;
        }
        out.push((i, op, n));
        i += n;
    }
    (words.len() >= 5).then_some(out)
}

fn decode_spv_str(words: &[u32]) -> String {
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

fn encode_spv_str(s: &str) -> Vec<u32> {
    let mut bytes = s.as_bytes().to_vec();
    bytes.push(0);
    while !bytes.len().is_multiple_of(4) {
        bytes.push(0);
    }
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| u32::from_le_bytes(*c))
        .collect()
}

/// What [`validate_module`] collects: the `(word index, opcode, word count)` of every instruction, the module-scope variables and the names.
type ModuleFacts = (
    Vec<(usize, u32, usize)>,
    Vec<(u32, u32, u32)>,
    HashMap<u32, String>,
);

/// Shared SPIR-V interface validator for Vulkan (`allow_pc = true`, `require_varying_names = false`) and OpenGL (`allow_pc = false`, `require_varying_names = true`).
fn validate_module(
    w: &[u32],
    stage: &str,
    require_set0: bool,
    require_varying_names: bool,
) -> Result<ModuleFacts, &'static str> {
    let ins = instrs(w).ok_or("a malformed module")?;
    let mut ptr: HashMap<u32, (u32, u32)> = HashMap::new(); // pointer type -> (storage class, pointee)
    let mut ty: HashMap<u32, (u32, usize)> = HashMap::new(); // type id -> (opcode, its instruction's word index)
    let mut vars: Vec<(u32, u32, u32)> = Vec::new(); // (id, pointer type, storage class): module scope only
    let mut builtin: HashMap<u32, u32> = HashMap::new(); // var id -> BuiltIn enum
    let mut struct_bi_members: HashMap<u32, HashSet<u32>> = HashMap::new(); // struct type id -> member indices with BuiltIn
    let mut access_dec: HashSet<u32> = HashSet::new();
    let mut component: HashSet<u32> = HashSet::new();
    let mut names: HashMap<u32, String> = HashMap::new();
    let mut in_function = false;
    for &(i, op, n) in &ins {
        match op {
            OP_CAPABILITY if n >= 2 && w[i + 1] == CAP_PHYSICAL_STORAGE_BUFFER => {
                return Err("buffer device addresses");
            }
            OP_SPEC_FIRST..=OP_SPEC_LAST => return Err("specialization constants"),
            OP_NAME if n >= 3 => {
                names.insert(w[i + 1], decode_spv_str(&w[i + 2..i + n]));
            }
            OP_DECORATE if n >= 3 => match w[i + 2] {
                DEC_BUILTIN if n >= 4 => {
                    builtin.insert(w[i + 1], w[i + 3]);
                }
                DEC_NON_WRITABLE | DEC_NON_READABLE => {
                    access_dec.insert(w[i + 1]);
                }
                DEC_COMPONENT => {
                    component.insert(w[i + 1]);
                }
                DEC_SET if require_set0 && n >= 4 && w[i + 3] != 0 => {
                    return Err("descriptor set other than 0");
                }
                _ => {}
            },
            OP_MEMBER_DECORATE if n >= 4 && w[i + 3] == DEC_BUILTIN => {
                struct_bi_members
                    .entry(w[i + 1])
                    .or_default()
                    .insert(w[i + 2]);
            }
            OP_TYPE_POINTER if n >= 4 => {
                ptr.insert(w[i + 1], (w[i + 2], w[i + 3]));
            }
            54 => in_function = true,  // OpFunction
            56 => in_function = false, // OpFunctionEnd
            OP_VARIABLE if n >= 4 && !in_function => vars.push((w[i + 2], w[i + 1], w[i + 3])),
            _ if (19..=39).contains(&op) => {
                let min_n = match op {
                    OP_TYPE_IMAGE => 8,
                    OP_TYPE_VECTOR | OP_TYPE_ARRAY => 4,
                    OP_TYPE_SAMPLED_IMAGE | OP_TYPE_RTARRAY => 3,
                    _ => 2,
                };
                if n < min_n {
                    return Err("a malformed module");
                }
                ty.insert(w[i + 1], (op, i));
            }
            _ => {}
        }
    }
    let is_builtin_struct = |t: u32| -> bool {
        let Some(&(OP_TYPE_STRUCT, idx)) = ty.get(&t) else {
            return false;
        };
        let n_members = ((w[idx] >> 16) as usize).saturating_sub(2);
        n_members > 0
            && struct_bi_members
                .get(&t)
                .is_some_and(|s| s.len() == n_members)
    };
    let image = |mut t: u32| -> Option<usize> {
        for _ in 0..8 {
            let &(op, i) = ty.get(&t)?;
            match op {
                OP_TYPE_IMAGE => return Some(i),
                OP_TYPE_SAMPLED_IMAGE | OP_TYPE_ARRAY | OP_TYPE_RTARRAY => t = w[i + 2],
                _ => return None,
            }
        }
        None
    };
    for &(op, i) in ty.values() {
        if op == OP_TYPE_IMAGE {
            match w[i + 3] {
                DIM_1D => return Err("a 1D image (bound as 2D)"),
                DIM_SUBPASS => return Err("a subpass input"),
                _ => {}
            }
        }
    }
    let plain = |t: u32| -> bool {
        match ty.get(&t) {
            Some(&(OP_TYPE_INT | OP_TYPE_FLOAT | OP_TYPE_BOOL, _)) => true,
            Some(&(OP_TYPE_VECTOR, i)) => matches!(
                ty.get(&w[i + 2]),
                Some(&(OP_TYPE_INT | OP_TYPE_FLOAT | OP_TYPE_BOOL, _))
            ),
            _ => false,
        }
    };
    for &(id, pt, sc) in &vars {
        let pointee = ptr
            .get(&pt)
            .map(|p| p.1)
            .ok_or("a variable without its pointer type")?;
        match sc {
            SC_UNIFORM_CONSTANT | SC_UNIFORM | SC_STORAGE_BUFFER => {
                if let Some(i) = image(pointee)
                    && w[i + 7] == 2
                    && access_dec.contains(&id)
                {
                    return Err("a read-only or write-only storage image");
                }
            }
            SC_INPUT => {
                if let Some(&bi) = builtin.get(&id) {
                    if stage == "vert"
                        && !matches!(
                            bi,
                            BI_VERTEX_INDEX | BI_INSTANCE_INDEX | BI_BASE_VERTEX | BI_BASE_INSTANCE
                        )
                    {
                        return Err("unsupported vertex input builtin");
                    }
                    continue;
                }
                if stage == "vert" || stage == "frag" {
                    if !plain(pointee) || component.contains(&id) {
                        return Err("a stage input that is not a scalar or a vector");
                    }
                    if require_varying_names
                        && stage == "frag"
                        && names.get(&id).is_none_or(|s| s.is_empty())
                    {
                        return Err("a fragment input without an OpName");
                    }
                }
            }
            SC_OUTPUT => {
                if builtin.contains_key(&id) || (stage == "vert" && is_builtin_struct(pointee)) {
                    continue;
                }
                if stage == "vert" || stage == "frag" {
                    if !plain(pointee) || component.contains(&id) {
                        return Err("a stage output that is not a scalar or a vector");
                    }
                    if require_varying_names
                        && stage == "vert"
                        && names.get(&id).is_none_or(|s| s.is_empty())
                    {
                        return Err("a vertex output without an OpName");
                    }
                }
            }
            SC_PUSH_CONSTANT | SC_WORKGROUP | SC_PRIVATE | SC_FUNCTION => {}
            _ => return Err("a storage class the layer does not bind"),
        }
    }
    Ok((ins, vars, names))
}

/// The module the AIR compiler gets for this Vulkan function, or why it keeps its Metal source.
pub fn vk_module(m: &VkAirIn<'_>) -> Result<Vec<u32>, &'static str> {
    match m.stage {
        "comp" | "frag" | "vert" => {}
        _ => return Err("a stage the layer does not translate"),
    }
    if m.argument_buffers {
        return Err("argument-buffer sets");
    }
    let w = m.words;
    let (ins, vars, _) = validate_module(w, m.stage, false, false)?;
    let pcs: Vec<u32> = vars
        .iter()
        .filter(|v| v.2 == SC_PUSH_CONSTANT)
        .map(|v| v.0)
        .collect();
    if pcs.is_empty() {
        return Ok(w.to_vec());
    }
    let (&[pc], Some(slot)) = (pcs.as_slice(), m.pc_slot) else {
        return Err("push constants without their slot");
    };
    // the push constants as a uniform block at [[buffer(pc_slot)]]
    let mut out = w.to_vec();
    for &(i, op, n) in &ins {
        if op == OP_TYPE_POINTER && n >= 4 && out[i + 2] == SC_PUSH_CONSTANT {
            out[i + 2] = SC_UNIFORM;
        } else if op == OP_VARIABLE && n >= 4 && out[i + 3] == SC_PUSH_CONSTANT {
            out[i + 3] = SC_UNIFORM;
        }
    }
    let preamble = [
        OP_CAPABILITY,
        OP_EXTENSION,
        OP_EXT_INST_IMPORT,
        OP_MEMORY_MODEL,
        OP_ENTRY_POINT,
        OP_EXECUTION_MODE,
        OP_EXECUTION_MODE_ID,
    ];
    let at = ins
        .iter()
        .find(|(_, op, _)| !preamble.contains(op) && !OP_DEBUG.contains(op))
        .map(|(i, _, _)| *i)
        .unwrap_or(out.len());
    let dec = [
        (4 << 16) | OP_DECORATE,
        pc,
        DEC_SET,
        0,
        (4 << 16) | OP_DECORATE,
        pc,
        DEC_BINDING,
        slot as u32,
    ];
    out.splice(at..at, dec);
    Ok(out)
}

/// The module the AIR compiler gets for this OpenGL function, or why it keeps its Metal source.
/// Restores any renamed varying `OpName` (from `gl::fixups`) so `use_opname_for_user_attr` emits the exact `user(<name>)` that `gl.rs` writes in MSL.
pub fn gl_module(m: &GlAirIn<'_>) -> Result<Vec<u32>, &'static str> {
    match m.stage {
        "vert" | "frag" => {}
        _ => return Err("a stage the GL layer does not translate"),
    }
    let w = m.words;
    let (ins, vars, names) = validate_module(w, m.stage, true, true)?;
    let varying_sc = if m.stage == "vert" {
        SC_OUTPUT
    } else {
        SC_INPUT
    };
    let mut rewrites: HashMap<u32, String> = HashMap::new();
    for &(id, _, sc) in &vars {
        if sc == varying_sc
            && let Some(cur) = names.get(&id)
            && let Some(orig) = m.renamed.get(cur)
        {
            rewrites.insert(id, orig.clone());
        }
    }
    if rewrites.is_empty() {
        return Ok(w.to_vec());
    }
    let mut out = Vec::with_capacity(w.len() + rewrites.len() * 4);
    out.extend_from_slice(&w[..5]);
    for &(i, op, n) in &ins {
        if op == OP_NAME
            && n >= 3
            && let Some(new_name) = rewrites.get(&w[i + 1])
        {
            let enc = encode_spv_str(new_name);
            let new_n = (2 + enc.len()) as u32;
            out.push((new_n << 16) | OP_NAME);
            out.push(w[i + 1]);
            out.extend_from_slice(&enc);
        } else {
            out.extend_from_slice(&w[i..i + n]);
        }
    }
    Ok(out)
}

/// Whether every varying of this OpenGL function (the `Location`-decorated outputs of a vertex shader, inputs of a fragment shader) is named in
/// `msl` (the function's Metal source after `gl.rs` rewrote `user(locn<N>)` to `user(<name>)`) exactly as `use_opname_for_user_attr` names it
/// (its `OpName` in `words`). SPIRV-Cross renames a member whose name MSL reserves; such a vertex `.metallib` would not link with a fragment
/// shader kept as Metal source (or the other way round), so that function keeps its Metal source instead.
pub fn gl_varyings_match_msl(words: &[u32], stage: &str, msl: &str) -> bool {
    const DEC_LOCATION: u32 = 30;
    let varying_sc = match stage {
        "vert" => SC_OUTPUT,
        "frag" => SC_INPUT,
        _ => return true,
    };
    let Some(ins) = instrs(words) else {
        return false;
    };
    let mut located: HashSet<u32> = HashSet::new();
    let mut names: HashMap<u32, String> = HashMap::new();
    let mut ptr_sc: HashMap<u32, u32> = HashMap::new();
    let mut vars: Vec<(u32, u32)> = Vec::new(); // (id, pointer type)
    for &(i, op, n) in &ins {
        match op {
            OP_NAME if n >= 3 => {
                names.insert(words[i + 1], decode_spv_str(&words[i + 2..i + n]));
            }
            OP_DECORATE if n >= 3 && words[i + 2] == DEC_LOCATION => {
                located.insert(words[i + 1]);
            }
            OP_TYPE_POINTER if n >= 4 => {
                ptr_sc.insert(words[i + 1], words[i + 2]);
            }
            OP_VARIABLE if n >= 4 => vars.push((words[i + 2], words[i + 1])),
            _ => {}
        }
    }
    vars.iter()
        .filter(|(id, pt)| located.contains(id) && ptr_sc.get(pt) == Some(&varying_sc))
        .all(|(id, _)| {
            names
                .get(id)
                .is_some_and(|n| !n.is_empty() && msl.contains(&format!("[[user({n})")))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ins(op: u32, ops: &[u32]) -> Vec<u32> {
        let mut v = vec![((ops.len() as u32 + 1) << 16) | op];
        v.extend_from_slice(ops);
        v
    }

    /// A compute module: an SSBO (binding 0), push constants (one float), a storage image (Sampled 2, Dim `dim`), with `extra` before the types
    fn module(dim: u32, extra: &[Vec<u32>]) -> Vec<u32> {
        let mut w = vec![0x0723_0203, 0x0001_0000, 0, 40, 0];
        w.extend(ins(OP_CAPABILITY, &[1]));
        w.extend(ins(OP_MEMORY_MODEL, &[0, 1]));
        w.extend(ins(OP_ENTRY_POINT, &[5, 1, 0x6e69_616d, 0]));
        w.extend(ins(OP_EXECUTION_MODE, &[1, 17, 1, 1, 1]));
        w.extend(ins(5, &[1, 0x6e69_616d, 0])); // OpName
        w.extend(ins(OP_DECORATE, &[10, DEC_BINDING, 0]));
        for e in extra {
            w.extend(e);
        }
        w.extend(ins(OP_TYPE_FLOAT, &[2, 32]));
        w.extend(ins(30, &[3, 2])); // struct { float }
        w.extend(ins(OP_TYPE_POINTER, &[4, SC_PUSH_CONSTANT, 3]));
        w.extend(ins(OP_TYPE_POINTER, &[6, SC_STORAGE_BUFFER, 3]));
        w.extend(ins(OP_TYPE_IMAGE, &[7, 2, dim, 0, 0, 0, 2, 1]));
        w.extend(ins(OP_TYPE_POINTER, &[8, SC_UNIFORM_CONSTANT, 7]));
        w.extend(ins(OP_VARIABLE, &[4, 9, SC_PUSH_CONSTANT]));
        w.extend(ins(OP_VARIABLE, &[6, 10, SC_STORAGE_BUFFER]));
        w.extend(ins(OP_VARIABLE, &[8, 11, SC_UNIFORM_CONSTANT]));
        w
    }

    fn input<'a>(w: &'a [u32], stage: &'static str, pc: Option<usize>) -> VkAirIn<'a> {
        VkAirIn {
            words: w,
            stage,
            argument_buffers: false,
            pc_slot: pc,
        }
    }

    #[test]
    fn push_constants_become_a_uniform_block_at_their_slot() {
        let w = module(1, &[]);
        let out = vk_module(&input(&w, "comp", Some(3))).unwrap();
        assert_eq!(out.len(), w.len() + 8);
        let at = out
            .windows(4)
            .position(|x| x == [(4 << 16) | OP_DECORATE, 9, DEC_SET, 0])
            .expect("DescriptorSet 0 on the push constants");
        assert_eq!(
            out[at + 4..at + 8],
            [(4 << 16) | OP_DECORATE, 9, DEC_BINDING, 3]
        );
        // before the first annotation, after the debug names
        assert!(
            out[..at]
                .windows(3)
                .any(|x| x == [(4 << 16) | 5, 1, 0x6e69_616d])
        );
        assert!(
            !out.windows(3)
                .any(|x| x[0] == (4 << 16) | OP_TYPE_POINTER && x[2] == SC_PUSH_CONSTANT)
        );
        assert!(
            out.windows(4)
                .any(|x| x == [(4 << 16) | OP_VARIABLE, 4, 9, SC_UNIFORM])
        );
        assert_eq!(
            vk_module(&input(&w, "comp", None)).unwrap_err(),
            "push constants without their slot"
        );
    }

    #[test]
    fn refusals() {
        let w = module(1, &[]);
        assert!(vk_module(&input(&w, "vert", Some(1))).is_ok());
        assert!(vk_module(&input(&w, "geom", Some(1))).is_err());
        let mut ab = input(&w, "comp", Some(1));
        ab.argument_buffers = true;
        assert_eq!(vk_module(&ab).unwrap_err(), "argument-buffer sets");
        let w1 = module(DIM_1D, &[]);
        assert_eq!(
            vk_module(&input(&w1, "comp", Some(1))).unwrap_err(),
            "a 1D image (bound as 2D)"
        );
        let wro = module(1, &[ins(OP_DECORATE, &[11, DEC_NON_WRITABLE])]);
        assert_eq!(
            vk_module(&input(&wro, "comp", Some(1))).unwrap_err(),
            "a read-only or write-only storage image"
        );
        // NonWritable on the SSBO is fine
        let wsb = module(1, &[ins(OP_DECORATE, &[10, DEC_NON_WRITABLE])]);
        assert!(vk_module(&input(&wsb, "comp", Some(1))).is_ok());
        let mut ws = module(1, &[]);
        ws.extend(ins(50, &[2, 20, 0])); // OpSpecConstant
        assert_eq!(
            vk_module(&input(&ws, "comp", Some(1))).unwrap_err(),
            "specialization constants"
        );
    }

    #[test]
    fn fragment_varyings_must_be_scalars_or_vectors() {
        let mut w = vec![0x0723_0203, 0x0001_0000, 0, 40, 0];
        w.extend(ins(OP_CAPABILITY, &[1]));
        w.extend(ins(OP_MEMORY_MODEL, &[0, 1]));
        w.extend(ins(OP_TYPE_FLOAT, &[2, 32]));
        w.extend(ins(OP_TYPE_VECTOR, &[3, 2, 4]));
        w.extend(ins(OP_TYPE_POINTER, &[4, SC_INPUT, 3]));
        w.extend(ins(OP_VARIABLE, &[4, 5, SC_INPUT]));
        let ok = w.clone();
        assert!(vk_module(&input(&ok, "frag", None)).is_ok());
        w.extend(ins(43, &[20, 6, 2])); // OpConstant uint-ish length
        w.extend(ins(OP_TYPE_ARRAY, &[7, 3, 6]));
        w.extend(ins(OP_TYPE_POINTER, &[8, SC_OUTPUT, 7]));
        w.extend(ins(OP_VARIABLE, &[8, 9, SC_OUTPUT]));
        assert!(vk_module(&input(&w, "frag", None)).is_err());
        // the same array as a compute shader's private variable is fine
        let mut c = ok.clone();
        c.extend(ins(OP_TYPE_ARRAY, &[7, 3, 6]));
        c.extend(ins(OP_TYPE_POINTER, &[8, SC_PRIVATE, 7]));
        c.extend(ins(OP_VARIABLE, &[8, 9, SC_PRIVATE]));
        assert!(vk_module(&input(&c, "frag", None)).is_ok());
    }

    #[test]
    fn gl_varyings_must_match_the_msl_user_names() {
        // %10 "v_col" Output Location 0 (a varying), %11 "gl_Position" Output BuiltIn (no Location: not a varying), %12 "a_pos" Input Location 0
        let mut w = vec![0x0723_0203, 0x0001_0000, 0, 20, 0];
        w.extend(ins(OP_NAME, &[10, 0x6F63_5F76, 0x0000_006C]));
        w.extend(ins(OP_NAME, &[11, 0x705F_6C67, 0x0000_736F]));
        w.extend(ins(OP_NAME, &[12, 0x6F70_5F61, 0x0000_0073]));
        w.extend(ins(OP_DECORATE, &[10, 30, 0]));
        w.extend(ins(OP_DECORATE, &[11, DEC_BUILTIN, 0]));
        w.extend(ins(OP_DECORATE, &[12, 30, 0]));
        w.extend(ins(OP_TYPE_FLOAT, &[1, 32]));
        w.extend(ins(OP_TYPE_VECTOR, &[2, 1, 4]));
        w.extend(ins(OP_TYPE_POINTER, &[3, SC_OUTPUT, 2]));
        w.extend(ins(OP_TYPE_POINTER, &[4, SC_INPUT, 2]));
        w.extend(ins(OP_VARIABLE, &[3, 10, SC_OUTPUT]));
        w.extend(ins(OP_VARIABLE, &[3, 11, SC_OUTPUT]));
        w.extend(ins(OP_VARIABLE, &[4, 12, SC_INPUT]));
        let ok =
            "struct main0_out { float4 v_col [[user(v_col)]]; float4 gl_Position [[position]]; };";
        assert!(gl_varyings_match_msl(&w, "vert", ok));
        // SPIRV-Cross renamed the member: the vertex .metallib would not link with a fragment kept as Metal source
        let renamed = "struct main0_out { float4 v_col_1 [[user(v_col_1)]]; float4 gl_Position [[position]]; };";
        assert!(!gl_varyings_match_msl(&w, "vert", renamed));
        // the fragment side checks its inputs (here the Input %12 "a_pos")
        assert!(gl_varyings_match_msl(
            &w,
            "frag",
            "float4 a_pos [[user(a_pos)]];"
        ));
        assert!(!gl_varyings_match_msl(&w, "frag", ok));
        // compute and other stages have no varyings
        assert!(gl_varyings_match_msl(&w, "comp", ""));
    }

    #[test]
    fn gl_module_restores_renamed_varying_opname() {
        let mut w = vec![0x0723_0203, 0x0001_0000, 0, 40, 0];
        w.extend(ins(OP_CAPABILITY, &[1]));
        w.extend(ins(OP_MEMORY_MODEL, &[0, 1]));
        let mut nm = vec![5];
        nm.extend(encode_spv_str("dm_in"));
        w.extend(ins(OP_NAME, &nm));
        w.extend(ins(OP_TYPE_FLOAT, &[2, 32]));
        w.extend(ins(OP_TYPE_VECTOR, &[3, 2, 4]));
        w.extend(ins(OP_TYPE_POINTER, &[4, SC_OUTPUT, 3]));
        w.extend(ins(OP_VARIABLE, &[4, 5, SC_OUTPUT]));
        let mut renamed = HashMap::new();
        renamed.insert("dm_in".to_string(), "half".to_string());
        let out = gl_module(&GlAirIn {
            words: &w,
            stage: "vert",
            renamed: &renamed,
        })
        .unwrap();
        let ins_out = instrs(&out).unwrap();
        let name = ins_out
            .iter()
            .find(|&&(_, op, _)| op == OP_NAME)
            .map(|&(i, _, n)| decode_spv_str(&out[i + 2..i + n]))
            .unwrap();
        assert_eq!(name, "half");
    }
}
