//! `scan_blob`, `scan_file_in`, `scan_file`, the Unity readers on top of `unity.rs`, and the pair tables: the middle of `shader_split.py` (l.3104-3300, 3470-3660).

use crate::archive::*;
use crate::bytes::*;
use crate::ctl::*;
use crate::error::{Failure, Res};
use crate::glslc::*;
use crate::image::Loc;
use crate::nvn::*;
use crate::red;
use crate::scan_types::*;
use crate::source::{MemSource, Source, contains_each, contains_each_if};
use crate::unity::{self, Trees, Val};
use crate::zstd::{LZ4_FRAME_MAGIC, ZSTD_MAGIC};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// [`length_prefixed_code_src`] of a blob in memory.
pub(crate) fn length_prefixed_code(d: &[u8]) -> bool {
    length_prefixed_code_src(&MemSource(d))
}

/// NVN code with its two lengths (code, control section) right before it, in the first 0x24 bytes, and the control section right after it, naming the same code
/// length: a loose program of FFX / X-2 (code at 8), Thumper's `cache/shaders.nx` (at 16). `VPAK` and `RFX ` stay with their versioned headers.
pub(crate) fn length_prefixed_code_src(src: &dyn Source) -> bool {
    let found = || -> Option<bool> {
        let head = src.read(0, src.len().min(0x24) as usize).ok()?;
        if head.starts_with(b"VPAK") || head.starts_with(b"RFX ") {
            return None;
        }
        let k = 8 + head.get(8..)?.windows(4).position(|w| w == GFX_MAGIC)?;
        let (kn, cn) = (u32le(&head, k - 8).ok()?, u32le(&head, k - 4).ok()?);
        let c = k as u64 + kn as u64;
        if kn < 0x80 || cn < 0x760 || c + cn as u64 > src.len() {
            return None;
        }
        let ctl = src.read(c, 0x708).ok()?;
        Some(ctl.starts_with(&CTL_MAGIC) && u32le(&ctl, 0x704).ok() == Some(kn))
    };
    found().unwrap_or(false)
}

/// A file to scan: the root it belongs to (the files of one version / DLC root), its path below it and where its bytes are
#[derive(Clone)]
pub struct FileRef {
    pub root: usize,
    pub rel: String,
    pub loc: Loc,
}

// ---- Unity ------------------------------------------------------------------------------------------------------------------

/// One Unity program: (stage, the two byte blobs).
type UnityProgram = (St, Vec<u8>, Vec<u8>);

const UNITY_NVN2_HEADER_LEN: usize = 37 * 4;

/// `unity_program(code, where, stage, nvn2)`: Unity's Switch / Switch 2 program code → [(stage, control, code)]; stage = the subprogram's stage from m_ParsedForm, which only the pre-2019.3 layout needs
fn unity_program(code: &[u8], wh: &str, stage: Option<St>, nvn2: bool) -> Res<Vec<UnityProgram>> {
    if !nvn2 && code.len() >= 0x14 && code[0x10..0x14] == CTL_MAGIC {
        // before 2019.3: 0x10 header + control section + code area, one stage
        let stage = match stage {
            Some(s) => s,
            None => red!("{wh}: pre-2019.3 subprogram whose stage is not in m_ParsedForm"),
        };
        let (nctl, ncode) = (i32le(code, 8)? as i64, i32le(code, 12)? as i64);
        let a = 0x10i64;
        let end = a + nctl + ncode;
        // slices with Python's semantics (negative lengths give empty slices)
        let sub = |x: i64, y: i64| -> &[u8] {
            if x < 0 || y < x {
                &[]
            } else {
                sl(code, x as usize, y as usize)
            }
        };
        let (ctl, cd) = (sub(a, a + nctl), sub(a + nctl, end));
        let why = if end <= code.len() as i64 {
            check(stage, ctl, cd)?
        } else {
            Some("block out of bounds")
        };
        if let Some(w) = why {
            red!("{wh} {}: {w}", stage.short());
        }
        if end != code.len() as i64 {
            red!(
                "{wh}: program code is {:#x} bytes, but control section + code area end at {end:#x}",
                code.len()
            );
        }
        return Ok(vec![(stage, ctl.to_vec(), cd.to_vec())]);
    }
    // Unity's Switch 2 records have nine slots in each array and a trailing header word. The offsets are relative to the end of that header.
    let (count, start) = if nvn2 {
        (9usize, UNITY_NVN2_HEADER_LEN)
    } else {
        (6usize, 0x60usize)
    };
    field_ok(code, 0, start, wh)?;
    let mut h = [0i32; 37];
    for (i, v) in h.iter_mut().take(start / 4).enumerate() {
        *v = i32le(code, 4 * i)?;
    }
    let mut out = Vec::new();
    let mut end = start as i64;
    for i in 0..count {
        let (off, nctl, ncode) = (
            h[count + i] as i64,
            h[2 * count + i] as i64,
            h[3 * count + i] as i64,
        );
        if off == -1 {
            continue;
        }
        let a = start as i64 + off;
        if off < 0 || nctl < 0 || ncode < 0 || a + nctl + ncode > code.len() as i64 {
            red!("{wh}: stage {i} block out of bounds");
        }
        let (a_u, nctl_u, ncode_u) = (a as usize, nctl as usize, ncode as usize);
        let (ctl, cd) = (
            &code[a_u..a_u + nctl_u],
            &code[a_u + nctl_u..a_u + nctl_u + ncode_u],
        );
        let st = if nvn2 {
            let s = if nvn2_ctl(ctl) {
                nvn2_stage(ctl, cd)
            } else {
                None
            };
            match s {
                Some(st) => st,
                None => red!("{wh}: stage {i} has no valid NVN2 stage header"),
            }
        } else {
            NV_STAGES[i]
        };
        if let Some(w) = check(st, ctl, cd)? {
            red!("{wh} {}: {w}", st.short());
        }
        out.push((st, ctl.to_vec(), cd.to_vec()));
        end = end.max(a + nctl + ncode);
    }
    if end != code.len() as i64 {
        red!(
            "{wh}: program code is {:#x} bytes, but the stage blocks end at {end:#x}",
            code.len()
        );
    }
    Ok(out)
}

fn passes<'a, 'b>(o: &'b Val<'a>) -> Vec<&'b Val<'a>> {
    let mut v = Vec::new();
    if let Some(pf) = o.get("m_ParsedForm") {
        for sub in pf.get("m_SubShaders").map(Val::list).unwrap_or(&[]) {
            for p in sub.get("m_Passes").map(Val::list).unwrap_or(&[]) {
                v.push(p);
            }
        }
    }
    v
}

const PROG_FIELDS: [(&str, St); 5] = [
    ("progVertex", St::Vs),
    ("progFragment", St::Ps),
    ("progGeometry", St::Gs),
    ("progHull", St::Hs),
    ("progDomain", St::Ds),
];

/// `unity_stages(o)`: Shader object → {subprogram index: stage}, from the passes of m_ParsedForm
fn unity_stages(o: &Val<'_>) -> HashMap<i64, St> {
    let mut m = HashMap::new();
    for p in passes(o) {
        for (field, st) in PROG_FIELDS {
            if let Some(f) = p.get(field) {
                for sp in f.get("m_SubPrograms").map(Val::list).unwrap_or(&[]) {
                    if let Some(bi) = sp.get("m_BlobIndex").and_then(Val::int) {
                        m.entry(bi).or_insert(st);
                    }
                }
            }
        }
    }
    m
}

/// `unity_code_blobs(o)`: the subprogram indices that hold program code, or None when every entry does (before Unity 2022)
fn unity_code_blobs(o: &Val<'_>) -> Option<HashSet<i64>> {
    // a program that is absent or empty contributes nothing (the Python's `p.get(f) or {}`)
    let progs: Vec<&Val<'_>> = passes(o)
        .into_iter()
        .flat_map(|p| PROG_FIELDS.iter().filter_map(move |(f, _)| p.get(f)))
        .collect();
    if !progs
        .iter()
        .any(|p| p.get("m_ParameterBlobIndices").is_some())
    {
        return None;
    }
    let mut set = HashSet::new();
    for p in progs {
        for tier in p.get("m_PlayerSubPrograms").map(Val::list).unwrap_or(&[]) {
            for sp in tier.list() {
                if let Some(bi) = sp.get("m_BlobIndex").and_then(Val::int) {
                    set.insert(bi);
                }
            }
        }
    }
    Some(set)
}

/// Bitmask version of [`ps_inputs`]: bit `n` (`0..32`) is set when byte `SPH + 0x18 + n` is non-zero
/// (Ryujinx ShaderHeader ImapTypes; the SPH starts at +0 for NVN2 shaders and +0x30 otherwise).
/// Returns `None` when `code` is too short (`code.len() < base + 32`), matching the exact condition
/// under which [`ps_inputs`] returns `Err("IndexError: index out of range")`.
pub fn ps_inputs_mask(nvn2: bool, code: &[u8]) -> Option<u32> {
    let base = if nvn2 { 0x18 } else { 0x30 + 0x18 };
    let slice = code.get(base..base + 32)?;
    let mut mask = 0u32;
    for (n, &b) in slice.iter().enumerate() {
        if b != 0 {
            mask |= 1u32 << n;
        }
    }
    Some(mask)
}

/// The generic attributes a pixel shader reads (2b67b381: `set(dmsh_meshstage.pixel_reads(code if nvn2_ctl(ctl) else code[0x30:]))`): attribute n is read when its byte of the SPH's
/// input map, SPH + 0x18 + n, is not zero (Ryujinx ShaderHeader ImapTypes); the SPH is at the code area's start in an NVN2 shader, after the 0x30-byte header otherwise
#[cfg(test)] // what [`ps_inputs_mask`] is checked against
fn ps_inputs(nvn2: bool, code: &[u8]) -> Res<BTreeSet<u32>> {
    let Some(mask) = ps_inputs_mask(nvn2, code) else {
        return Err(Failure::Red("IndexError: index out of range".into()));
    };
    let mut s = BTreeSet::new();
    let mut m = mask;
    while m != 0 {
        let n = m.trailing_zeros();
        s.insert(n);
        m &= m - 1;
    }
    Ok(s)
}

/// The cover of pixel shaders given by their generic inputs ({pixel key: inputs}): what `pixel_input_cover` does after reading the inputs
#[cfg(test)] // what [`pixel_cover_of_masks`] is checked against
fn pixel_cover_of_inputs(ins: &BTreeMap<String, BTreeSet<u32>>) -> Vec<String> {
    let ins: BTreeMap<&String, &BTreeSet<u32>> = ins.iter().collect();
    let mut left: BTreeSet<u32> = BTreeSet::new();
    for v in ins.values() {
        left.extend(v.iter().copied());
    }
    let mut cover = Vec::new();
    while !left.is_empty() {
        let k = ins
            .iter()
            // ties to the smaller key: compared as `&str` (the same order as the `String` the key was copied into before, without a copy per candidate and step)
            .min_by_key(|(k, v)| (std::cmp::Reverse(v.intersection(&left).count()), k.as_str()))
            .map(|(k, _)| (*k).clone())
            .unwrap();
        for x in ins[&k].iter() {
            left.remove(x);
        }
        cover.push(k);
    }
    cover
}

/// Bitmask equivalent of [`pixel_cover_of_inputs`]: greedy cover of 32-bit generic input masks,
/// choosing the shader that covers the most remaining inputs at each step, ties to the smaller key.
pub fn pixel_cover_of_masks(ins: &BTreeMap<&str, u32>) -> Vec<String> {
    let mut left: u32 = 0;
    for &m in ins.values() {
        left |= m;
    }
    let mut cover = Vec::new();
    while left != 0 {
        let mut best_k = "";
        let mut best_m = 0u32;
        let mut best_c = 0u32;
        // `ins` iterates in ascending key order, so strict `>` breaks ties to the smaller key.
        for (&k, &m) in ins {
            let c = (m & left).count_ones();
            if c > best_c {
                best_c = c;
                best_k = k;
                best_m = m;
            }
        }
        debug_assert!(best_c > 0);
        left &= !best_m;
        cover.push(best_k.to_string());
    }
    cover
}

/// `pixel_input_cover(shaders)`: {pixel key: (control section, code area)} → a deterministic greedy cover of their generic inputs; ties take the smaller key
pub fn pixel_input_cover(shaders: &BTreeMap<String, (Vec<u8>, Vec<u8>)>) -> Res<Vec<String>> {
    let mut ins: BTreeMap<&str, u32> = BTreeMap::new();
    for (k, (ctl, code)) in shaders {
        let mask = ps_inputs_mask(nvn2_ctl(ctl), code)
            .ok_or_else(|| Failure::Red("IndexError: index out of range".into()))?;
        ins.insert(k.as_str(), mask);
    }
    Ok(pixel_cover_of_masks(&ins))
}

type Legacy = HashMap<(i64, i64), (St, Vec<u8>, Vec<u8>)>;

