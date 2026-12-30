//! The SPIR-V side of `finish`: `dmsh_build.spv_single_lane` (one-lane subgroups, SPIR-V words rewritten), `dmsh_build.XC` (the spirv-cross arguments),
//! `dmsh_geometry.flatten_sets` (auxiliary descriptor sets into the ordinary set-0 ABI), `dmsh_wrap.wrap_signed_integers` (signed arithmetic that wraps in MSL text).
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

/// `dmsh_build.XC`: `dmsh_chain.CROSS_MSL` (MSL 3.2 for every shader) and the padded fragment outputs
pub const XC: [&str; 6] = [
    "--msl",
    "--msl-version",
    "30200",
    "--msl-argument-buffers",
    "--msl-texture-buffer-native",
    "--msl-pad-fragment-output",
];

fn words(d: &[u8]) -> Result<Vec<u32>, String> {
    if !d.len().is_multiple_of(4) {
        return Err("SPIR-V length is not a multiple of 4".into());
    }
    Ok(d.as_chunks::<4>()
        .0
        .iter()
        .map(|c| u32::from_le_bytes(*c))
        .collect())
}
fn bytes(w: &[u32]) -> Vec<u8> {
    w.iter().flat_map(|x| x.to_le_bytes()).collect()
}

/// The spirv-cross arguments for a module (without the program name and without the files): `XC` for every shader, whatever the module holds
pub fn cross_args(_data: &[u8], _name: &str) -> Result<Vec<String>, String> {
    Ok(XC.iter().map(|s| s.to_string()).collect())
}

/// The opcodes `dmsh_wrap` names: the types it reads and writes, and the signed arithmetic it lowers
const OP_TYPE_INT: u32 = 21;
const OP_TYPE_VECTOR: u32 = 23;
const OP_CONSTANT_NULL: u32 = 46;
const OP_FUNCTION: u32 = 54;
const OP_BITCAST: u32 = 124;
const OP_SNEGATE: u32 = 126;
const OP_IADD: u32 = 128;
const OP_ISUB: u32 = 130;
const OP_IMUL: u32 = 132;
const OP_SHIFT_LEFT: u32 = 196;

fn instruction(op: u32, operands: &[u32]) -> impl Iterator<Item = u32> {
    std::iter::once(((operands.len() as u32 + 1) << 16) | op).chain(operands.iter().copied())
}

