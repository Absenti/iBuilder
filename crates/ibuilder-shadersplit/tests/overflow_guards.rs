//! Offsets and sizes read from a corrupt archive must be refused, never wrapped (debug: overflow panic, release: a loop or a bypassed bound).

use ibuilder_shadersplit::archive::{bea_members, heaps_pak_files, idrk_entries};
use ibuilder_shadersplit::ctl::KeyRules;
use ibuilder_shadersplit::glslc::raw_shaders;
use ibuilder_shadersplit::jobs::zip_entries;
use ibuilder_shadersplit::rt::parse_module;
use ibuilder_shadersplit::scan_types::Ctx;
use ibuilder_shadersplit::source::{MemSource, Source};
use ibuilder_shadersplit::split::FileIndex;
use ibuilder_shadersplit::unity::Trees;
use ibuilder_shadersplit::unity_bundle::Bundle;
use ibuilder_shadersplit::zstd::Ruzstd;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

fn with_cx<T>(f: impl FnOnce(&Ctx<'_>) -> T) -> T {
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

fn put(b: &mut [u8], at: usize, v: &[u8]) {
    b[at..at + v.len()].copy_from_slice(v);
}

#[test]
fn idrk_entry_length_that_wraps_o_backwards_is_refused() {
    let mut d = vec![0u8; 0x80];
    for at in [0usize, 0x40] {
        put(&mut d, at, b"IDRK0000");
    }
    put(&mut d, 8, &0x40u64.to_le_bytes());
    put(&mut d, 0x48, &(u64::MAX - 0x3f).to_le_bytes()); // 0x40 + esz wraps to 0
    assert!(idrk_entries(&MemSource(&d)).is_err());
}

#[test]
fn idrk_entry_ending_just_below_u64_max_ends_the_scan() {
    // 0x40 + esz = u64::MAX - 0xf: no wrap, but the next `o + 0x30` overflowed
    let mut d = vec![0u8; 0x80];
    for at in [0usize, 0x40] {
        put(&mut d, at, b"IDRK0000");
    }
    put(&mut d, 8, &0x40u64.to_le_bytes());
    put(&mut d, 0x48, &(u64::MAX - 0x4f).to_le_bytes());
    let out = idrk_entries(&MemSource(&d)).expect("ends like Python's scan");
    assert_eq!(out.len(), 2);
}

#[test]
fn bea_inline_entry_without_a_size_is_refused() {
    let mut d = vec![0u8; 0x80];
    put(&mut d, 0x20, &3u64.to_le_bytes()); // n
    put(&mut d, 0x28, &0x40u64.to_le_bytes()); // arr, inline
    put(&mut d, 0x40, b"ASST"); // size 0: `o` would never advance
    assert!(with_cx(|cx| bea_members(cx, &d, "t")).is_err());
}

#[test]
fn heaps_pak_position_at_i64_max_is_not_added_to_the_size() {
    let mut d = Vec::new();
    d.extend_from_slice(b"PAK\0");
    d.extend_from_slice(&34i32.to_le_bytes());
    d.extend_from_slice(&0i32.to_le_bytes());
    d.extend_from_slice(&[0, 2]); // empty name, file with an f64 position
    d.extend_from_slice(&1e30f64.to_le_bytes()); // saturates to i64::MAX
    d.extend_from_slice(&[0u8; 8]);
    d.extend_from_slice(b"DATA");
    assert!(matches!(heaps_pak_files(&MemSource(&d)), Ok(None)));
}

#[test]
fn unity_node_extent_past_i64_max_does_not_overflow() {
    let mut info = vec![0u8; 16];
    info.extend_from_slice(&0i32.to_be_bytes()); // no blocks
    info.extend_from_slice(&1i32.to_be_bytes()); // one node
    info.extend_from_slice(&i64::MAX.to_be_bytes());
    info.extend_from_slice(&1i64.to_be_bytes());
    info.extend_from_slice(&0u32.to_be_bytes());
    info.extend_from_slice(b"a\0");
    let mut d = b"UnityFS\0".to_vec();
    d.extend_from_slice(&6u32.to_be_bytes());
    d.extend_from_slice(b"5.x\0\0");
    d.extend_from_slice(&0i64.to_be_bytes());
    d.extend_from_slice(&(info.len() as u32).to_be_bytes());
    d.extend_from_slice(&(info.len() as u32).to_be_bytes());
    d.extend_from_slice(&0u32.to_be_bytes()); // stored, info after the header
    d.extend_from_slice(&info);
    let src = MemSource(&d);
    let bundle = Bundle::open(&src).unwrap();
    let files: Vec<_> = bundle.files().map(|(n, f)| (n, f.len())).collect();
    assert_eq!(files, [("a", 0)]);
}

#[test]
fn bnsh_magic_in_the_last_bytes_does_not_fail_the_scan() {
    let d = b"BNSH\0\0\0\0".to_vec();
    let r = with_cx(|cx| raw_shaders(cx, &d, "t", &HashSet::new()));
    assert!(r.unwrap().is_empty());
}

#[test]
fn zip64_local_header_offset_that_wraps_is_refused() {
    // [1 junk byte][central directory][ZIP64 EOCD][locator][EOCD]; the locator points into the directory, so the real
    // EOCD64 is found by scanning and `concat` is 1; the entry's ZIP64 offset is u64::MAX
    let mut cd = vec![0u8; 46 + 1 + 4 + 24];
    put(&mut cd, 0, b"PK\x01\x02");
    for at in [20usize, 24, 42] {
        put(&mut cd, at, &[0xff; 4]);
    }
    put(&mut cd, 28, &1u16.to_le_bytes());
    put(&mut cd, 30, &28u16.to_le_bytes());
    cd[46] = b'a';
    put(&mut cd, 47, &1u16.to_le_bytes());
    put(&mut cd, 49, &24u16.to_le_bytes());
    put(&mut cd, 51, &1u64.to_le_bytes());
    put(&mut cd, 59, &1u64.to_le_bytes());
    put(&mut cd, 67, &u64::MAX.to_le_bytes());
    let s = cd.len() as u64;
    let mut e64 = vec![0u8; 56];
    put(&mut e64, 0, b"PK\x06\x06");
    put(&mut e64, 40, &s.to_le_bytes());
    put(&mut e64, 48, &0u64.to_le_bytes());
    let mut loc = vec![0u8; 20];
    put(&mut loc, 0, b"PK\x06\x07");
    put(&mut loc, 8, &s.to_le_bytes()); // inside the directory, not a magic
    let mut eocd = vec![0u8; 22];
    put(&mut eocd, 0, b"PK\x05\x06");
    put(&mut eocd, 10, &0xffffu16.to_le_bytes());
    let mut z = vec![0u8];
    z.extend_from_slice(&cd);
    z.extend_from_slice(&e64);
    z.extend_from_slice(&loc);
    z.extend_from_slice(&eocd);
    assert!(zip_entries(&MemSource(&z)).is_err());
}

/// An outer header, one region at 0x10..0x20 of a 0x20-byte code, one entry, and the smallest inner record that parses.
fn module(patch_offset: u64) -> (Vec<u8>, Vec<u8>) {
    struct W(Vec<u8>);
    impl W {
        fn align(&mut self, a: usize) {
            while !self.0.len().is_multiple_of(a) {
                self.0.push(0);
            }
        }
        fn zeros(&mut self, n: usize) {
            self.0.extend(std::iter::repeat_n(0, n));
        }
        fn u32(&mut self, v: u32) {
            self.align(4);
            self.0.extend_from_slice(&v.to_le_bytes());
        }
        fn u64(&mut self, v: u64) {
            self.align(8);
            self.0.extend_from_slice(&v.to_le_bytes());
        }
        fn name(&mut self, s: &[u8]) {
            self.u64(s.len() as u64);
            self.0.extend_from_slice(s);
        }
    }
    let mut m = vec![0u8; 128];
    m[120] = b'r';
    let mut w = W(m);
    // inner starts at 128
    w.zeros(16);
    w.u64(0); // vector(1)
    w.align(8);
    w.zeros(0xc5);
    w.u64(0);
    w.zeros(3);
    w.u32(0);
    w.u64(0);
    w.u32(0);
    w.name(b"m");
    w.align(8);
    w.zeros(0x24);
    w.u32(0);
    w.u64(0); // runtime records
    w.u64(1); // entries
    w.name(b"e");
    w.align(4);
    let at = w.0.len();
    w.zeros(36);
    w.0[at..at + 4].copy_from_slice(&1u32.to_le_bytes());
    w.zeros(9);
    w.u32(0);
    w.u64(1); // regions
    w.name(b"r");
    w.align(4);
    w.zeros(68);
    w.align(8);
    w.zeros(64);
    w.u64(0);
    w.u64(0);
    w.zeros(1);
    w.u32(0);
    w.u64(0);
    w.zeros(2);
    w.u32(0);
    w.u64(0);
    w.align(4);
    w.zeros(6);
    w.u32(0);
    w.u64(0); // named records
    w.zeros(1);
    w.u64(0);
    w.u64(0);
    w.u64(0);
    w.u32(0);
    w.u32(0);
    w.u64(0); // resources
    w.zeros(1);
    w.u32(0);
    w.u64(0);
    let mut m = w.0;
    let inner = (m.len() - 128) as u32;
    let h: [u32; 14] = [0, 0, inner, 128, 1, 56, 60, 64, 68, 1, 80, 1, 72, 0];
    for (i, v) in h.iter().enumerate() {
        m[4 * i..4 * i + 4].copy_from_slice(&v.to_le_bytes());
    }
    m[56..60].copy_from_slice(&0x10u32.to_le_bytes()); // region start
    m[60..64].copy_from_slice(&0x10u32.to_le_bytes()); // region size
    m[64..68].copy_from_slice(&120u32.to_le_bytes()); // region name
    m[72..76].copy_from_slice(&1u32.to_le_bytes()); // entry region count
    m[80..88].copy_from_slice(&patch_offset.to_le_bytes());
    m[108..112].copy_from_slice(&0x10u32.to_le_bytes()); // region_base
    (m, vec![0u8; 0x20])
}

#[test]
fn relocation_patch_offset_that_wraps_is_refused() {
    let (m, code) = module(0);
    assert_eq!(
        parse_module(&m, &code),
        Ok(()),
        "the hand-built module is valid"
    );
    let (m, code) = module(0xffff_ffff_ffff_fff0);
    assert!(parse_module(&m, &code).is_err());
}