/// `unity_pass_pairs(o, programs)`: legacy one-stage programs → vertex / pixel-input-cover pairs within each parsed pass and platform
fn unity_pass_pairs(
    cx: &Ctx<'_>,
    o: &Val<'_>,
    programs: &Legacy,
) -> Res<BTreeSet<(String, String)>> {
    let mut pairs = BTreeSet::new();
    let plats: BTreeSet<i64> = programs.keys().map(|k| k.0).collect();
    for p in passes(o) {
        for &plat in &plats {
            let mut vs: BTreeMap<String, (Vec<u8>, Vec<u8>)> = BTreeMap::new();
            let mut ps: BTreeMap<String, (Vec<u8>, Vec<u8>)> = BTreeMap::new();
            for (field, stage) in [("progVertex", St::Vs), ("progFragment", St::Ps)] {
                if let Some(f) = p.get(field) {
                    for sp in f.get("m_SubPrograms").map(Val::list).unwrap_or(&[]) {
                        let bi = sp.get("m_BlobIndex").and_then(Val::int);
                        if let Some(program) = bi.and_then(|b| programs.get(&(plat, b)))
                            && program.0 == stage
                        {
                            let k = cx.skey(&program.1, &program.2)?;
                            if stage == St::Vs { &mut vs } else { &mut ps }
                                .insert(k, (program.1.clone(), program.2.clone()));
                        }
                    }
                }
            }
            let cover = pixel_input_cover(&ps)?;
            for v in vs.keys() {
                for f in &cover {
                    pairs.insert((v.clone(), f.clone()));
                }
            }
        }
    }
    Ok(pairs)
}

/// `unity_compute(x, base, trees)`: ComputeShader objects (class 72) of a serialized file → [(where, 'cs', control, code)]
fn unity_compute(cx: &Ctx<'_>, x: &dyn Source, base: &str, trees: &mut Trees) -> Res<Vec<Shader>> {
    let mut out: Vec<Shader> = Vec::new();
    let r = unity::for_each_object(
        x,
        cx.common,
        &[unity::CLASS_COMPUTE_SHADER],
        Some(trees),
        |_cid, _pid, o| {
            let name = o.get("m_Name").map(Val::str).unwrap_or_default();
            for v in o
                .get("variants")
                .map(Val::list)
                .ok_or_else(|| Failure::Red("KeyError: 'variants'".into()))?
            {
                // 2b67b381: Unity's GraphicsDeviceType (Switch = 22, Switch2 = 29); an asset can also carry another renderer's code
                let renderer = v
                    .get("targetRenderer")
                    .ok_or_else(|| Failure::Red("KeyError: 'targetRenderer'".into()))?;
                if !matches!(renderer.int(), Some(22 | 29)) {
                    continue;
                }
                for k in v
                    .get("kernels")
                    .map(Val::list)
                    .ok_or_else(|| Failure::Red("KeyError: 'kernels'".into()))?
                {
                    let mut kname = k
                        .get("name")
                        .ok_or_else(|| Failure::Red("KeyError: 'name'".into()))?;
                    if let Val::Obj(_) = kname {
                        // Unity 5.5 FastPropertyName
                        kname = kname
                            .get("name")
                            .ok_or_else(|| Failure::Red("KeyError: 'name'".into()))?;
                    }
                    let kname = kname.str();
                    let variants: Vec<&Val<'_>> = if let Some(u) = k.get("uniqueVariants") {
                        u.list().iter().collect()
                    } else if let Some(m) = k.get("variantMap") {
                        let mut v = Vec::new();
                        for p in m.list() {
                            v.push(
                                p.get("second")
                                    .ok_or_else(|| Failure::Red("KeyError: 'second'".into()))?,
                            );
                        }
                        v
                    } else {
                        vec![k]
                    };
                    for (i, u) in variants.iter().enumerate() {
                        let code = u
                            .get("code")
                            .ok_or_else(|| Failure::Red("KeyError: 'code'".into()))?;
                        if !code.truthy() {
                            continue;
                        }
                        let wh = format!("{base}#{name}#{kname}.{i}");
                        let raw = code.bytes();
                        let nvn2 = renderer.int() == Some(29)
                            && nvn2_ctl(at(raw, UNITY_NVN2_HEADER_LEN, NVN2_KEY_CTL));
                        for (st, ctl, cd) in unity_program(raw, &wh, Some(St::Cs), nvn2)? {
                            out.push(Shader {
                                label: wh.clone(),
                                st,
                                ctl,
                                code: cd,
                            });
                        }
                    }
                }
            }
            Ok(())
        },
    );
    match r {
        Ok(()) => {}
        Err(Failure::NoTree(e)) => {
            if cx.borrowed.is_empty() {
                return Err(Failure::NoTree(e));
            }
            cx.print(&format!("[RED] {base}: ComputeShader objects that no bundle lends a type tree to and unityfs.py has no layout for, their kernels are left out ({e})"));
            return Ok(vec![]);
        }
        Err(e) => return Err(e),
    }
    // The NSP script may derive shader-only tables when a new reader adds compute kernels to a registered build: the reader's key/source evidence
    for s in &out {
        cx.print(&format!(
            "unity compute source: [{}, {}]",
            crate::pyjson::string(&cx.skey(&s.ctl, &s.code)?),
            crate::pyjson::string(&s.label)
        ));
    }
    Ok(out)
}

/// `unity_text_glslc(x, base)`: whole GLSLC outputs that a game keeps in a TextAsset of a serialized file
fn unity_text_glslc(cx: &Ctx<'_>, x: &dyn Source, base: &str) -> Res<Vec<Shader>> {
    let has =
        contains_each(x, &[&GLSLC_MAGIC]).map_err(|e| Failure::Red(format!("OSError: {e}")))?;
    if !has[0] {
        return Ok(vec![]);
    }
    let mut out = Vec::new();
    unity::for_each_text_asset(x, cx.common, |_pid, name, b| {
        if contains(b, &GLSLC_MAGIC) {
            out.extend(glslc_shaders(b, &format!("{base}#{name}"), false, &[])?);
        }
        Ok(())
    })?;
    Ok(out)
}

/// `unity_shaders(d, label, out, trees)`: shaders and compute shaders in a UnityFS bundle or serialized file → out and legacy pass pairs; NoTree when no type tree is available
pub fn unity_shaders(
    cx: &Ctx<'_>,
    src: &dyn Source,
    bundle: bool,
    label: &str,
    out: &mut Vec<Shader>,
    trees: &mut Trees,
) -> Res<BTreeSet<(String, String)>> {
    if cx.common.is_none() {
        red!("{label}: a Unity asset, but main has no Unity common string table");
    }
    let mut pairs = BTreeSet::new();
    let opened = match bundle {
        true => Some(crate::unity_bundle::Bundle::open(src)?),
        false => None,
    };
    let nodes: Vec<_> = opened.iter().flat_map(|b| b.files()).collect();
    let mut sers: Vec<(&str, &dyn Source)> = Vec::new();
    if bundle {
        for (n, m) in &nodes {
            sers.push((n, m));
        }
    } else {
        sers.push(("", src));
    }
    for (node, x) in sers {
        let head = x
            .read(0, 48)
            .map_err(|e| Failure::Red(format!("OSError: {e}")))?;
        if !unity::is_serialized(&head, x.len()) {
            continue;
        }
        let base = format!(
            "{label}{}",
            if node.is_empty() {
                String::new()
            } else {
                format!(":{node}")
            }
        );
        unity::for_each_object(
            x,
            cx.common,
            &[unity::CLASS_SHADER],
            Some(&mut *trees),
            |_cid, _pid, o| {
                let name = match o.get("m_ParsedForm") {
                    Some(pf) => pf
                        .get("m_Name")
                        .map(Val::str)
                        .ok_or_else(|| Failure::Red("KeyError: 'm_Name'".into()))?,
                    None => o
                        .get("m_Name")
                        .map(Val::str)
                        .unwrap_or_else(|| "?".to_string()),
                };
                let stages = unity_stages(o);
                let mut legacy: Legacy = HashMap::new();
                let only = unity_code_blobs(o);
                let progs = unity::shader_programs(o, only.as_ref())?;
                for (plat, k, sp) in progs.iter() {
                    let wh = format!("{base}#{name}#var{plat}.{k}");
                    let code = unity::subprogram_code(sp)?;
                    let programs = unity_program(code, &wh, stages.get(&k).copied(), plat == 27)?;
                    if code.len() >= 0x14 && code[0x10..0x14] == CTL_MAGIC {
                        // before 2019.3: the one program is also kept for the pass pairs
                        for (st, ctl, cd) in &programs {
                            out.push(Shader {
                                label: wh.clone(),
                                st: *st,
                                ctl: ctl.clone(),
                                code: cd.clone(),
                            });
                        }
                        let p0 = programs.into_iter().next().unwrap();
                        legacy.insert((plat, k), p0);
                    } else {
                        for (st, ctl, cd) in programs {
                            out.push(Shader {
                                label: wh.clone(),
                                st,
                                ctl,
                                code: cd,
                            });
                        }
                    }
                }
                pairs.extend(unity_pass_pairs(cx, o, &legacy)?);
                Ok(())
            },
        )?;
        out.extend(unity_compute(cx, x, &base, &mut *trees)?);
        out.extend(unity_text_glslc(cx, x, &base)?);
    }
    Ok(pairs)
}

// ---- scan_blob ------------------------------------------------------------------------------------------------------------------

/// the archives-in-archives budget (`left`, 6b352934): `members`, what the members of the archives open take up in them (one budget per decoded compressed member's subtree), and
/// `expand`, what compressed members expand to, shared across the whole file
#[derive(Clone)]
pub struct Left {
    members: std::rc::Rc<std::cell::Cell<i64>>,
    expand: std::rc::Rc<std::cell::Cell<i64>>,
}

impl Left {
    fn new(n: i64) -> Left {
        Left {
            members: std::rc::Rc::new(std::cell::Cell::new(n)),
            expand: std::rc::Rc::new(std::cell::Cell::new(n)),
        }
    }
    /// what compressed members may still expand to (`left[1][0]`)
    pub fn expand_left(&self) -> i64 {
        self.expand.get()
    }
    pub fn spend_expand(&self, n: i64) {
        self.expand.set(self.expand.get() - n)
    }
    pub fn set_expand(&self, n: i64) {
        self.expand.set(n)
    }
}

