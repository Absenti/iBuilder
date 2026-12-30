//! What several files of these tests make alike: synthetic shaders and the files around them, a scan context, the damage a vector asks for, digests.
#![allow(dead_code)] // tests/decode_cap.rs, a program of its own, uses two of them

use ibuilder_shadersplit::Ruzstd;
use ibuilder_shadersplit::ctl::*;
use ibuilder_shadersplit::scan_types::{Ctx, Shader};
use ibuilder_shadersplit::split::FileIndex;
use ibuilder_shadersplit::unity::Trees;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;

pub fn lcg(seed: u64, n: usize) -> Vec<u8> {
    let mut x = seed;
    (0..n)
        .map(|_| {
            x = x
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (x >> 56) as u8
        })
        .collect()
}

/// a control section + code area of stage `st`, as `mk_shader` of the vector generator makes them
pub fn shader(seed: u64, st: St) -> (Vec<u8>, Vec<u8>) {
    let (n, ncode) = (0x850usize, 0x100usize);
    let mut code = lcg(seed, ncode);
    let mut ctl = lcg(seed + 1, n);
    ctl[..4].copy_from_slice(&CTL_MAGIC);
    ctl[0x20..0x24].copy_from_slice(&(n as u32).to_le_bytes());
    ctl[0x704..0x708].copy_from_slice(&(ncode as u32).to_le_bytes());
    for buf in [&mut ctl[4..], &mut code[..]] {
        let mut i = 0;
        while let Some(p) = buf[i..].windows(4).position(|w| w == CTL_MAGIC) {
            buf[i + p] ^= 0x55;
            i += p + 1;
        }
    }
    if st == St::Cs {
        code[..4].copy_from_slice(&CS_MAGIC);
        ctl[0x748..0x758].copy_from_slice(&[64, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0]); // the thread group, then 0 bytes of shared memory
    } else {
        code[..4].copy_from_slice(&GFX_MAGIC);
        let w: u32 = if st == St::Vs { 0x461 } else { 1 | (5 << 10) };
        code[0x30..0x34].copy_from_slice(&w.to_le_bytes());
    }
    (ctl, code)
}

/// a BNSH file with one program: a vertex and a pixel shader
pub fn bnsh(seed: u64) -> Vec<u8> {
    let mut d = vec![0u8; 0x100];
    d[..8].copy_from_slice(b"BNSH\0\0\0\0");
    d[0x60..0x64].copy_from_slice(b"grsc");
    d[0x7c..0x80].copy_from_slice(&1u32.to_le_bytes());
    d[0x80..0x88].copy_from_slice(&0x100u64.to_le_bytes());
    d.extend_from_slice(&[0u8; 0x40]);
    let prog = d.len();
    d.extend_from_slice(&[0u8; 0x50]);
    d[0x110..0x118].copy_from_slice(&(prog as u64).to_le_bytes());
    for (si, st) in [(0usize, St::Vs), (4, St::Ps)] {
        let (ctl, code) = shader(seed + si as u64, st);
        let sc = d.len();
        d.extend_from_slice(&[0u8; 0x20]);
        let pctl = d.len();
        d.extend_from_slice(&ctl);
        let pcode = d.len();
        d.extend_from_slice(&code);
        d[sc + 8..sc + 16].copy_from_slice(&(pctl as u64).to_le_bytes());
        d[sc + 16..sc + 24].copy_from_slice(&(pcode as u64).to_le_bytes());
        d[sc + 24..sc + 28].copy_from_slice(&(code.len() as u32).to_le_bytes());
        d[sc + 28..sc + 32].copy_from_slice(&(ctl.len() as u32).to_le_bytes());
        d[prog + 8 + 8 * si..prog + 16 + 8 * si].copy_from_slice(&(sc as u64).to_le_bytes());
    }
    let n = d.len() as u32;
    d[0x1c..0x20].copy_from_slice(&n.to_le_bytes());
    d
}