/// `dmsh_wrap.wrap_signed_integers`: signed `+`, `-`, `*`, `<<` and negation run on the unsigned bit pattern and are cast back to the signed type.
///
/// The Switch's GPUs and SPIR-V wrap on overflow, while in MSL a signed overflow is undefined and Metal's compiler folds around it: a half-word sign extension written as
/// `w * 65536` followed by shifts takes its sign from the wrong bits. The engine's Mac compiles with `-fwrapv`; a source compiled on the device has no such option, so
/// every module that becomes MSL text goes through here first. The AIR translator needs nothing: its `add` / `mul` / `shl` carry no `nsw`.
///
/// Bytes that are not a SPIR-V module come back as they are, for spirv-cross to say what is wrong with them.
pub fn wrap_signed_integers(data: &[u8]) -> Result<Cow<'_, [u8]>, String> {
    if !data.starts_with(&0x0723_0203u32.to_le_bytes()) || !data.len().is_multiple_of(4) {
        return Ok(Cow::Borrowed(data));
    }
    let words = words(data)?;
    if words.len() < 5 {
        return Ok(Cow::Borrowed(data));
    }
    let mut module: Vec<(u32, &[u32])> = Vec::new();
    // width -> the integer type of that width; (component type, count) -> the vector type
    let mut signed: BTreeMap<u32, u32> = BTreeMap::new();
    let mut unsigned: BTreeMap<u32, u32> = BTreeMap::new();
    let mut vectors: BTreeMap<(u32, u32), u32> = BTreeMap::new();
    let mut at = 5;
    while at < words.len() {
        let (size, op) = ((words[at] >> 16) as usize, words[at] & 0xffff);
        if size == 0 || at + size > words.len() {
            return Err("invalid SPIR-V instruction span".into());
        }
        let operands = &words[at + 1..at + size];
        module.push((op, operands));
        match (op, operands) {
            (OP_TYPE_INT, &[id, width, 0]) => {
                unsigned.insert(width, id);
            }
            (OP_TYPE_INT, &[id, width, _]) => {
                signed.insert(width, id);
            }
            (OP_TYPE_VECTOR, &[id, component, count]) => {
                vectors.insert((component, count), id);
            }
            _ => {}
        }
        at += size;
    }
    // signed type -> (width, components)
    let mut signed_types: HashMap<u32, (u32, u32)> =
        signed.iter().map(|(&w, &id)| (id, (w, 1))).collect();
    for (&width, &component) in &signed {
        for (&(element, count), &id) in &vectors {
            if element == component {
                signed_types.insert(id, (width, count));
            }
        }
    }
    let mut bound = words[3];
    let mut fresh = || -> Result<u32, String> {
        let id = bound;
        bound = bound.checked_add(1).ok_or("SPIR-V id bound overflow")?;
        Ok(id)
    };
    // the new types and constants, declared before the first function
    let mut additions: Vec<u32> = Vec::new();
    let mut code: Vec<u32> = Vec::with_capacity(words.len());
    // unsigned type -> its null constant
    let mut zeroes: HashMap<u32, u32> = HashMap::new();
    let mut first_function = None;
    let mut lowered = false;
    for (op, operands) in module {
        if op == OP_FUNCTION && first_function.is_none() {
            first_function = Some(code.len());
        }
        let shape = matches!(op, OP_IADD | OP_ISUB | OP_IMUL | OP_SHIFT_LEFT | OP_SNEGATE)
            .then(|| operands.first().and_then(|t| signed_types.get(t)))
            .flatten();
        let Some(&(width, count)) = shape else {
            code.extend(instruction(op, operands));
            continue;
        };
        if operands.len() != if op == OP_SNEGATE { 3 } else { 4 } {
            return Err("invalid SPIR-V arithmetic instruction".into());
        }
        lowered = true;
        let (signed_type, result, lhs) = (operands[0], operands[1], operands[2]);
        let scalar = match unsigned.get(&width) {
            Some(&id) => id,
            None => {
                let id = fresh()?;
                unsigned.insert(width, id);
                additions.extend(instruction(OP_TYPE_INT, &[id, width, 0]));
                id
            }
        };
        let bits = if count == 1 {
            scalar
        } else if let Some(&id) = vectors.get(&(scalar, count)) {
            id
        } else {
            let id = fresh()?;
            vectors.insert((scalar, count), id);
            additions.extend(instruction(OP_TYPE_VECTOR, &[id, scalar, count]));
            id
        };
        let (left, value) = (fresh()?, fresh()?);
        code.extend(instruction(OP_BITCAST, &[bits, left, lhs]));
        match op {
            OP_SNEGATE => {
                let zero = match zeroes.get(&bits) {
                    Some(&z) => z,
                    None => {
                        let z = fresh()?;
                        zeroes.insert(bits, z);
                        additions.extend(instruction(OP_CONSTANT_NULL, &[bits, z]));
                        z
                    }
                };
                code.extend(instruction(OP_ISUB, &[bits, value, zero, left]));
            }
            // the shift count keeps its own type
            OP_SHIFT_LEFT => code.extend(instruction(op, &[bits, value, left, operands[3]])),
            _ => {
                let right = fresh()?;
                code.extend(instruction(OP_BITCAST, &[bits, right, operands[3]]));
                code.extend(instruction(op, &[bits, value, left, right]));
            }
        }
        code.extend(instruction(OP_BITCAST, &[signed_type, result, value]));
    }
    if !lowered {
        return Ok(Cow::Borrowed(data));
    }
    let Some(first_function) = first_function else {
        return Err("SPIR-V arithmetic outside a function".into());
    };
    let mut out = Vec::with_capacity(5 + code.len() + additions.len());
    out.extend_from_slice(&words[..3]);
    out.push(bound);
    out.push(words[4]);
    out.extend_from_slice(&code[..first_function]);
    out.extend(additions);
    out.extend_from_slice(&code[first_function..]);
    Ok(Cow::Owned(bytes(&out)))
}