/// `scan_blob(d, label, out, depth, left)`
pub fn scan_blob(
    cx: &Ctx<'_>,
    d: &[u8],
    label: &str,
    out: &mut Vec<Shader>,
    depth: usize,
    left: Option<&mut Left>,
) -> Res<()> {
    let nest = NEST as i64;
    if depth > NEST {
        red!("{label}: archives nested more than {NEST} deep");
    }
    if starts(d, crate::nvn::HBH1) {
        out.push(crate::nvn::hbh1_shader(d, label)?);
        return Ok(());
    }
    if starts(d, crate::nvn::NNDXDHSC) {
        out.push(crate::nvn::nndxdhsc_shader(d, label)?);
        return Ok(());
    }
    if starts(d, crate::cpck::CPCK) {
        out.extend(crate::cpck::cpck_shaders(d, label)?);
        return Ok(());
    }
    // Cornfox & Bros.' VFS2 archive (ba82ccb9)
    if starts(d, crate::vfs2::MAGIC) {
        out.extend(crate::vfs2::vfs2_shaders(&MemSource(d), label)?);
        return Ok(());
    }
    // MGS4 stores NVN code immediately before its control section, the same layout Phyre uses.
    if starts(d, b"VPAK\x03\x00\x01\x00") || starts(d, b"RFX \x09\x00\x00\x00") {
        out.extend(phyre_shaders(d, label)?);
        return Ok(());
    }
    if starts(d, b"SHN!") {
        out.extend(shn_shaders(d, label)?);
        return Ok(());
    }
    // Anvil's ShaderDataNVN.bin: shader records from its first byte (48781edc)
    if starts(d, crate::forge::ANVIL_CODE) {
        out.extend(crate::forge::anvil_shaders(d, label)?);
        return Ok(());
    }
    // Media.Vision's NXVS / NXFS / NXCS container, a file of its own (nxsh_shader, strict)
    if d.len() >= 4 && crate::mvgl::nxsh_stage(&d[..4]).is_some() {
        out.extend(crate::mvgl::nxsh_shader(d, 0, label, true)?);
        return Ok(());
    }
    if starts(d, CIVBSF) {
        out.extend(civbsf_shaders(d, label)?);
        return Ok(());
    }
    if starts(d, SUMO_MUX) {
        let members = sumo_members(d, label)?;
        let l: Left = match left {
            Some(l) => l.clone(),
            None => {
                let t: i64 = members.iter().map(|m| m.1.len() as i64).sum();
                Left::new(nest * t) // as with Yaz0, count decoded bytes, not compressed bytes
            }
        };
        for (nm, member) in &members {
            scan_blob(
                cx,
                member,
                &format!("{label}{nm}"),
                out,
                depth + 1,
                Some(&mut l.clone()),
            )?;
        }
        return Ok(());
    }
    if starts(d, b"HCPS")
        || starts(d, b"xbc1")
        || starts(d, b"DRSM")
        || starts(d, b"DMPA")
        || starts(d, b"DMXM")
        || starts(d, b"cmp\0zlib")
    {
        return monolith_shaders(cx, d, label, out, 0);
    }
    if is_pacx4(d) || crate::archive::pacx402_outer(d).is_some() {
        // PACx 402 (chunked) / 403 / 405: LZ4 chunks: as with Yaz0, the budget counts decoded bytes
        let parts = pacx4_parts(d, label)?;
        let l: Left = match left {
            Some(l) => l.clone(),
            None => {
                let t = (d.len() as i64).max(parts.iter().map(|p| p.1.len() as i64).sum());
                Left::new(nest * t)
            }
        };
        for (nm, p) in &parts {
            scan_blob(
                cx,
                p,
                &format!("{label}/{nm}"),
                out,
                depth + 1,
                Some(&mut l.clone()),
            )?;
        }
        return Ok(());
    }
    for m in find_all(d, b"SLCT\x03\x10\0\0") {
        out.extend(slct_shaders(d, m, label)?);
    }
    let stored = d.len() as i64;
    let dec_buf: Vec<u8>;
    let mut d = d;
    let mut compressed =
        starts(d, b"Yaz0") || starts(d, &ZSTD_MAGIC) || starts(d, crate::archive::EMZ);
    // what a compressed member may decode to when it is the file itself (no budget yet)
    let own_limit = (16i64 << 20).max(256 * stored);
    if starts(d, b"Yaz0") {
        if let Some(l) = left.as_deref() {
            // charged by its header before it is decoded
            l.spend_expand(yaz0_size(d) as i64);
            if l.expand_left() < 0 {
                red!("{label}: the Yaz0 archive members expand to more than {NEST} times the file");
            }
        }
        dec_buf = yaz0(d, label)?;
        d = &dec_buf;
    } else if starts(d, &ZSTD_MAGIC) {
        // a zstd member, one frame or several (6b352934)
        let limit = left.as_deref().map(Left::expand_left).unwrap_or(own_limit);
        dec_buf = crate::archive::nested_zstd(cx, d, label, limit)?;
        if let Some(l) = left.as_deref() {
            l.spend_expand(dec_buf.len() as i64);
        }
        d = &dec_buf;
    } else if starts(d, crate::archive::EMZ) {
        // an EMZ wrapper's raw Deflate stream (d67a69af)
        let limit = left.as_deref().map(Left::expand_left).unwrap_or(own_limit);
        dec_buf = crate::archive::emz_decode(d, label, limit)?;
        if let Some(l) = left.as_deref() {
            l.spend_expand(dec_buf.len() as i64);
        }
        d = &dec_buf;
    } else if crate::codecs::signed(d) {
        // Yay0, MIO0, XZ, framed Snappy, LZ2K: one that does not decode (or passes the budget) is read as the bytes it is
        let limit = left.as_deref().map(Left::expand_left).unwrap_or(own_limit);
        if let Ok(o) = crate::codecs::open_signed(
            d,
            limit.clamp(0, crate::inflate::MAX_DECODED as i64) as usize,
        ) {
            if let Some(l) = left.as_deref() {
                l.spend_expand(o.out.len() as i64);
            }
            // a wrapper in the wrapper is a level of its own
            if starts(&o.out, b"Yaz0")
                || starts(&o.out, &ZSTD_MAGIC)
                || crate::codecs::signed(&o.out)
            {
                let n = o.out.len() as i64;
                let mut inner = match left {
                    Some(l) => Left {
                        members: std::rc::Rc::new(std::cell::Cell::new(nest * n)),
                        expand: l.expand.clone(),
                    },
                    None => Left::new(nest * n),
                };
                return scan_blob(cx, &o.out, label, out, depth + 1, Some(&mut inner));
            }
            compressed = true;
            dec_buf = o.out;
            d = &dec_buf;
        }
    }
    let l: Left = match left {
        Some(l) => {
            l.members.set(l.members.get() - stored);
            if l.members.get() < 0 {
                red!(
                    "{label}: the archive members add up to more than {NEST} times the file (members that overlap)"
                );
            }
            // the children of a decoded archive traverse its decoded storage on their own remaining-level budget; its siblings do not get this credit, and every decompression
            // across the file still spends the shared expansion budget
            if compressed {
                Left {
                    members: std::rc::Rc::new(std::cell::Cell::new(
                        (nest - depth as i64) * d.len() as i64,
                    )),
                    expand: l.expand.clone(),
                }
            } else {
                l.clone()
            }
        }
        None => Left::new(nest * d.len() as i64), // the file itself: traversal bytes and compressed-member expansion
    };
    let lref = &mut l.clone();
    if starts(d, b"SARC") {
        for (nm, m) in sarc_members(d, label)? {
            scan_blob(
                cx,
                m,
                &format!("{label}/{nm}"),
                out,
                depth + 1,
                Some(&mut *lref),
            )?;
        }
        return Ok(());
    }
    if starts(d, b"NARC") && sl(d, 4, 6) == b"\xfe\xff" {
        // Camelot's containers (cra.rs, little-endian BOM 0xFFFE; skips unrelated NARC headers such as Ikaruga's .arc): each member packed by its first byte, so its size says nothing about the budget above
        return crate::cra::narc_scan(cx, d, label, out, depth);
    }
    if starts(d, b"BAHS") {
        out.extend(bahs_shaders(cx, d, label)?);
        return Ok(());
    }
    if starts(d, b"rgxd") {
        out.extend(rgxd_shaders(cx, d, label)?);
        return Ok(());
    }
    if starts(d, b"NDSR") {
        out.extend(ndsr_shaders(cx, d, label)?);
        return Ok(());
    }
    if starts(d, b"NDVE") {
        out.extend(ndve_shaders(cx, d, label)?);
        return Ok(());
    }
    if starts(d, b"ROUL") {
        out.extend(crate::nvn::roul_shaders(cx, d, label)?);
        return Ok(());
    }
    if roulibr_table(d) {
        out.extend(roulibr_networks(d, 0, label, "ROULIBR")?);
        return Ok(());
    }
    let sp = sead_prim_shaders(d, label)?;
    if !sp.is_empty() {
        out.extend(sp);
        return Ok(());
    }
    if starts(d, TFXO) {
        out.extend(tfxo_shaders(d, label)?);
        return Ok(());
    }
    if starts(d, crate::sharc::MAGIC) {
        out.extend(crate::sharc::sharc_shaders(d, label)?);
        return Ok(());
    }
    if starts(d, SHAD) {
        out.extend(shad_shaders(d, label)?);
        return Ok(());
    }
    if starts(d, b"MSHD") {
        out.extend(mshd_shaders(d, label)?);
        return Ok(());
    }
    // DrinkBox's SHADERS container (df20cc25)
    if starts(d, crate::dbx::MAGIC) {
        out.extend(crate::dbx::dbx_shaders(d, label)?);
        return Ok(());
    }
    if starts(d, b"DAT\0")
        && d.len() >= 0x1c
        && let Some(mem) = pgdat_members(d, label)?
    {
        for (nm, m) in &mem {
            scan_blob(
                cx,
                m,
                &format!("{label}/{nm}"),
                out,
                depth + 1,
                Some(&mut *lref),
            )?;
        }
        return Ok(());
    }
    if d.len() >= 0x18 && pg_stage(&d[..4]).is_some() {
        let o = u32le(d, 0xc)? as usize;
        if eq_at(d, o, &CTL_MAGIC) {
            out.extend(pg_shader(d, label)?);
            return Ok(());
        }
    }
    let sized = pg_sized_shader(d, label)?;
    if !sized.is_empty() {
        out.extend(sized);
        return Ok(());
    }
    if let Some(v) = viper_shader(d, label)? {
        out.extend(v);
        return Ok(());
    }
    let loose = nvn_loose(d, label)?;
    if !loose.is_empty() {
        out.extend(loose);
        return Ok(());
    }
    if starts(d, b"RYHP") || eq_at(d, 8, &GFX_MAGIC) || length_prefixed_code(d) {
        // Phyre's effects and loose programs (FFX / X-2, Unravel TWO): when none is found the file goes on through the other readers
        let ph = phyre_shaders(d, label)?;
        if !ph.is_empty() {
            out.extend(ph);
            return Ok(());
        }
        // an RYHP container that wraps whole GLSLC outputs (Trails into Reverie's .fx*.phyre)
        if starts(d, b"RYHP") && contains(d, &GLSLC_MAGIC) {
            let g = glslc_shaders(d, label, false, &[])?;
            if !g.is_empty() {
                out.extend(g);
                return Ok(());
            }
        }
    }
    if starts(d, b"VIPR") {
        // Star Fox's resource containers: two of them wrap the engine's NDSR upscaler networks, 40 shaders each, as a file inside
        for m in find_all(d, b"NDSR") {
            if m + 0x20 <= d.len() && eq_at(d, m + 4, b"\x00\x01") {
                out.extend(ndsr_shaders(cx, &d[m..], &format!("{label}#NDSR@{m:#x}"))?);
            }
        }
        return Ok(());
    }
    // Fenrir's NSGZ records (f90ba1de): within an archive, the file's shared expansion budget
    if contains(d, crate::nsgz::NSGZ) {
        out.extend(crate::nsgz::nsgz_shaders(
            d,
            label,
            if depth > 0 { Some(lref) } else { None },
        )?);
    }
    bnsh_in(d, label, out)?;
    if contains(d, MGFX) {
        out.extend(mgfx_shaders(d, label)?);
    }
    if contains(d, NEEDLE) {
        out.extend(needle_shaders(d, label)?);
    }
    if contains(d, &sumo_nx()) || contains(d, NVNSH) {
        out.extend(sumo_shaders(d, label)?);
    }
    if crate::mvgl::has_embedded(d) {
        out.extend(crate::mvgl::nxsh_embedded(d, label)?);
    }
    Ok(())
}

// ---- pairs ---------------------------------------------------------------------------------------------------------------------

/// `var_pairs(found)`: (vertex or mesh key, pixel key) within the same BNSH variation; (vertex key, pixel key, 'prog') within the same BAHS program variation; (vertex key, geometry key,
/// 'geo') within the same variation (geo_pairs.tsv, 610baa4d); (task key or '-', mesh key, pixel key or '-', 'mesh') within the same variation (mesh_pairs.tsv, 685d2aec)
fn var_pairs(cx: &Ctx<'_>, found: &[Shader], keys: &[String]) -> Vec<Pair> {
    let bv = cx.bahs_var.borrow();
    var_pairs_by(
        found.iter().zip(keys).map(|(s, k)| (s, k.as_str())),
        |label| bv.get(label).cloned(),
    )
}

/// `var_pairs` over (shader, key) and the BAHS variation of a label (`BAHS_VAR.get`)
pub fn var_pairs_by<'s>(
    found: impl Iterator<Item = (&'s Shader, &'s str)>,
    bahs_var: impl Fn(&str) -> Option<String>,
) -> Vec<Pair> {
    let mut var: HashMap<String, HashMap<St, String>> = HashMap::new();
    for (s, key) in found {
        let g = if s.label.contains("#var") {
            Some(s.label.clone())
        } else {
            bahs_var(&s.label)
        };
        if let Some(g) = g {
            var.entry(g).or_default().insert(s.st, key.to_string());
        }
    }
    let mut out = BTreeSet::new();
    for (g, v) in &var {
        for st in [St::Vs, St::Ms] {
            if let (Some(a), Some(b)) = (v.get(&st), v.get(&St::Ps)) {
                let kind = if g.contains("#BAHS#prog") {
                    PairKind::Prog
                } else {
                    PairKind::Var
                };
                out.insert(Pair::new(a.clone(), b.clone(), kind));
            }
        }
        if let (Some(a), Some(b)) = (v.get(&St::Vs), v.get(&St::Gs)) {
            out.insert(Pair::new(a.clone(), b.clone(), PairKind::Geo));
        }
        if let Some(m) = v.get(&St::Ms) {
            let dash = || "-".to_string();
            out.insert(Pair {
                a: v.get(&St::Ts).cloned().unwrap_or_else(dash),
                b: m.clone(),
                kind: PairKind::Mesh,
                c: v.get(&St::Ps).cloned().unwrap_or_else(dash),
            });
        }
    }
    out.into_iter().collect()
}

/// `var_pairs(found)` on its own (the keys are computed here)
pub fn var_pairs_of(cx: &Ctx<'_>, found: &[Shader]) -> Res<Vec<Pair>> {
    let mut keys = Vec::with_capacity(found.len());
    for s in found {
        keys.push(cx.skey(&s.ctl, &s.code)?);
    }
    Ok(var_pairs(cx, found, &keys))
}

/// the three `return rel, uniq_keys(found), var_pairs(found), trees` of the readers, computing each key once
pub fn finish(
    cx: &Ctx<'_>,
    rel: &str,
    found: Vec<Shader>,
    extra_pairs: impl IntoIterator<Item = (String, String)>,
    trees: Trees,
) -> Res<FileResult> {
    let mut keys = Vec::with_capacity(found.len());
    for s in &found {
        keys.push(cx.skey(&s.ctl, &s.code)?);
    }
    let mut pairs = var_pairs(cx, &found, &keys);
    for (a, b) in extra_pairs {
        // the legacy Unity pass-input covers: `(a, b, 'cover')` since faf91a9d (`'prog'` before)
        pairs.push(Pair::new(a, b, PairKind::Cover));
    }
    let mut index: HashMap<String, usize> = HashMap::new();
    let mut uniq: Vec<(String, Shader)> = Vec::new();
    for (s, key) in found.into_iter().zip(keys) {
        if let Some(&i) = index.get(&key) {
            if !cx.same_shader(&uniq[i].1, &s)? {
                return Err(Failure::Red(format!(
                    "key {key} is the same but the control section or code area differs ({})",
                    s.label
                )));
            }
            continue;
        }
        index.insert(key.clone(), uniq.len());
        uniq.push((key, s));
    }
    Ok(FileResult {
        rel: rel.to_string(),
        uniq,
        pairs,
        extra: Extra::Trees(trees),
    })
}

/// [`finish`] for a reader whose files repeat their shaders many times: a repeat is compared with its first copy and its bytes are let go at once, only its label stays for the pairs.
/// Dragon's Dogma 2's definitions name one shader in thousands of variations: one job's shaders took 14 GB before `finish` dropped the repeats.
pub struct Gather<'c, 'a> {
    cx: &'c Ctx<'a>,
    found: Vec<Shader>,
    keys: Vec<String>,
    first: HashMap<String, usize>,
}

impl<'c, 'a> Gather<'c, 'a> {
    pub fn new(cx: &'c Ctx<'a>) -> Self {
        Gather {
            cx,
            found: Vec::new(),
            keys: Vec::new(),
            first: HashMap::new(),
        }
    }