/// a GLSLC output of one stage
pub fn glslc(seed: u64, st: St) -> Vec<u8> {
    let (ctl, code) = shader(seed, st);
    let hdr = 0x90 + 0x90;
    let total = hdr + ctl.len() + code.len();
    let mut d = vec![0u8; total];
    d[..4].copy_from_slice(&GLSLC_MAGIC);
    d[0x44..0x48].copy_from_slice(&(total as u32).to_le_bytes());
    d[0x4c..0x50].copy_from_slice(&1u32.to_le_bytes());
    d[0x90..0x94].copy_from_slice(&((ctl.len() + code.len()) as u32).to_le_bytes());
    d[0x94..0x98].copy_from_slice(&(hdr as u32).to_le_bytes());
    d[0x90 + 0x34..0x90 + 0x38].copy_from_slice(&(ctl.len() as u32).to_le_bytes());
    d[0x90 + 0x38..0x90 + 0x3c].copy_from_slice(&(code.len() as u32).to_le_bytes());
    d[0x90 + 0x3c..0x90 + 0x40].copy_from_slice(&(ctl.len() as u32).to_le_bytes());
    d[hdr..hdr + ctl.len()].copy_from_slice(&ctl);
    d[hdr + ctl.len()..].copy_from_slice(&code);
    d
}

/// an uncompressed NSO with `text` as its text segment
pub fn nso(text: &[u8]) -> Vec<u8> {
    let mut h = vec![0u8; 0x100];
    h[..4].copy_from_slice(b"NSO0");
    let (n, end) = (
        text.len() as u32,
        text.len().next_multiple_of(0x1000) as u32,
    );
    for (i, (file, mem, size)) in [(0x100, 0, n), (0x100 + n, end, 0), (0x100 + n, end, 0)]
        .into_iter()
        .enumerate()
    {
        for (k, v) in [file, mem, size].into_iter().enumerate() {
            h[0x10 + i * 0x10 + 4 * k..][..4].copy_from_slice(&u32::to_le_bytes(v));
        }
    }
    [h, text.to_vec()].concat()
}

/// a scan context with nothing in it (no dictionaries, no other files), for the readers that take one
pub fn with_cx<T>(f: impl FnOnce(&Ctx<'_>) -> T) -> T {
    let rules = KeyRules::default();
    let (trees, dicts, files, log) = (
        Trees::new(),
        HashMap::new(),
        FileIndex::empty(),
        |_: &str| {},
    );
    let cx = Ctx {
        rules: &rules,
        zstd: &Ruzstd,
        common: None,
        borrowed: &trees,
        zdicts: &dicts,
        log: &log,
        files: &files,
        oodle: None,
        bahs_var: RefCell::new(HashMap::new()),
        target_nvn2: None,
    };
    f(&cx)
}

/// `base` with the bytes a vector changes (`muts`), cut where it says (`cut`)
pub fn damaged(base: &[u8], r: &Value) -> Vec<u8> {
    let mut b = base.to_vec();
    for m in r["muts"].as_array().unwrap() {
        b[m[0].as_u64().unwrap() as usize] = m[1].as_u64().unwrap() as u8;
    }
    if let Some(c) = r["cut"].as_u64() {
        b.truncate(c as usize);
    }
    b
}

pub fn sha(b: &[u8]) -> String {
    Sha256::digest(b)
        .iter()
        .map(|x| format!("{x:02x}"))
        .collect()
}

pub fn sha16(b: &[u8]) -> String {
    sha(b)[..16].to_string()
}

/// the shaders a reader found, as the vectors' generators record them
pub fn shaders(v: &[Shader]) -> Value {
    v.iter()
        .map(|s| {
            json!([
                s.label,
                s.st.short(),
                sha16(&[s.ctl.as_slice(), &s.code].concat())
            ])
        })
        .collect()
}

/// `v` with `norm` applied to every text in it
pub fn norm_v(v: &Value, norm: fn(&str) -> String) -> Value {
    match v {
        Value::String(s) => Value::String(norm(s)),
        Value::Array(a) => a.iter().map(|v| norm_v(v, norm)).collect(),
        Value::Object(o) => o
            .iter()
            .map(|(k, v)| (k.clone(), norm_v(v, norm)))
            .collect(),
        v => v.clone(),
    }
}

/// zlib words an invalid code met by its fast path as one message and by its slow path (what `zlibx` models, and upstream's fast path) as two: the words are not compared
pub fn zmsg(s: &str) -> String {
    s.replace("invalid literal/length/distance code", "invalid code")
        .replace("invalid literal/length code", "invalid code")
        .replace("invalid distance code", "invalid code")
}

pub fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let t = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &t);
        } else {
            std::fs::copy(e.path(), &t).unwrap();
        }
    }
}