/// The file spirv-cross reads for the module of the file `spv`, whose bytes are `data`: `spv` itself when [`wrap_signed_integers`] changes nothing, else
/// `<spv's name>.wrap.spv` beside it. `spv` keeps the translator's words, which the AIR translator reads.
pub fn wrapped_file(spv: &Path, data: &[u8]) -> Result<PathBuf, String> {
    match wrap_signed_integers(data)? {
        Cow::Borrowed(_) => Ok(spv.to_path_buf()),
        Cow::Owned(wrapped) => {
            let out = spv.with_extension("wrap.spv");
            std::fs::write(&out, wrapped).map_err(|e| format!("{}: {e}", out.display()))?;
            Ok(out)
        }
    }
}

fn sg_op(op: u32) -> Option<&'static str> {
    match op {
        333 => Some("true"),
        334 | 335 => Some("pred"),
        336 => Some("true"),
        337 | 338 => Some("value"),
        339 => Some("ballot"),
        345..=348 => Some("value"),
        _ => None,
    }
}
fn sg_builtin(v: u32) -> Option<&'static str> {
    match v {
        36 => Some("one"),
        41 => Some("zero"),
        4416 | 4417 => Some("one4"),
        4418 => Some("zero4"),
        4419 => Some("one4"),
        4420 => Some("zero4"),
        _ => None,
    }
}

fn ep_drop(x: &[u32], ids: &HashMap<u32, &'static str>) -> Vec<u32> {
    let mut k = 3;
    while k < x.len() {
        k += 1;
        if (0..4).any(|b| (x[k - 1] >> (8 * b)) & 0xff == 0) {
            break;
        }
    }
    let mut y: Vec<u32> = x[..k.min(x.len())].to_vec();
    y.extend(x[k.min(x.len())..].iter().filter(|v| !ids.contains_key(v)));
    y[0] = (y.len() as u32) << 16 | (x[0] & 0xffff);
    y
}