    pub fn push(&mut self, mut s: Shader) -> Res<()> {
        let key = self.cx.skey(&s.ctl, &s.code)?;
        if let Some(&i) = self.first.get(&key) {
            if !self.cx.same_shader(&self.found[i], &s)? {
                return Err(Failure::Red(format!(
                    "key {key} is the same but the control section or code area differs ({})",
                    s.label
                )));
            }
            (s.ctl, s.code) = (Vec::new(), Vec::new());
        } else {
            self.first.insert(key.clone(), self.found.len());
        }
        self.found.push(s);
        self.keys.push(key);
        Ok(())
    }

    pub fn finish(self, rel: &str) -> FileResult {
        let pairs = var_pairs(self.cx, &self.found, &self.keys);
        let first = self.first;
        let uniq = (self.found.into_iter().zip(self.keys).enumerate())
            .filter(|(i, (_, key))| first[key] == *i)
            .map(|(_, (s, key))| (key, s))
            .collect();
        FileResult {
            rel: rel.to_string(),
            uniq,
            pairs,
            extra: Extra::Trees(Trees::new()),
        }
    }
}

// ---- scan_file ------------------------------------------------------------------------------------------------------------------

fn splitext(p: &str) -> (&str, &str) {
    // os.path.splitext: the extension of the last component, ignoring its leading dots
    let base_start = p.rfind('/').map(|i| i + 1).unwrap_or(0);
    let base = &p[base_start..];
    let lead = base.len() - base.trim_start_matches('.').len();
    match base[lead..].rfind('.') {
        Some(i) => p.split_at(base_start + lead + i),
        None => (p, ""),
    }
}

fn ioerr(e: std::io::Error) -> Failure {
    Failure::Red(format!("OSError: {e}"))
}

/// below this size a file is read whole at once; above it, a file no container magic opens is only searched in chunks
const STREAM_MIN: u64 = 16 << 20;

/// Pure leaf media/font/subtitle extensions that never carry GPU shaders or mixed game archives.
/// Mixed containers (`.cpk`, `.pak`, `.bin`, `.dat`, `.arc`, `.sarc`, `.szs`, `.zs`, `.uasset`,
/// `.ucas`, `.upk`, `.bundle`, `.assets`, `.xnb`, `.wad`, `.pck`, `.pkg`, `.gz`, `.zip`, ...)
/// must NEVER appear here.
pub fn is_non_shader_media_ext(ext: &str) -> bool {
    if ext.is_empty() || !ext.starts_with('.') {
        return false;
    }
    let e = &ext[1..];
    matches!(
        e.to_ascii_lowercase().as_str(),
        // Audio
        "bfstm"
            | "bcstm"
            | "brstm"
            | "bwav"
            | "wav"
            | "ogg"
            | "opus"
            | "mp3"
            | "flac"
            | "aac"
            | "m4a"
            | "aiff"
            | "aif"
            | "wem"
            | "awb"
            | "acb"
            | "bnk"
            | "hca"
            | "adx"
            | "at9"
            | "xma"
            | "mid"
            | "midi"
            // Video
            | "mp4"
            | "m4v"
            | "webm"
            | "mkv"
            | "avi"
            | "mov"
            | "usm"
            | "bik"
            | "bk2"
            | "ivf"
            | "ogv"
            | "flv"
            | "wmv"
            // Leaf raster images, fonts, subtitles
            | "png"
            | "jpg"
            | "jpeg"
            | "webp"
            | "gif"
            | "bmp"
            | "tga"
            | "tif"
            | "tiff"
            | "ico"
            | "svg"
            | "ttf"
            | "otf"
            | "woff"
            | "woff2"
            | "bfttf"
            | "srt"
            | "ass"
            | "vtt"
            | "lrc"
    )
}

/// `scan_file_in(args)` for a plain file job
fn scan_file_in(cx: &Ctx<'_>, f: &FileRef) -> Res<FileResult> {
    let rel = &f.rel;
    let (stem, ext) = splitext(rel);
    if is_non_shader_media_ext(ext) {
        return Ok(FileResult::empty(rel));
    }
    if ext.eq_ignore_ascii_case(".drp") {
        let src = f.loc.open().map_err(ioerr)?;
        let mut found = Vec::new();
        for (name, data) in crate::drp::shader_members(&src, cx.oodle)? {
            found.extend(glslc_shaders(&data, &format!("/{rel}#{name}"), true, &[])?);
        }
        if !found.is_empty() {
            return finish(cx, rel, found, [], Trees::new());
        }
    }
    if ext.eq_ignore_ascii_case(".glslcobj") {
        let raw = f.loc.open().and_then(|s| s.read_all()).map_err(ioerr)?;
        let found = crate::nvn::glslcobj_shaders(&raw, &format!("/{rel}"))?;
        return finish(cx, rel, found, [], Trees::new());
    }
    if ext.eq_ignore_ascii_case(".tiger")
        && let Some(sections) = crate::tiger::shader_sections(cx, f, &format!("/{rel}"))?
    {
        let mut shaders = Vec::with_capacity(sections.len());
        for (wh, ctl, code) in sections {
            let stage = glslc_stage(&ctl, &code)?;
            let why = match stage {
                Some(st) => check(st, &ctl, &code)?,
                None => Some("unknown NVN stage"),
            };
            if let Some(w) = why {
                red!("{wh}: {w}");
            }
            shaders.push(Shader::new(wh, stage.unwrap(), &ctl, &code));
        }
        let mut r = finish(cx, rel, shaders, [], Trees::new())?;
        r.pairs.clear();
        return Ok(r);
    }
    if ext.eq_ignore_ascii_case(".zxnb") || ext.eq_ignore_ascii_case(".xnz") {
        // a deflated XNB (Tribute Games' ParisEngine, Owlboy): only an effect is inflated whole and read for its MGFX shaders (3bcf8213, 551228c9, 98ef88f5)
        let raw = f.loc.open().and_then(|s| s.read_all()).map_err(ioerr)?;
        if let Some(d) = crate::nvn::deflated_xnb_effect(&raw, &format!("/{rel}"))? {
            if d.is_empty() {
                return Ok(FileResult::empty(rel));
            }
            let d = if starts(&d, b"XNB") && d.len() > 14 && d[4] == 5 && d[5] & 0xc0 != 0 {
                xnb_decompress(&d, &format!("/{rel}"), false)?
            } else {
                d
            };
            let found = mgfx_shaders(&d, &format!("/{rel}"))?;
            return finish(cx, rel, found, [], Trees::new());
        }
    }
    {
        let src = f.loc.open().map_err(ioerr)?;
        let head = src.read(0, 16).map_err(ioerr)?;
        let label = format!("/{rel}");
        if sl(&head, 0, 5) == crate::rpkg::MAGIC && ext.eq_ignore_ascii_case(".rpkg") {
            let found = crate::rpkg::shaders(&src, &label)?;
            let mut r = finish(cx, rel, found, [], Trees::new())?;
            r.pairs.clear();
            return Ok(r);
        }
        // nxnative 4a226034: a YCD v8 pack (Mina the Hollower) by its head and its name
        if sl(&head, 0, 8) == crate::ycd::MAGIC && rel.to_ascii_lowercase().ends_with(".pak.yc") {
            let d = src.read_all().map_err(ioerr)?;
            let found = crate::ycd::ycd_shaders(&d, &label)?;
            // `rel, uniq_keys(found), set(), {}`: the pack does not say which stages go together
            let mut r = finish(cx, rel, found, [], Trees::new())?;
            r.pairs.clear();
            return Ok(r);
        }
        if sl(&head, 0, 8) == crate::iga::MAGIC {
            let mut found = Vec::new();
            for (name, data) in crate::iga::shader_members(&src, &label)? {
                found.extend(glslc_shaders(&data, &format!("/{rel}/{name}"), true, &[])?);
            }
            return finish(cx, rel, found, [], Trees::new());
        }
        // an NXSD container, by its magic before anything else (TETRIS THE GRAND MASTER 4 keeps them beside a .dict)
        if sl(&head, 0, 4) == crate::nxsd::MAGIC {
            let d = src.read_all().map_err(ioerr)?;
            let found = crate::nxsd::nxsd_shaders(&d, &label)?;
            return finish(cx, rel, found, [], Trees::new());
        }
        if sl(&head, 0, 4) == b"PARC" && crate::parc::archive_endian(&head).is_some() {
            let mut h32 = head;
            h32.extend_from_slice(&src.read(16, 16).map_err(ioerr)?);
            let mut found = Vec::new();
            for (name, offset, data) in crate::parc::shader_members(&src, &h32)? {
                found.extend(crate::parc::parc_shaders(
                    &data,
                    &format!("/{rel}/{name}@{offset:#x}"),
                )?);
            }
            return finish(cx, rel, found, [], Trees::new());
        }
        // 2b67b381: Bethesda's BSA v105 (its .fxp packs) and Kylotonn's PPKG v2 (its .PFX effects), read through their indices; no variation pairs (`set()`)
        if sl(&head, 0, 8) == crate::bethesda::BSA105 {
            let found = crate::bethesda::bsa_shaders(&src, &label)?;
            let mut r = finish(cx, rel, found, [], Trees::new())?;
            r.pairs.clear();
            return Ok(r);
        }
        if sl(&head, 0, 8) == crate::ppkg::PPKG2 {
            let found = crate::ppkg::ppkg_shaders(&src, &label)?;
            let mut r = finish(cx, rel, found, [], Trees::new())?;
            r.pairs.clear();
            return Ok(r);
        }
        if head.as_slice() == crate::bpak::BPAK_SHADER {
            let found = crate::bpak::bpak_shaders(&src, &label)?;
            let mut r = finish(cx, rel, found, [], Trees::new())?;
            r.pairs.clear();
            return Ok(r);
        }
        // REDengine 4's cooked assets: its Switch 2 GPU programs are in the separate RDHS caches
        if ext == ".archive" && sl(&head, 0, 8) == b"RDAR\x0c\0\0\0" {
            return Ok(FileResult::empty(rel));
        }
        // REDengine 3 cooked assets, collision, sound and speech.
        if (ext == ".bundle" && sl(&head, 0, 8) == b"POTATO70")
            || (ext == ".cache" && matches!(sl(&head, 0, 4), b"CC3W" | b"CS3W"))
            // `CPSW` in The Witcher 3 on Switch 2; `CSPW` is what shader_split.py looks for
            || (ext == ".w3speech" && matches!(sl(&head, 0, 4), b"CPSW" | b"CSPW"))
        {
            return Ok(FileResult::empty(rel));
        }
    }
    if matches!(ext, ".data" | ".patch" | ".debug" | ".nxpc")
        && cx.files.exists(f.root, &format!("{stem}.dict"))
    {
        return Ok(FileResult::empty(rel)); // read through its Next Level Games index (nlg_shaders)
    }
    let src = f.loc.open().map_err(ioerr)?;
    let head = src.read(0, 16).map_err(ioerr)?;
    if ext == ".utoc" && head.as_slice() == b"-==--==--==--==-" {
        // Unreal IoStore TOC (inline containers are taken by ue_legacy_jobs, shader libraries by decode_ue_shaders)
        return Ok(FileResult::empty(rel));
    }
    if ext == ".ucas"
        && (cx.files.exists(f.root, &format!("{stem}.utoc"))
            || strip_ucas_shard(stem)
                .is_some_and(|base| cx.files.exists(f.root, &format!("{base}.utoc"))))
    {
        // Unreal IoStore data container (up to 9+ GB; never a loose shader file)
        return Ok(FileResult::empty(rel));
    }
    if ext == ".pak" && crate::uepak::footer(&src).is_ok() {
        // Unreal pak (inline ones are taken by ue_legacy_jobs; archive paks are decoded into ue_shaders)
        return Ok(FileResult::empty(rel));
    }
    let mut found: Vec<Shader> = Vec::new();
    let trees = Trees::new();
    let label = format!("/{rel}");
    let h4 = sl(&head, 0, 4);
    // ---- formats read through their own file layout (the branches of scan_file_in before the generic read)
    if h4 == crate::nlg::NLG_MAGIC {
        crate::nlg::nlg_shaders(cx, f, &src, &label, &mut found)?;
        return finish(cx, rel, found, [], trees);
    }
    if h4 == crate::telltale::TTCZ || h4 == crate::telltale::TTCN {
        // a Telltale .ttarch2 (ttarch2_shaders): only its effect pack holds shaders; an archive whose entry table names none is not read whole
        if crate::telltale::ttarch2_named(&src)? {
            let d = src.read_all().map_err(ioerr)?;
            found.extend(crate::telltale::ttarch2_shaders(&d, &label)?);
        }
        return finish(cx, rel, found, [], trees);
    }
    if rel.ends_with(".pkdswitch") || rel.ends_with(".pkdounce") {
        let idx_rel = format!("{stem}{}", ext.replacen(".pkd", ".pki", 1));
        if let Some(il) = cx.files.get(f.root, &idx_rel) {
            // Double Eleven's resource pack, read through its index (d11_pack_shaders)
            let idx = il.open().and_then(|s| s.read_all()).map_err(ioerr)?;
            let d = src.read_all().map_err(ioerr)?;
            d11_pack_shaders(cx, &idx, &d, &label, &mut found)?;
            return finish(cx, rel, found, [], trees);
        }
    }
    if h4 == [0x50, 0xec, 0x12, 0xba] {
        // a UbiArt IPK archive: its .fxb effect files, without reading the rest
        ipk_shaders(cx, &src, rel, &mut found)?;
        return finish(cx, rel, found, [], trees);
    }
    if h4 == crate::apf::MAGIC {
        // a Vector Unit APF package: every entry decoded and scanned, without reading the package whole
        crate::apf::apf_shaders(cx, &src, rel, &mut found)?;
        return finish(cx, rel, found, [], trees);
    }
    if head.as_slice() == crate::ktgl::KTGL_DATABIN
        && matches!(rel.rsplit('/').next(), Some("databin" | "patchbin"))
    {
        found = crate::ktgl::ktgl_databin_shaders(&src, &label)?;
        return finish(cx, rel, found, [], trees);
    }
    if crate::ktgl::is_ktgl_lnk(&head, rel) {
        found = crate::ktgl::ktgl_lnk_shaders(&src, &label)?;
        return finish(cx, rel, found, [], trees);
    }
    if sl(&head, 0, 8) == IDRK || sl(&head, 0, 8) == PDRK {
        idrk_shaders(&src, &label, &mut found)?;
        return finish(cx, rel, found, [], trees);
    }
    if h4 == crate::rage_wad::MAGIC && rel.rsplit('/').next() == Some(crate::rage_wad::NAME) {
        // RAGE WAD variant with split GLSLC arrays (noire_wad_shaders)
        found = crate::rage_wad::noire_wad_shaders(&src, &label)?;
        return finish(cx, rel, found, [], trees);
    }
    if h4 == b"DCX\0" {
        // FromSoftware DCX: only .shaderbnd.dcx / .shaderbdlebnd.dcx carry shaders; skip compressed asset/map .dcx files without reading them
        let lower = rel.to_ascii_lowercase();
        if lower.ends_with(".shaderbnd.dcx") || lower.ends_with(".shaderbdlebnd.dcx") {
            let d = src.read_all().map_err(ioerr)?;
            crate::jobs::dcx_bnd4_shaders(cx, &d, &label, &mut found)?;
        }
        return finish(cx, rel, found, [], trees);
    }
    if starts(&head, b"bnd2") {
        let d = src.read_all().map_err(ioerr)?;
        found.extend(bnd2_shaders(&d, &label)?);
        return finish(cx, rel, found, [], trees);
    }
    if h4 == crate::sharc::MAGIC {
        // GIANTS Engine shader archive
        let d = src.read_all().map_err(ioerr)?;
        found = crate::sharc::sharc_shaders(&d, &label)?;
        return finish(cx, rel, found, [], trees);
    }
    if sl(&head, 0, 8) == crate::godot_pck::GODOT_PCK3 {
        found = crate::godot_pck::godot_pck_shaders(cx.zstd, &src, &label)?;
        return finish(cx, rel, found, [], trees);
    }
    if ext.eq_ignore_ascii_case(".hvp") && sl(&head, 0, 8) == crate::hvp::HVP6 {
        found = crate::hvp::hvp_shaders(&src, &label)?;
        let mut r = finish(cx, rel, found, [], trees)?;
        r.pairs.clear();
        return Ok(r);
    }
    if starts(&head, b"PAK")
        && let Some(members) = heaps_pak_files(&src)?
    {
        for (nm, off, n) in members {
            if nm.ends_with(&format!("/{HEAPS_CACHE}")) {
                let b = src.read(off, n as usize).map_err(ioerr)?;
                found.extend(heaps_shaders(&b, &format!("/{rel}{nm}"))?);
            }
        }
        return finish(cx, rel, found, [], trees);
    }
    if h4 == b"SPKG" || (h4 == [0, 0, 1, 0] && rel.ends_with(".gz")) {
        let d = src.read_all().map_err(ioerr)?;
        kt_shaders(cx, &d, &label, &mut found)?;
        return finish(cx, rel, found, [], trees);
    }
    if h4 == b"BMSG" || crate::archive::ue3_package_ext(&head, ext) {
        // an Unreal Engine 3 global shader cache or package (ue3_body, ue3_shaders)
        let d = src.read_all().map_err(ioerr)?;
        let body: std::borrow::Cow<'_, [u8]> = if starts(&d, &UE3_TAG) {
            let b = ue3_body(&d, &label, cx.oodle)?;
            let base = rel.rsplit('/').next().unwrap_or(rel);
            if base.starts_with("UniShaderBuffer-") && ext == ".upk" {
                // XCOM 2's shared NVN buffers, which the sibling shader caches name by offset (ba15f55d)
                found.extend(ue3_shared_cache(cx, f, &b)?);
                return finish(cx, rel, found, [], trees);
            }
            std::borrow::Cow::Owned(b)
        } else {
            std::borrow::Cow::Borrowed(&d)
        };
        found.extend(ue3_shaders(&body, &label)?);
        return finish(cx, rel, found, [], trees);
    }
    if h4 == RFRM {
        found.extend(rfrm_shaders(cx, &src, &label)?);
        return finish(cx, rel, found, [], trees);
    }
    if h4 == crate::vfs2::MAGIC {
        // Cornfox & Bros.' VFS2 archive: indexed GLSLC outputs (ba82ccb9)
        found.extend(crate::vfs2::vfs2_shaders(&src, &label)?);
        return finish(cx, rel, found, [], trees);
    }
    if crate::vfs3_early::is_early(&head) {
        // Level-5's early VFS3 archive (Ni no Kuni): VFS2's tables, zstd 0.4 packs; 1.3 GB, read by ranges
        found.extend(crate::vfs3_early::shaders(&src, &label)?);
        return finish(cx, rel, found, [], trees);
    }
    if starts(&head, crate::vfs3::HEADER) {
        for (member, body) in crate::vfs3::shader_members(&src, &label, cx.zstd)? {
            found.extend(glslc_shaders(&body, &format!("/{rel}{member}"), true, &[])?);
        }
        return finish(cx, rel, found, [], trees);
    }
    if h4 == b"BERG" {
        // Snowdrop's SDF data slices: shader objects in individual compressed records
        let d = src.read_all().map_err(ioerr)?;
        found.extend(snowdrop_shaders(cx, &d, &label, true)?);
        return finish(cx, rel, found, [], trees);
    }
    if h4 == crate::snowdrop::SNOWDROP_NVN2 {
        // Loose Snowdrop v43 NVN2 .mcache record
        let d = src.read_all().map_err(ioerr)?;
        found.extend(crate::snowdrop::mcache_shaders(&d, &label)?);
        return finish(cx, rel, found, [], trees);
    }
    if h4 == MTARC {
        let d = src.read_all().map_err(ioerr)?;
        mtarc_shaders(&d, &label, &mut found)?;
        return finish(cx, rel, found, [], trees);
    }
    if h4 == b"SCNE" {
        let d = src.read_all().map_err(ioerr)?;
        for (nm, m) in bea_members(cx, &d, &label)? {
            scan_blob(cx, &m, &format!("/{rel}/{nm}"), &mut found, 0, None)?;
        }
        return finish(cx, rel, found, [], trees);
    }
    if sl(&head, 0, 8) == GFPAK {
        let d = src.read_all().map_err(ioerr)?;
        for (nm, m) in gfpak_members(&d, &label, cx.oodle)? {
            scan_blob(cx, &m, &format!("/{rel}{nm}"), &mut found, 0, None)?;
        }
        return finish(cx, rel, found, [], trees);
    }
    if h4 == b"SRYK" {
        // a Virtuos VBF archive (vbf.py): its compiled effects and loose GPU programs, read one member at a time
        let es = crate::vbf::entries(&src).map_err(Failure::Red)?;
        for e in &es {
            if crate::vbf::wanted(&e.0) {
                let d = crate::vbf::read(&src, e).map_err(Failure::Red)?;
                found.extend(phyre_shaders(&d, &format!("/{rel}/{}", e.0))?);
            }
        }
        return finish(cx, rel, found, [], trees);
    }
    if sl(&head, 0, 8) == crate::dbx::MAGIC {
        // DrinkBox's shader container (shaders.dat.nx), one whole-file format (df20cc25)
        let d = src.read_all().map_err(ioerr)?;
        found.extend(crate::dbx::dbx_shaders(&d, &label)?);
        return finish(cx, rel, found, [], trees);
    }
    if sl(&head, 0, 8) == crate::renderdragon::RENDERDRAGON_MATERIAL {
        // 2b67b381: RenderDragon's bgfx v5 material file with NVN payloads (renderdragon_nvn_material)
        let d = src.read_all().map_err(ioerr)?;
        let found = crate::renderdragon::renderdragon_nvn_material(&d, &label)?;
        return finish(cx, rel, found, [], trees);
    }
    if h4 == crate::redengine::FZLC {
        // REDengine 3's static shader cache (fzlc_shaders)
        found.extend(crate::redengine::fzlc_shaders(cx, &src, &label)?);
        return finish(cx, rel, found, [], trees);
    }
    if crate::gdat::is_gdat(&head) {
        // WORLD OF FINAL FANTASY MAXIMA's GxArchivedFile: compressed shader packages beside whole GLSLC outputs, read one member at a time
        found.extend(crate::gdat::gdat_shaders(&src, &label)?);
        return finish(cx, rel, found, [], trees);
    }
    if sl(&head, 0, 8) == crate::pak2::PAK2 && sl(&head, 12, 16) == [0, 0, 0, 0] {
        // 2b67b381: Super Evil Megacorp's PAK2 v1.1 (magic, version 1.1, zero count high word); skips unrelated PAK2 containers such as Cathode's .pak/.pak_switch
        let d = src.read_all().map_err(ioerr)?;
        let found = crate::pak2::pak2_shaders(&d, &label)?;
        return finish(cx, rel, found, [], trees);
    }
    // byte 8 = 1 or a `.cache` name: the footer distinguishes the RDHS revisions from each other and from unrelated caches (2b67b381: REDengine 4's NVN2 caches, no pairs)
    match crate::redengine::cache_kind(&src, &head, rel)? {
        crate::redengine::CacheKind::Skip => {
            return Ok(FileResult::empty(rel));
        }
        crate::redengine::CacheKind::Switch2 => {
            let d = src.read_all().map_err(ioerr)?;
            let found = crate::redengine::rdhs_switch2_shaders(&d, &label)?;
            let mut r = finish(cx, rel, found, [], trees)?;
            r.pairs.clear();
            return Ok(r);
        }
        crate::redengine::CacheKind::Nvn2 { static_ } => {
            let d = src.read_all().map_err(ioerr)?;
            let found = crate::redengine::rdhs_nvn2_shaders(&d, &label, static_)?;
            let mut r = finish(cx, rel, found, [], trees)?;
            r.pairs.clear();
            return Ok(r);
        }
        crate::redengine::CacheKind::Rdhs3 => {
            found.extend(crate::redengine::rdhs_shaders(cx, &src, &label)?);
            return finish(cx, rel, found, [], trees);
        }
        crate::redengine::CacheKind::No => {}
    }
    let is_rmdp_pair = ext == ".rmdp"
        && rel
            .strip_suffix(ext)
            .is_some_and(|stem| cx.files.get(f.root, &format!("{stem}.bin")).is_some());
    if (is_rmdp_pair || crate::nxcx::is_nxcx(&head))
        && let Some(archive) = crate::nxcx::nxcx_shaders(&src, &label)?
    {
        return finish(cx, rel, archive, [], trees);
    }
    if h4 == crate::falcom::PKA_MAGIC {
        // a Falcom .pka no job took (falcom_pka_jobs plans every one): its blobs, read one at a time
        let es = crate::falcom::falcom_pka_index(&src, &label)?;
        crate::falcom::falcom_pka_shaders(cx, &src, rel, &es, &mut found)?;
        return finish(cx, rel, found, [], trees);
    }
    if head.len() >= 8 && h4 == [0, 0, 0, 0] && u32le(&head, 4)? != 0 {
        // a Falcom .pkg (no magic): its table, then its entries, without reading the package whole
        let n = u32le(&head, 4)? as u64;
        if 8 + 0x50 * n <= src.len()
            && u32le(&src.read(8 + 0x48, 4).map_err(ioerr)?, 0)? as u64 == 8 + 0x50 * n
            && let Some(es) = crate::falcom::falcom_pkg(&src)?
        {
            crate::falcom::falcom_pkg_shaders(cx, &src, &es, &label, &mut found)?;
            return finish(cx, rel, found, [], trees);
        }
    }
    if sl(&head, 0, 8) == b"UnityFS\0" && !crate::codecs::named(rel) && !is_shadercache_nx_src(&src)
    {
        // read block by block, never whole; nothing on the generic path before its own Unity branch takes a file that starts so
        return scan_unity(cx, rel, &src, true, trees);
    }
    if crate::keen_pak::MAGICS.iter().any(|m| h4 == *m) {
        // a KPKl / bKPK archive as a file of its own, read entry by entry (99250a1a)
        let archive = crate::keen_pak::keen_pak_shaders(cx, &src, &label)?;
        if !archive.is_empty() {
            return finish(cx, rel, archive, [], trees);
        }
    }
    if let Some(mask) = unity::xor_mask(&src.read(0, 128).map_err(ioerr)?, src.len()) {
        // RichMan 10's bundles: the same reader, through the mask (94a35a61)
        return scan_unity(cx, rel, &unity::Unmasked(&src, mask), true, trees);
    }
    // ---- the generic path: the bytes, decoded when they are zstd
    let big = src.len() > STREAM_MIN;
    let zstd_head = h4 == ZSTD_MAGIC;
    // a big file nothing at its start opens is searched in chunks: it is read whole only when a container magic is in it. A Unity serialized file of any size is read the same way
    // (through its tables and the objects of the classes asked for): the same readers run on the same bytes, without holding the whole file for each of the threads
    if !zstd_head
        && plain_start(&src.read(0, 256).unwrap_or_else(|_| head.clone()), rel)
        && (big || is_plain_serialized(&src, &head))
        && !is_shadercache_nx_src(&src)
    {
        return scan_plain_big(cx, f, &src, &head, trees);
    }
    let owned: Vec<u8>;
    {
        let raw = src.read_all().map_err(ioerr)?;
        owned = if zstd_head {
            unzs(cx, &raw, &label)?
        } else {
            raw
        };
    }
    scan_after_read(cx, f, owned, &head, trees)
}