/// `spv_single_lane(path)` on the module's bytes -> Some(new bytes) when rewritten, None when there is nothing to do or an operation it does not cover
pub fn spv_single_lane(d: &[u8]) -> Result<Option<Vec<u8>>, String> {
    let words = words(d)?;
    if words.len() < 5 {
        return Ok(None);
    }
    let mut hdr: Vec<u32> = words[..5].to_vec();
    let mut ins: Vec<&[u32]> = Vec::new();
    let mut i = 5;
    while i < words.len() {
        let n = (words[i] >> 16) as usize;
        if n == 0 || i + n > words.len() {
            return Err("invalid SPIR-V instruction".into());
        }
        ins.push(&words[i..i + n]);
        i += n;
    }
    let op = |x: &[u32]| x[0] & 0xffff;
    let g = |x: &[u32], k: usize| x.get(k).copied().unwrap_or(u32::MAX);
    let is_bi = |x: &[u32]| op(x) == 71 && x.len() > 3 && x[2] == 11 && sg_builtin(x[3]).is_some();
    if !ins.iter().any(|x| sg_op(op(x)).is_some() || is_bi(x)) {
        return Ok(None);
    }
    if ins
        .iter()
        .any(|x| (340..=366).contains(&op(x)) && sg_op(op(x)).is_none())
    {
        return Ok(None);
    }
    let mut bvar: HashMap<u32, &'static str> = HashMap::new();
    for x in &ins {
        if is_bi(x)
            && let Some(b) = sg_builtin(x[3])
        {
            bvar.insert(x[1], b);
        }
    }
    let mut bptr: HashMap<u32, (&'static str, u32)> = HashMap::new();
    for x in &ins {
        if (op(x) == 65 || op(x) == 66) && x.len() > 3 && bvar.contains_key(&x[3]) {
            if x.len() != 5 || !bvar[&x[3]].ends_with('4') {
                return Ok(None);
            }
            bptr.insert(x[2], (bvar[&x[3]], x[4]));
        }
    }
    if ins
        .iter()
        .any(|x| (op(x) == 65 || op(x) == 66) && x.len() > 3 && bptr.contains_key(&x[3]))
    {
        return Ok(None);
    }
    let mut uint = ins
        .iter()
        .find(|x| op(x) == 21 && x.len() >= 4 && x[2] == 32 && x[3] == 0)
        .map(|x| x[1]);
    let mut boolt = ins
        .iter()
        .find(|x| op(x) == 20 && x.len() >= 2)
        .map(|x| x[1]);
    let mut uvec4 = uint.and_then(|u| {
        ins.iter()
            .find(|x| op(x) == 23 && x.len() >= 4 && x[2] == u && x[3] == 4)
            .map(|x| x[1])
    });
    // a Python `next(...)` with `uint is None` compares x[2] == None: no vec4 of a missing type
    // up to eight fresh ids are minted below: a bound too close to u32::MAX has no room for them
    if hdr[3] > u32::MAX - 8 {
        return Ok(None);
    }
    let mut bound = hdr[3];
    let mut types: Vec<Vec<u32>> = Vec::new();
    if uint.is_none() {
        uint = Some(bound);
        bound += 1;
        types.push(vec![21 | 4 << 16, uint.unwrap(), 32, 0]);
    }
    if boolt.is_none() {
        boolt = Some(bound);
        bound += 1;
        types.push(vec![20 | 2 << 16, boolt.unwrap()]);
    }
    if uvec4.is_none() {
        uvec4 = Some(bound);
        bound += 1;
        types.push(vec![23 | 4 << 16, uvec4.unwrap(), uint.unwrap(), 4]);
    }
    let (uint, boolt, uvec4) = (uint.unwrap(), boolt.unwrap(), uvec4.unwrap());
    let mut c: HashMap<&str, u32> = HashMap::new();
    for nm in ["zero", "one", "zero4", "one4", "true"] {
        c.insert(nm, bound);
        bound += 1;
    }
    let mut consts = types;
    consts.push(vec![43 | 4 << 16, uint, c["zero"], 0]);
    consts.push(vec![43 | 4 << 16, uint, c["one"], 1]);
    consts.push(vec![
        44 | 7 << 16,
        uvec4,
        c["zero4"],
        c["zero"],
        c["zero"],
        c["zero"],
        c["zero"],
    ]);
    consts.push(vec![
        44 | 7 << 16,
        uvec4,
        c["one4"],
        c["one"],
        c["zero"],
        c["zero"],
        c["zero"],
    ]);
    consts.push(vec![41 | 3 << 16, boolt, c["true"]]);
    let mut out: Vec<Vec<u32>> = Vec::new();
    let mut placed = false;
    for x in &ins {
        let o = op(x);
        if o == 17 && matches!(g(x, 1), 61..=68 | 4423 | 4431) {
            continue;
        }
        if o == 10 {
            let b = bytes(&x[1..]);
            if memchr::memmem::find(&b, b"ballot").is_some()
                || memchr::memmem::find(&b, b"subgroup").is_some()
            {
                continue;
            }
        }
        if (o == 71 || o == 5) && bvar.contains_key(&g(x, 1)) {
            continue;
        }
        if o == 59 && bvar.contains_key(&g(x, 2)) {
            continue;
        }
        let mut xv: Vec<u32> = x.to_vec();
        if o == 15 {
            xv = ep_drop(x, &bvar);
        }
        if o == 54 && !placed {
            out.extend(consts.iter().cloned());
            placed = true;
        }
        if o == 61 && x.len() > 3 && bvar.contains_key(&x[3]) {
            out.push(vec![83 | 4 << 16, g(x, 1), g(x, 2), c[bvar[&x[3]]]]);
            continue;
        }
        if (o == 65 || o == 66) && bptr.contains_key(&g(x, 2)) {
            continue;
        }
        if o == 61 && x.len() > 3 && bptr.contains_key(&x[3]) {
            let (nm, index) = bptr[&x[3]];
            out.push(vec![77 | 5 << 16, g(x, 1), g(x, 2), c[nm], index]);
            continue;
        }
        if let Some(kind) = sg_op(o) {
            if kind == "ballot" {
                out.push(vec![
                    169 | 6 << 16,
                    g(x, 1),
                    g(x, 2),
                    g(x, 4),
                    c["one4"],
                    c["zero4"],
                ]);
                continue;
            }
            out.push(vec![
                83 | 4 << 16,
                g(x, 1),
                g(x, 2),
                if kind == "true" { c["true"] } else { g(x, 4) },
            ]);
            continue;
        }
        out.push(xv);
    }
    if !placed {
        return Ok(None);
    }
    hdr[3] = bound;
    let mut flat = hdr;
    for x in out {
        flat.extend(x);
    }
    Ok(Some(bytes(&flat)))
}

/// A recorded set decoration: (id, (set, word index)).
type SetDecl = (u32, (u32, usize));

/// `dmsh_geometry.flatten_sets(path)` on the module's bytes
pub fn flatten_sets(d: &[u8]) -> Result<Vec<u8>, String> {
    let mut w = words(d)?;
    let (mut sets, mut bindings): (Vec<SetDecl>, HashMap<u32, usize>) =
        (Vec::new(), HashMap::new());
    let mut i = 5;
    while i < w.len() {
        let (n, op) = ((w[i] >> 16) as usize, w[i] & 65535);
        if n == 0 || i + n > w.len() {
            return Err("invalid SPIR-V instruction".into());
        }
        if op == 71 && n == 4 {
            if w[i + 2] == 34 {
                let e = (w[i + 3], i + 3);
                if let Some(s) = sets.iter_mut().find(|(id, _)| *id == w[i + 1]) {
                    s.1 = e;
                } else {
                    sets.push((w[i + 1], e));
                }
            }
            if w[i + 2] == 33 {
                bindings.insert(w[i + 1], i + 3);
            }
        }
        i += n;
    }
    for (ident, (s, at)) in sets {
        if s != 0 {
            if (s != 1 && s != 2) || !bindings.contains_key(&ident) {
                return Err("unknown geometry auxiliary descriptor set".into());
            }
            let b = bindings[&ident];
            w[b] = w[b].wrapping_add(if s == 1 { 10000 } else { 11000 });
            w[at] = 0;
        }
    }
    Ok(bytes(&w))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn module(bound: u32, body: &[u32]) -> Vec<u8> {
        let mut w = vec![0x0723_0203, 0x0001_0000, 0, bound, 0];
        w.extend_from_slice(body);
        bytes(&w)
    }

    #[test]
    fn a_truncated_op_load_of_the_max_id_does_not_index_past_it() {
        // OpDecorate %MAX BuiltIn SubgroupSize, then an OpLoad of only 3 words: `g(x, 3)` is u32::MAX, a key of `bvar`
        let d = module(100, &[4 << 16 | 71, u32::MAX, 11, 36, 3 << 16 | 61, 1, 2]);
        let _ = spv_single_lane(&d);
    }

    #[test]
    fn signed_arithmetic_wraps_as_dmsh_wrap_writes_it() {
        // a made-up module (32-bit, 16-bit and vector signed types, one unsigned type) and what `dmsh_wrap.wrap_signed_integers` answers for it: `+`, `*`, `<<`, two
        // negations of one type and a `-` are lowered, the unsigned `+` is not
        let given: &[u32] = &[
            0x07230203, 0x00010300, 0x00000000, 0x00000028, 0x00000000, 0x00040015, 0x00000001,
            0x00000020, 0x00000001, 0x00040017, 0x00000002, 0x00000001, 0x00000003, 0x00040015,
            0x00000003, 0x00000010, 0x00000001, 0x00040015, 0x00000004, 0x00000020, 0x00000000,
            0x00050036, 0x00000005, 0x00000006, 0x00000000, 0x00000007, 0x00050080, 0x00000001,
            0x0000000a, 0x0000000b, 0x0000000c, 0x00050084, 0x00000002, 0x0000000d, 0x0000000e,
            0x0000000f, 0x000500c4, 0x00000001, 0x00000010, 0x0000000a, 0x00000011, 0x0004007e,
            0x00000001, 0x00000012, 0x0000000a, 0x0004007e, 0x00000001, 0x00000013, 0x00000010,
            0x00050082, 0x00000003, 0x00000014, 0x00000015, 0x00000016, 0x00050080, 0x00000004,
            0x00000017, 0x00000018, 0x00000019, 0x00050080, 0x00000002, 0x0000001a, 0x0000000d,
            0x0000000d, 0x00010038,
        ];
        let expected: &[u32] = &[
            0x07230203, 0x00010300, 0x00000000, 0x0000003d, 0x00000000, 0x00040015, 0x00000001,
            0x00000020, 0x00000001, 0x00040017, 0x00000002, 0x00000001, 0x00000003, 0x00040015,
            0x00000003, 0x00000010, 0x00000001, 0x00040015, 0x00000004, 0x00000020, 0x00000000,
            0x00040017, 0x0000002b, 0x00000004, 0x00000003, 0x0003002e, 0x00000004, 0x00000033,
            0x00040015, 0x00000036, 0x00000010, 0x00000000, 0x00050036, 0x00000005, 0x00000006,
            0x00000000, 0x00000007, 0x0004007c, 0x00000004, 0x00000028, 0x0000000b, 0x0004007c,
            0x00000004, 0x0000002a, 0x0000000c, 0x00050080, 0x00000004, 0x00000029, 0x00000028,
            0x0000002a, 0x0004007c, 0x00000001, 0x0000000a, 0x00000029, 0x0004007c, 0x0000002b,
            0x0000002c, 0x0000000e, 0x0004007c, 0x0000002b, 0x0000002e, 0x0000000f, 0x00050084,
            0x0000002b, 0x0000002d, 0x0000002c, 0x0000002e, 0x0004007c, 0x00000002, 0x0000000d,
            0x0000002d, 0x0004007c, 0x00000004, 0x0000002f, 0x0000000a, 0x000500c4, 0x00000004,
            0x00000030, 0x0000002f, 0x00000011, 0x0004007c, 0x00000001, 0x00000010, 0x00000030,
            0x0004007c, 0x00000004, 0x00000031, 0x0000000a, 0x00050082, 0x00000004, 0x00000032,
            0x00000033, 0x00000031, 0x0004007c, 0x00000001, 0x00000012, 0x00000032, 0x0004007c,
            0x00000004, 0x00000034, 0x00000010, 0x00050082, 0x00000004, 0x00000035, 0x00000033,
            0x00000034, 0x0004007c, 0x00000001, 0x00000013, 0x00000035, 0x0004007c, 0x00000036,
            0x00000037, 0x00000015, 0x0004007c, 0x00000036, 0x00000039, 0x00000016, 0x00050082,
            0x00000036, 0x00000038, 0x00000037, 0x00000039, 0x0004007c, 0x00000003, 0x00000014,
            0x00000038, 0x00050080, 0x00000004, 0x00000017, 0x00000018, 0x00000019, 0x0004007c,
            0x0000002b, 0x0000003a, 0x0000000d, 0x0004007c, 0x0000002b, 0x0000003c, 0x0000000d,
            0x00050080, 0x0000002b, 0x0000003b, 0x0000003a, 0x0000003c, 0x0004007c, 0x00000002,
            0x0000001a, 0x0000003b, 0x00010038,
        ];
        assert_eq!(
            *wrap_signed_integers(&bytes(given)).unwrap(),
            bytes(expected)
        );
        // nothing to lower, or not a SPIR-V module: the same bytes
        let quiet = module(9, &[4 << 16 | 21, 1, 32, 0, 5 << 16 | 128, 1, 2, 3, 4]);
        assert!(matches!(wrap_signed_integers(&quiet), Ok(Cow::Borrowed(_))));
        assert!(matches!(
            wrap_signed_integers(b"FIRST-MODULE"),
            Ok(Cow::Borrowed(_))
        ));
        assert!(wrap_signed_integers(&module(9, &[0])).is_err());
    }

    #[test]
    fn a_bound_with_no_room_for_the_new_ids_is_left_alone() {
        let d = module(u32::MAX - 3, &[4 << 16 | 71, 5, 11, 36]);
        assert_eq!(spv_single_lane(&d), Ok(None));
    }
}