/// Is a file's start none of the magics the generic path opens (zstd, gzip, SHN!, CIVBSF, HCPS, xbc1, DRSM, cmp-zlib, RYHP / GFX at +8, a size-prefixed frame, Yaz0, XNB, UnityFS)?
fn plain_start(head: &[u8], rel: &str) -> bool {
    let h = |a: usize, b: usize| sl(head, a, b);
    !(h(0, 4) == b"SHN!"
        || h(0, 4) == crate::archive::EMZ
        || h(0, 4) == crate::nvn::HBH1
        || h(0, 8) == crate::nvn::NNDXDHSC
        || h(0, 4) == crate::cpck::CPCK
        || h(0, 8) == crate::dbx::MAGIC
        || h(0, 8) == CIVBSF
        || h(0, 3) == [0x1f, 0x8b, 0x08]
        || (h(4, 5) == [0x78] && rel.ends_with(".gz"))
        || (h(8, 9) == [0x78] && rel.to_uppercase().ends_with(".ZL_"))
        || h(0, 4) == b"HCPS"
        || h(0, 4) == b"xbc1"
        || h(0, 4) == b"DRSM"
        || h(0, 4) == b"DMPA"
        || h(0, 4) == b"DMXM"
        || h(0, 8) == b"cmp\0zlib"
        || h(0, 4) == b"RYHP"
        || h(0, 8) == b"VPAK\x03\x00\x01\x00"
        || h(0, 8) == b"RFX \x09\x00\x00\x00"
        || h(8, 12) == GFX_MAGIC
        || h(4, 8) == ZSTD_MAGIC
        || h(4, 8) == LZ4_FRAME_MAGIC
        || h(0, 4) == b"Yaz0"
        || crate::codecs::signed(head)
        || crate::codecs::named(rel)
        || h(0, 3) == b"XNB"
        || head.windows(8).any(|w| w == b"UnityFS\0"))
}

/// `ue3_shared_cache(d, path, rel)` (ba15f55d): the UNIS records of `GlobalShaderCache-<platform>.bin` and `RefShaderCache-<platform>.upk` beside `UniShaderBuffer-<platform>.upk`, each
/// naming its control section and code area in the buffer's two arrays
fn ue3_shared_cache(cx: &Ctx<'_>, f: &FileRef, d: &[u8]) -> Res<Vec<Shader>> {
    let rel = &f.rel;
    let (controls, codes) = crate::archive::ue3_shared_buffers(d, &format!("/{rel}"))?;
    let (dir, base) = match rel.rfind('/') {
        Some(i) => (&rel[..i], &rel[i + 1..]),
        None => ("", rel.as_str()),
    };
    let platform = base.strip_prefix("UniShaderBuffer-").unwrap_or(base);
    let platform = platform.strip_suffix(".upk").unwrap_or(platform);
    let mut out = Vec::new();
    for name in [
        format!("GlobalShaderCache-{platform}.bin"),
        format!("RefShaderCache-{platform}.upk"),
    ] {
        let sib = if dir.is_empty() {
            name.clone()
        } else {
            format!("{dir}/{name}")
        };
        let Some(loc) = cx.files.get(f.root, &sib) else {
            continue;
        };
        let label = format!("/{sib}");
        let data = loc.open().and_then(|s| s.read_all()).map_err(ioerr)?;
        let body = if crate::archive::ue3_package_ext(&data, splitext(&name).1) {
            ue3_body(&data, &label, cx.oodle)?
        } else {
            data
        };
        out.extend(crate::archive::ue3_shared_shaders(
            &body, &label, controls, codes,
        )?);
    }
    if out.is_empty() {
        red!("/{rel}: no UNIS references in the sibling shader caches");
    }
    Ok(out)
}

/// Is the file a shadercache.nx (`is_shadercache_nx`, its block table walked through positioned reads): it has no magic, so a big one is not taken for a plain file
fn is_shadercache_nx_src(src: &dyn Source) -> bool {
    crate::archive::shadercache_nx_framing_by(src.len(), &mut |o, n| {
        src.read(o, n).unwrap_or_default()
    })
    .is_some()
}

/// Is this a Unity serialized file (the test `scan_plain_big` and `scan_after_read` both make: three zero bytes at +8 and a plausible header)?
fn is_plain_serialized(src: &dyn Source, head: &[u8]) -> bool {
    sl(head, 8, 11) == [0, 0, 0]
        && src
            .read(0, 48)
            .map(|h| unity::is_serialized(&h, src.len()))
            .unwrap_or(false)
}

/// Header-only check matching `nvn::roulibr_table` without loading a large file into memory.
fn roulibr_table_head(hdr: &[u8], file_len: u64) -> bool {
    if hdr.len() < 0x20 || file_len < 0x20 {
        return false;
    }
    let cnt = u32::from_le_bytes(hdr[0..4].try_into().unwrap()) as usize;
    let one = u32::from_le_bytes(hdr[4..8].try_into().unwrap());
    let tl = u32::from_le_bytes(hdr[8..12].try_into().unwrap()) as usize;
    if one != 1
        || cnt == 0
        || cnt > 64
        || tl != 16 + 16 * cnt
        || (tl as u64) > file_len
        || tl > hdr.len()
    {
        return false;
    }
    for i in 0..cnt {
        let base = 16 + 16 * i;
        let c = u32::from_le_bytes(hdr[base..base + 4].try_into().unwrap()) as u64;
        let cl = u32::from_le_bytes(hdr[base + 4..base + 8].try_into().unwrap()) as u64;
        let kl = u32::from_le_bytes(hdr[base + 8..base + 12].try_into().unwrap()) as u64;
        let z = u32::from_le_bytes(hdr[base + 12..base + 16].try_into().unwrap());
        if z != 0
            || (c & 3) != 0
            || c < tl as u64
            || c.checked_add(0x48).is_none_or(|e| e > file_len)
            || c.checked_add(cl)
                .and_then(|e| e.checked_add(kl))
                .is_none_or(|e| e > file_len)
        {
            return false;
        }
    }
    true
}

/// Header + positioned magic check matching `nvn::nvn_loose_spans` without loading a large file into memory.
fn nvn_loose_head(h48: &[u8], src: &dyn Source) -> bool {
    let file_len = src.len();
    if h48.len() < 0x14 || file_len < 0x14 {
        return false;
    }
    let cn = u32::from_le_bytes(h48[0..4].try_into().unwrap()) as u64;
    let co = u32::from_le_bytes(h48[4..8].try_into().unwrap()) as u64;
    let kn = u32::from_le_bytes(h48[8..12].try_into().unwrap()) as u64;
    let ko = u32::from_le_bytes(h48[12..16].try_into().unwrap()) as u64;
    let (Some(c_end), Some(k_end)) = (co.checked_add(cn), ko.checked_add(kn)) else {
        return false;
    };
    if cn < 0x760
        || kn < 4
        || co < 0x10
        || ko < 0x10
        || c_end > file_len
        || k_end > file_len
        || !(c_end <= ko || k_end <= co)
    {
        return false;
    }
    let Ok(cm) = src.read(co, 4) else {
        return false;
    };
    let Ok(km) = src.read(ko, 4) else {
        return false;
    };
    cm == CTL_MAGIC && (km == GFX_MAGIC || km == crate::ctl::CS_MAGIC)
}

/// A Unity bundle or serialized file: its shaders, or put off to the second pass when no type tree is there to read them with
fn scan_unity(
    cx: &Ctx<'_>,
    rel: &str,
    src: &dyn Source,
    bundle: bool,
    mut trees: Trees,
) -> Res<FileResult> {
    let mut found = Vec::new();
    let mut borrowed = cx.borrowed.clone();
    let first = borrowed.is_empty(); // the file's own trees are collected, for the files that have none
    let t = if first { &mut trees } else { &mut borrowed };
    match unity_shaders(cx, src, bundle, &format!("/{rel}"), &mut found, t) {
        Ok(pairs) => finish(cx, rel, found, pairs, trees),
        Err(Failure::NoTree(_)) if first => Ok(FileResult {
            rel: rel.to_string(),
            uniq: vec![],
            pairs: vec![],
            extra: Extra::Defer(trees, None),
        }),
        Err(e) => Err(e),
    }
}

/// Whether the four bytes of `BAHS`, a GLSLC output or `MGFX` at `p` of a big file start such a thing, by its header alone. Compressed or encrypted data (a
/// Unity game's `.resS` of 2 GiB) has one of them by chance more often than not, and reading the file whole for it got the build killed on a phone of 4 GB.
/// What is asked is what the readers ask themselves (`carve.rs`, `glslc_shaders`, `mgfx_effect`), with a size no real one comes near
fn short_magic_ok(
    src: &dyn Source,
    magic: &[u8],
    p: u64,
    searched: &mut u64,
) -> std::io::Result<bool> {
    const MOST: u64 = 256 << 20;
    /// past it the file is simply read, as before
    const SEARCH_MOST: u64 = 1 << 30;
    let h = src.read(p, 0x68)?;
    let left = src.len() - p;
    let w = |o: usize| u32le(&h, o).map_or(0, u64::from);
    if magic == b"BAHS" {
        let (records, region) = (w(0x18), w(0x1c));
        return Ok(h.len() >= 0x20
            && (0x20..=MOST).contains(&region)
            && records <= MOST
            && records + region <= left);
    }
    if magic == MGFX {
        return Ok(matches!(h.get(4), Some(5 | 8 | 10)));
    }
    let Ok((size, _, first, _)) = crate::glslc::glslc_layout(&h, 0) else {
        return Ok(false);
    };
    let size = size as u64;
    if size > left.min(MOST) {
        return Ok(false);
    }
    if first == 0xa8 {
        return Ok(size > 0);
    }
    if size <= 0x760 {
        return Ok(false);
    }
    *searched += size;
    Ok(*searched > SEARCH_MOST || crate::source::contains_between(src, &CTL_MAGIC, p, p + size)?)
}

/// The tail of `scan_file_in` for a big file whose start is plain: a Unity serialized file is read through its tables, anything else is searched for the container magics first
fn scan_plain_big(
    cx: &Ctx<'_>,
    f: &FileRef,
    src: &dyn Source,
    head: &[u8],
    trees: Trees,
) -> Res<FileResult> {
    let rel = &f.rel;
    let mut found = Vec::new();
    let h48 = src.read(0, 48).map_err(ioerr)?;
    if sl(head, 8, 11) == [0, 0, 0] && unity::is_serialized(&h48, src.len()) {
        return scan_unity(cx, rel, src, false, trees);
    }
    // BNSH, BAHS, a GLSLC output, MGFX, Needle, Ninty_NX, NVNsh, and 'Yaz0' / zstd / CTL_MAGIC for a SARC
    let sumo = sumo_nx();
    let ns: [&[u8]; 11] = [
        b"BNSH\0\0\0\0",
        b"BAHS",
        &GLSLC_MAGIC,
        MGFX,
        NEEDLE,
        NVNSH,
        &sumo,
        crate::nsgz::NSGZ,
        b"Yaz0",
        &ZSTD_MAGIC,
        &CTL_MAGIC,
    ];
    let pre = |a: usize| sl(head, 0, a);
    // a file that opens as a container of ours may hold them in a form of its own (a RAGE effect's records, an archive's members): any place counts there
    let ours = [&b"rgxd"[..], b"SARC", b"NARC", b"DAT\0", b"BAHS", b"RYHP"].contains(&pre(4));
    let mut searched = 0u64;
    let seen = contains_each_if(src, &ns, &mut |i, p| {
        Ok(ours || !(1..4).contains(&i) || short_magic_ok(src, ns[i], p, &mut searched)?)
    })
    .map_err(ioerr)?;
    let is_roulibr = src
        .read(0, 16 + 16 * 64)
        .ok()
        .is_some_and(|hdr| roulibr_table_head(&hdr, src.len()));
    let is_nvn_loose = nvn_loose_head(&h48, src);
    let by_head = pre(4) == b"MSHD"
        || pre(4) == b"NDSR"
        || (pre(4) == b"NARC" && sl(head, 4, 6) == b"\xfe\xff")
        || pre(4) == b"NDVE"
        || pre(4) == b"ROUL"
        || is_roulibr
        || is_nvn_loose
        || sead_prim_nvn1_head(&src.read(0, 0x58).map_err(ioerr)?)
        || is_pacx4(head)
        || pre(8) == crate::archive::PACX402
        || pre(8) == SUMO_MUX
        || pre(12) == crate::forge::ANVIL_CODE;
    // a SARC may hold Yaz0, zstd, or CTL_MAGIC members (6b352934 / Rouleau)
    let sarc_yaz = pre(4) == b"SARC" && (seen[8] || seen[9] || seen[10]);
    if !(seen[..8].iter().any(|&b| b) || by_head || sarc_yaz) {
        return Ok(FileResult::empty(rel));
    }
    let d = src.read_all().map_err(ioerr)?;
    scan_loaded(cx, rel, &d, &mut found)?;
    finish(cx, rel, found, std::iter::empty(), trees)
}

/// the last branch of `scan_file_in`: `scan_blob`, then whole GLSLC outputs in a file no other reader takes
fn scan_loaded(cx: &Ctx<'_>, rel: &str, d: &[u8], found: &mut Vec<Shader>) -> Res<()> {
    let label = format!("/{rel}");
    scan_blob(cx, d, &label, found, 0, None)?;
    // whole GLSLC outputs in a file no other reader takes (FINAL FANTASY TACTICS: its engine's technique files). Metroid Dread's MSHD files hold GLSLC outputs too, which mshd_shaders already reads
    if found.is_empty() && !starts(d, b"MSHD") && contains(d, &GLSLC_MAGIC) {
        found.extend(glslc_shaders(d, &label, false, &[])?);
    }
    Ok(())
}

/// everything `scan_file_in` does once the file's bytes (`d`: decoded when the file is zstd) are in memory
fn scan_after_read(
    cx: &Ctx<'_>,
    f: &FileRef,
    mut d: Vec<u8>,
    head: &[u8],
    trees: Trees,
) -> Res<FileResult> {
    let rel = &f.rel;
    let label = format!("/{rel}");
    let mut found: Vec<Shader> = Vec::new();
    let mut head: Vec<u8> = head.to_vec();
    // Yay0, MIO0, LZ10 / LZ11, XZ, Snappy, Brotli, PRS, LZ2K: what is inside goes on as the file
    if let Some(z) = crate::codecs::open_file(&d, rel, &|z| {
        contains(z, &CTL_MAGIC) || contains(z, b"BNSH\0\0\0\0") || contains(z, b"BAHS")
    }) {
        d = if starts(&z, &ZSTD_MAGIC) {
            unzs(cx, &z, &label)?
        } else {
            z
        };
        head = sl(&d, 0, 16).to_vec();
    }
    if starts(&d, b"SHN!")
        || starts(&d, crate::archive::EMZ)
        || starts(&d, crate::nvn::HBH1)
        || starts(&d, crate::nvn::NNDXDHSC)
        || starts(&d, crate::cpck::CPCK)
        || starts(&d, CIVBSF)
    {
        scan_blob(cx, &d, &label, &mut found, 0, None)?;
        return finish(cx, rel, found, [], trees);
    }
    if starts(&d, &[0x1f, 0x8b, 0x08]) {
        // standard gzip: Skyward Sword HD's Shaders.arc.gz wraps paired GLSLC outputs
        d = ungzip(&d, &label)?;
        head = sl(&d, 0, 16).to_vec(); // later format probes inspect decoded bytes, not the gzip timestamp
    }
    if eq_at(&head, 4, b"\x78")
        && rel.ends_with(".gz")
        && let Some(z) = gust_gz(&d)
    {
        d = z;
        head = sl(&d, 0, 16).to_vec(); // 2b67b381: the probes below read the inflated bytes
    }
    // Team Ninja's sized chunked zlib (ktgl_zl, 2b67b381: Marvel Ultimate Alliance 3's .ZL_ files)
    if eq_at(&head, 8, b"\x78")
        && rel.to_uppercase().ends_with(".ZL_")
        && let Some(z) = crate::archive::ktgl_zl(&d)
    {
        d = z;
        head = sl(&d, 0, 16).to_vec();
    }
    // BioShock Remastered / BioShock 2 Remastered's RomFS shader cache: zlib blocks joined, then NVN records (shadercache_nx, bd3fc779)
    if crate::archive::is_shadercache_nx(&d) {
        let sc = crate::archive::shadercache_nx(&d, &label, false)?;
        if !sc.is_empty() {
            return finish(cx, rel, sc, [], trees);
        }
    }
    // containers the generic prefilter below would drop, read whole by scan_blob: Monolith's (DMPA model packages too, d9a70339), DrinkBox's SHADERS (df20cc25), and Phyre's
    // effects and loose programs (their two lengths before the code)
    if starts(&d, b"HCPS")
        || starts(&d, b"xbc1")
        || starts(&d, b"DRSM")
        || starts(&d, b"DMPA")
        || starts(&d, b"DMXM")
        || starts(&d, b"RYHP")
        || starts(&d, b"cmp\0zlib")
        || starts(&d, crate::dbx::MAGIC)
        || starts(&d, b"VPAK\x03\x00\x01\x00")
        || starts(&d, b"RFX \x09\x00\x00\x00")
        || eq_at(&d, 8, &GFX_MAGIC)
        || length_prefixed_code(&d)
    {
        scan_blob(cx, &d, &label, &mut found, 0, None)?;
        return finish(cx, rel, found, [], trees);
    }
    if !starts(&head, &ZSTD_MAGIC)
        && (eq_at(&head, 4, &ZSTD_MAGIC) || eq_at(&head, 4, &LZ4_FRAME_MAGIC))
    {
        // HAL's .cmp containers (Kirby and the Forgotten Land)
        let u = unsized_frame(cx, &d, &label)?;
        if let std::borrow::Cow::Owned(v) = u {
            d = v;
        }
    }
    if starts(&d, b"Yaz0") {
        d = yaz0(&d, &label)?;
    }
    if starts(&d, b"XNB") && d.len() > 14 && u8at(&d, 4)? == 5 && u8at(&d, 5)? & 0xC0 != 0 {
        if (u8at(&d, 5)? & 0x80) != 0 {
            let head_d = xnb_decompress(&d, &label, true)?;
            if !contains(&head_d, b".EffectReader") {
                return finish(cx, rel, found, [], trees);
            }
            let dec_size = u32le(&d, 10)? as usize;
            d = if head_d.len() >= dec_size {
                head_d
            } else {
                xnb_decompress(&d, &label, false)?
            };
        } else {
            d = xnb_decompress(&d, &label, false)?;
        }
    }
    // sead's NVN1 primitive drawer and font programs: no magic of their own for the tests below
    let sead = sead_prim_nvn1(&d, &label)?;
    if !sead.is_empty() {
        return finish(cx, rel, sead, [], trees);
    }
    let ufs_payload = unity::bundle_payload(&d);
    let is_ufs = ufs_payload.is_some();
    if is_ufs || (eq_at(&d, 8, b"\0\0\0") && unity::is_serialized(sl(&d, 0, 48), d.len() as u64)) {
        let m = MemSource(ufs_payload.unwrap_or(&d));
        return scan_unity(cx, rel, &m, is_ufs, trees);
    }
    let sumo = sumo_nx();
    let pre = |a: usize| sl(&d, 0, a);
    let nothing = !contains(&d, b"BNSH\0\0\0\0")
        && !contains(&d, b"BAHS")
        && pre(4) != b"MSHD"
        && pre(4) != b"NDSR"
        && !(pre(4) == b"NARC" && sl(&d, 4, 6) == b"\xfe\xff")
        && pre(4) != b"NDVE"
        && pre(4) != b"ROUL"
        && !roulibr_table(&d)
        && nvn_loose_spans(&d).is_none()
        && !(pre(4) == b"SARC"
            && (contains(&d, b"Yaz0") || contains(&d, &ZSTD_MAGIC) || contains(&d, &CTL_MAGIC))) // a SARC may hold Yaz0 or zstd members, or control sections (Rouleau); a NARC packed ones (cra.undo)
        && !contains(&d, &GLSLC_MAGIC)
        && !contains(&d, MGFX)
        && !contains(&d, NEEDLE)
        && !is_pacx4(&d)
        && pre(8) != crate::archive::PACX402
        && pre(8) != SUMO_MUX
        && !contains(&d, &sumo)
        && !contains(&d, NVNSH)
        && pre(12) != crate::forge::ANVIL_CODE
        && !contains(&d, crate::nsgz::NSGZ);
    if nothing {
        return Ok(FileResult::empty(rel));
    }
    scan_loaded(cx, rel, &d, &mut found)?;
    finish(cx, rel, found, std::iter::empty(), trees)
}

/// `scan_file(args)`: a file no reader can read is left out, and the split goes on (its red line, or the exception it raised); an unsupported container ends the split
pub fn scan_file(cx: &Ctx<'_>, f: &FileRef) -> Result<FileResult, String> {
    crate::falcom::left_out(cx, &f.rel, scan_file_in(cx, f))
}

/// the scan of a block of bytes in memory the way a `main` is scanned (`scan_blob`, then `glslc_shaders`, ...): used by the main part of the split. `bl`: the version's RomFS
/// `Data/Shaders/Shader.dat` (its bytes and its label, `/[tag/]Data/Shaders/Shader.dat`) when it is a file, read with main's XOR tables (2b67b381, `bl_shader_archive`)
pub fn scan_main_image(
    cx: &Ctx<'_>,
    img: &[u8],
    label: &str,
    bl: Option<(&[u8], &str)>,
) -> Res<Vec<Shader>> {
    let mut found = Vec::new();
    scan_blob(cx, img, label, &mut found, 0, None)?;
    // 2b67b381: Visual Concepts' local ZIP shader entries in the decompressed executable
    if crate::vc::has_header(img) {
        found.extend(crate::vc::embedded(img, label, cx.oodle)?);
    }
    found.extend(glslc_shaders(img, label, false, &[])?);
    if contains(img, b"SLLZ") {
        for (offset, data) in crate::parc::embedded_shaders(img) {
            found.extend(crate::parc::parc_shaders(
                &data,
                &format!("{label}#SLLZ@{offset:#x}"),
            )?);
        }
    }
    if let Some((data, bl_label)) = bl {
        found.extend(crate::bl::bl_shader_archive(data, img, bl_label)?);
    }
    found.extend(tfxo_streams(img, label)?);
    found.extend(retro_main_forms(cx, img, label)?);
    // 2b67b381: Spelunky 2's shader members in the archive embedded in main
    if contains(img, crate::spelunky::PREFIX) {
        found.extend(crate::spelunky::spelunky_shaders(img, label, cx.zstd)?);
    }
    // 99250a1a: the packed archive Darksiders Warmastered Edition's engine keeps its own shaders in
    if crate::keen_pak::MAGICS.iter().any(|m| contains(img, *m)) {
        let img = MemSource(img);
        found.extend(crate::keen_pak::keen_pak_shaders(cx, &img, label)?);
    }
    if contains(img, b"rgxd") {
        found.extend(rgxd_shaders(cx, img, label)?);
    }
    if contains(img, crate::jobs::CGSB) {
        found.extend(crate::jobs::cgsb_scan(img, label)?);
    }
    found.extend(crate::kha::kha_shaders(img, label)?);
    if contains(img, b".rpkg\0") {
        found.extend(crate::glslc::glacier_embedded(img, label)?);
    }
    let known: HashSet<Vec<u8>> = found
        .iter()
        .map(|s| -> Res<Vec<u8>> {
            if nvn2_ctl(&s.ctl) {
                Ok(s.ctl.clone())
            } else {
                let n = u32le(&s.ctl, 0x20)? as usize;
                Ok(sl(&s.ctl, 0, n).to_vec())
            }
        })
        .collect::<Res<_>>()?;
    found.extend(raw_shaders(cx, img, label, &known)?);
    Ok(found)
}

/// Strip a trailing `_s?\d+` shard suffix from an IoStore `.ucas` stem
fn strip_ucas_shard(stem: &str) -> Option<&str> {
    let bytes = stem.as_bytes();
    let mut i = bytes.len();
    while i > 0 && bytes[i - 1].is_ascii_digit() {
        i -= 1;
    }
    if i == bytes.len() {
        return None;
    }
    if i > 0 && bytes[i - 1] == b's' {
        i -= 1;
    }
    if i > 0 && bytes[i - 1] == b'_' {
        Some(&stem[..i - 1])
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bethesda::testkit::nvn2;

    #[test]
    fn unity_switch2_nvn2_program_and_ucas_shard() {
        let (vs_ctl, vs_code) = nvn2(701, St::Vs, 0x100, 0x80);
        let (ps_ctl, ps_code) = nvn2(702, St::Ps, 0x100, 0x80);
        // 37 i32s = 0x94-byte header (9 slots × 4 arrays + 1 trailing word)
        let mut h = [0i32; 37];
        for i in 0..9 {
            h[9 + i] = -1;
        }
        // Slot 0 = VS at offset 0, Slot 1 = PS after VS
        let vs_len = (vs_ctl.len() + vs_code.len()) as i32;
        h[9] = 0;
        h[18] = vs_ctl.len() as i32;
        h[27] = vs_code.len() as i32;
        h[10] = vs_len;
        h[19] = ps_ctl.len() as i32;
        h[28] = ps_code.len() as i32;

        let mut blob = Vec::with_capacity(UNITY_NVN2_HEADER_LEN + vs_len as usize * 2);
        for w in h {
            blob.extend_from_slice(&w.to_le_bytes());
        }
        blob.extend_from_slice(&vs_ctl);
        blob.extend_from_slice(&vs_code);
        blob.extend_from_slice(&ps_ctl);
        blob.extend_from_slice(&ps_code);

        let progs = unity_program(&blob, "/u#sh#var27.0", None, true).unwrap();
        assert_eq!(progs.len(), 2);
        assert_eq!(progs[0].0, St::Vs);
        assert_eq!(progs[1].0, St::Ps);

        assert_eq!(
            strip_ucas_shard("pakchunk0-Switch_s1"),
            Some("pakchunk0-Switch")
        );
        assert_eq!(
            strip_ucas_shard("pakchunk0-Switch_2"),
            Some("pakchunk0-Switch")
        );
        assert_eq!(strip_ucas_shard("pakchunk0-Switch"), None);
    }

    #[test]
    fn non_shader_media_ext_skips_leaf_media_and_never_containers() {
        for skip in [
            ".wem", ".bfstm", ".bwav", ".opus", ".ogg", ".wav", ".mp3", ".usm", ".mp4", ".webm",
            ".bik", ".bk2", ".png", ".jpg", ".PNG", ".MP4", ".ttf", ".otf", ".srt", ".ass",
        ] {
            assert!(is_non_shader_media_ext(skip), "should skip {skip}");
        }
        for keep in [
            "",
            ".cpk",
            ".pak",
            ".bin",
            ".dat",
            ".arc",
            ".sarc",
            ".szs",
            ".zs",
            ".zst",
            ".gz",
            ".zip",
            ".uasset",
            ".ucas",
            ".utoc",
            ".upk",
            ".bundle",
            ".assets",
            ".xnb",
            ".zxnb",
            ".xnz",
            ".wad",
            ".pck",
            ".pkg",
            ".rdb",
            ".drp",
            ".tiger",
            ".k",
            ".fsb",
            ".bnsh",
            ".sharc",
            ".glslcobj",
            ".nsh",
            ".spv",
            ".json",
            ".txt",
        ] {
            assert!(!is_non_shader_media_ext(keep), "must NOT skip {keep}");
        }
    }

    #[test]
    fn narc_bom_detection_matches_little_endian_fe_ff() {
        // NARC header starts with "NARC" + BOM 0xFE 0xFF (stored LE as 0xFFFE).
        let valid = b"NARC\xfe\xff\x00\x01";
        let wrong = b"NARC\xff\xfe\x00\x01";
        assert!(starts(valid, b"NARC") && sl(valid, 4, 6) == b"\xfe\xff");
        assert!(!(starts(wrong, b"NARC") && sl(wrong, 4, 6) == b"\xfe\xff"));
    }

    #[test]
    fn ps_inputs_mask_and_pixel_cover_match_btreeset_reference() {
        // Check exact boundary lengths for NVN1 (base 0x48, needs 0x68) and NVN2 (base 0x18, needs 0x38).
        assert_eq!(ps_inputs_mask(false, &[1u8; 0x67]), None);
        assert!(ps_inputs(false, &[1u8; 0x67]).is_err());
        assert_eq!(ps_inputs_mask(false, &[0u8; 0x68]), Some(0));
        assert_eq!(ps_inputs_mask(true, &[1u8; 0x37]), None);
        assert!(ps_inputs(true, &[1u8; 0x37]).is_err());
        assert_eq!(ps_inputs_mask(true, &[0u8; 0x38]), Some(0));

        let mut code_nvn1 = vec![0u8; 0x68];
        code_nvn1[0x48] = 1;
        code_nvn1[0x48 + 5] = 0xff;
        code_nvn1[0x48 + 31] = 2;
        assert_eq!(
            ps_inputs_mask(false, &code_nvn1),
            Some((1u32 << 0) | (1u32 << 5) | (1u32 << 31))
        );
        assert_eq!(
            ps_inputs(false, &code_nvn1).unwrap(),
            BTreeSet::from([0, 5, 31])
        );

        let mut code_nvn2 = vec![0u8; 0x38];
        code_nvn2[0x18 + 3] = 7;
        code_nvn2[0x18 + 16] = 1;
        assert_eq!(
            ps_inputs_mask(true, &code_nvn2),
            Some((1u32 << 3) | (1u32 << 16))
        );
        assert_eq!(
            ps_inputs(true, &code_nvn2).unwrap(),
            BTreeSet::from([3, 16])
        );

        // Empty and all-zero covers.
        assert_eq!(pixel_cover_of_masks(&BTreeMap::new()), Vec::<String>::new());
        let zeros = BTreeMap::from([("a", 0u32), ("b", 0u32)]);
        assert_eq!(pixel_cover_of_masks(&zeros), Vec::<String>::new());

        // Tie-breaking: identical coverage counts must pick the lexicographically smaller key.
        let tied_masks = BTreeMap::from([
            ("k_c", 0b0011u32),
            ("k_a", 0b0011u32),
            ("k_b", 0b1100u32),
            ("k_0", 0b1100u32),
        ]);
        let tied_sets: BTreeMap<String, BTreeSet<u32>> = tied_masks
            .iter()
            .map(|(&k, &m)| {
                let s = (0..32u32).filter(|&b| (m & (1u32 << b)) != 0).collect();
                (k.to_string(), s)
            })
            .collect();
        assert_eq!(
            pixel_cover_of_masks(&tied_masks),
            pixel_cover_of_inputs(&tied_sets)
        );
        assert_eq!(pixel_cover_of_masks(&tied_masks), vec!["k_0", "k_a"]);

        // Randomized stress cases comparing bitmask cover against BTreeSet reference cover.
        let mut rng = 0x517cc1b727220a95u64;
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };
        for case in 0..200u32 {
            let n = 1 + (next() as usize % 24);
            let mut owned_keys = Vec::with_capacity(n);
            let mut masks_owned = Vec::with_capacity(n);
            for i in 0..n {
                owned_keys.push(format!("{:04x}_{:02}", next() & 0xffff, i));
                // Mix dense, sparse, and zero masks so ties happen frequently.
                let raw = next() as u32;
                let mask = match case % 4 {
                    0 => raw & 0x00ff,
                    1 => raw & (raw >> 8),
                    2 => raw & (1u32 << (raw & 31) | 1u32 << ((raw >> 5) & 31)),
                    _ => raw,
                };
                masks_owned.push(mask);
            }
            let mask_map: BTreeMap<&str, u32> = owned_keys
                .iter()
                .zip(&masks_owned)
                .map(|(k, &m)| (k.as_str(), m))
                .collect();
            let set_map: BTreeMap<String, BTreeSet<u32>> = owned_keys
                .iter()
                .zip(&masks_owned)
                .map(|(k, &m)| {
                    let s = (0..32u32).filter(|&b| (m & (1u32 << b)) != 0).collect();
                    (k.clone(), s)
                })
                .collect();
            assert_eq!(
                pixel_cover_of_masks(&mask_map),
                pixel_cover_of_inputs(&set_map),
                "case {case}"
            );
        }
    }
}

#[cfg(test)]
mod short_magic_tests {
    use super::*;

    fn noise(n: usize) -> Vec<u8> {
        let mut x = 0x9e37_79b9_7f4a_7c15u64;
        (0..n.div_ceil(8))
            .flat_map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x.to_le_bytes()
            })
            .take(n)
            .collect()
    }

    fn put(d: &mut [u8], at: usize, b: &[u8]) {
        d[at..at + b.len()].copy_from_slice(b);
    }

    fn ok(d: &[u8], magic: &[u8], p: u64) -> bool {
        short_magic_ok(&MemSource(d), magic, p, &mut 0).unwrap()
    }

    /// Four bytes that are there by chance in packed data are not what they name; a header that says so is.
    #[test]
    fn four_bytes_alone_do_not_make_a_container() {
        const AT: usize = 1 << 20;
        let mut d = noise(4 << 20);
        for m in [&b"BAHS"[..], &GLSLC_MAGIC, MGFX] {
            put(&mut d, AT, m);
            assert!(!ok(&d, m, AT as u64), "{m:02x?} in noise");
            assert!(!ok(&d[..AT + 4], m, AT as u64), "{m:02x?} at the very end");
        }
        // agl's library: records and code region within the file
        put(&mut d, AT, b"BAHS");
        put(&mut d, AT + 0x18, &0x400u32.to_le_bytes());
        put(&mut d, AT + 0x1c, &0x2000u32.to_le_bytes());
        assert!(ok(&d, b"BAHS", AT as u64));
        // a MonoGame effect
        put(&mut d, AT, b"MGFX\x0a");
        assert!(ok(&d, MGFX, AT as u64));
        // a GLSLC output of 0x3000 bytes: only with a control section in it
        put(&mut d, AT, &GLSLC_MAGIC);
        put(&mut d, AT + 0x30, &[0; 4]);
        put(&mut d, AT + 0x44, &0x3000u32.to_le_bytes());
        assert!(!ok(&d, &GLSLC_MAGIC, AT as u64), "no control section");
        put(&mut d, AT + 0x1000, &CTL_MAGIC);
        assert!(ok(&d, &GLSLC_MAGIC, AT as u64));
        // the Switch 2 one says it by its version
        put(&mut d, AT + 0x1000, &[0; 4]);
        put(&mut d, AT + 0x30, &0xc9u32.to_le_bytes());
        put(&mut d, AT + 0x44, &[0; 4]);
        put(&mut d, AT + 0x5c, &0x500u32.to_le_bytes());
        assert!(ok(&d, &GLSLC_MAGIC, AT as u64));
    }

    /// The search goes on past a place that does not count to one that does, also across the edge of a window.
    #[test]
    fn a_later_real_one_is_still_found() {
        let mut d = noise(3 << 20);
        let places = [5usize, (1 << 20) - 2, 2 << 20];
        for at in places {
            put(&mut d, at, b"MGFX\0");
        }
        d[places[2] + 4] = 8;
        let mut asked = Vec::new();
        let src = MemSource(&d);
        let seen = contains_each_if(&src, &[MGFX], &mut |_, p| {
            asked.push(p as usize);
            short_magic_ok(&src, MGFX, p, &mut 0)
        })
        .unwrap();
        assert_eq!(seen, [true]);
        assert_eq!(asked, places);
    }

    #[test]
    fn length_prefixed_stage_records_past_offset_8_are_read() {
        let make_prog = |stage: St, seed: u64| -> Vec<u8> {
            let (ctl, code) = crate::bethesda::testkit::shader(seed, stage, 0x100);
            let mut p = Vec::with_capacity(code.len() + ctl.len());
            p.extend_from_slice(&code);
            p.extend_from_slice(&ctl);
            p
        };
        let record = |stage: St, seed: u64, tail_len: usize| -> Vec<u8> {
            let mut r = Vec::new();
            r.extend_from_slice(&0x100u32.to_le_bytes());
            r.extend_from_slice(&0x880u32.to_le_bytes());
            r.extend_from_slice(&make_prog(stage, seed));
            r.resize(r.len() + tail_len, 0x11);
            r
        };
        let mut cache = Vec::new();
        cache.extend_from_slice(&0x12u32.to_le_bytes());
        cache.extend_from_slice(&3u32.to_le_bytes());
        cache.extend_from_slice(&record(St::Vs, 10, 0x44));
        cache.extend_from_slice(&record(St::Ps, 20, 0x58));
        cache.extend_from_slice(&record(St::Vs, 30, 0x30));

        assert!(length_prefixed_code(&cache));
        assert!(length_prefixed_code_src(&MemSource(&cache)));
        assert!(length_prefixed_code(&record(St::Vs, 90, 0))); // FFX/X-2 loose program (+8)

        // Mismatched code length in control section -> rejected
        let mut bad_len = cache.clone();
        bad_len[16 + 0x100 + 0x704..16 + 0x100 + 0x708].copy_from_slice(&0x104u32.to_le_bytes());
        assert!(!length_prefixed_code(&bad_len));

        // No lengths before the code -> rejected
        let mut no_lens = vec![0u8; 16];
        no_lens.extend_from_slice(&make_prog(St::Vs, 10));
        assert!(!length_prefixed_code(&no_lens));

        // Control shorter than declared -> rejected
        let mut trunc = Vec::new();
        trunc.extend_from_slice(&0x12u32.to_le_bytes());
        trunc.extend_from_slice(&1u32.to_le_bytes());
        trunc.extend_from_slice(&0x100u32.to_le_bytes());
        trunc.extend_from_slice(&0x880u32.to_le_bytes());
        let p = make_prog(St::Vs, 10);
        trunc.extend_from_slice(&p[..p.len() - 0x100]);
        assert!(!length_prefixed_code(&trunc));

        // Non-length word where control length belongs -> rejected
        let mut bad_cn = Vec::new();
        bad_cn.extend_from_slice(&0x12u32.to_le_bytes());
        bad_cn.extend_from_slice(&1u32.to_le_bytes());
        bad_cn.extend_from_slice(&0x100u32.to_le_bytes());
        bad_cn.extend_from_slice(&0xdead_beefu32.to_le_bytes());
        bad_cn.extend_from_slice(&make_prog(St::Vs, 10));
        assert!(!length_prefixed_code(&bad_cn));

        // Unknown RFX version -> still rejected
        let mut rfx10 = Vec::new();
        rfx10.extend_from_slice(b"RFX ");
        rfx10.extend_from_slice(&10u32.to_le_bytes());
        rfx10.extend_from_slice(&record(St::Vs, 10, 0));
        assert!(!length_prefixed_code(&rfx10));

        // Full scan_file_in finds all 3 stages in cache/shaders.nx
        let tmp =
            std::env::temp_dir().join(format!("ibuilder-thumper-test-{}.nx", std::process::id()));
        std::fs::write(&tmp, &cache).unwrap();
        let rules = crate::ctl::KeyRules::default();
        let zstd = crate::zstd::Ruzstd;
        let trees = Trees::new();
        let dicts = HashMap::new();
        let files = crate::split::FileIndex::empty();
        let log = |_: &str| {};
        let cx = Ctx {
            rules: &rules,
            zstd: &zstd,
            common: None,
            borrowed: &trees,
            zdicts: &dicts,
            log: &log,
            files: &files,
            oodle: None,
            bahs_var: std::cell::RefCell::new(HashMap::new()),
            target_nvn2: None,
        };
        let f = FileRef {
            root: 0,
            rel: "cache/shaders.nx".into(),
            loc: Loc::Path(tmp.clone(), cache.len() as u64),
        };
        let res = scan_file_in(&cx, &f).unwrap();
        let _ = std::fs::remove_file(&tmp);
        assert_eq!(res.uniq.len(), 3);
        let mut stages: Vec<St> = res.uniq.iter().map(|(_, v)| v.st).collect();
        stages.sort_by_key(|s| s.short());
        assert_eq!(stages, vec![St::Ps, St::Vs, St::Vs]);
    }
}
