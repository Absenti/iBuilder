//! How long a built-in reader and the same reader written in the format readers' language (`tests/readers/*.ibr`) take on the same big container, made here: the crate's test shaders, many
//! times, each copy with bytes of its own.
//!
//! ```text
//! cargo run --release -p ibuilder-shadersplit --example readersbench [shaders] [folder]
//! ```
//! With a folder, the containers are written there and nothing is timed (to split them with the CLI).

use ibuilder_readers::Reader;
use ibuilder_shadersplit::readers::try_file;
use ibuilder_shadersplit::scan_types::Shader;
use ibuilder_shadersplit::source::MemSource;
use ibuilder_shadersplit::{bpak, cpck, pak2};
use std::io::Write;
use std::path::Path;
use std::time::Instant;

fn le(v: &mut Vec<u8>, words: &[u32]) {
    for w in words {
        v.extend_from_slice(&w.to_le_bytes());
    }
}

/// `n` shaders: code of 1 to 13 KB from a small vocabulary of instructions (it compresses about as real code does), the control section of a test shader
fn shaders(n: usize) -> Vec<Shader> {
    let d = std::fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/data/games/sync154-archives1/RomFS/Data/sh.bpak"),
    )
    .unwrap();
    let base = bpak::bpak_shaders(&MemSource(&d), "x").unwrap();
    let mut x = 0x9e37_79b9_7f4a_7c15u64;
    let mut rnd = || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    let words: Vec<u64> = (0..300).map(|_| rnd()).collect();
    (0..n)
        .map(|_| {
            let mut s = base[rnd() as usize % base.len()].clone();
            s.code.truncate(0x80);
            for _ in 0..(120 + rnd() % 1500) {
                let w = words[(rnd() % 300) as usize & (rnd() % 300) as usize];
                s.code.extend_from_slice(&w.to_le_bytes());
            }
            s.code.extend_from_slice(&rnd().to_le_bytes());
            let len = s.code.len() as u32;
            s.ctl[0x704..0x708].copy_from_slice(&len.to_le_bytes());
            s
        })
        .collect()
}

fn make_bpak(s: &[Shader]) -> Vec<u8> {
    let (mut d, mut index) = (b"BPAK\x01\0\0\0\x02\0\0\0\x01\0\0\0".to_vec(), Vec::new());
    d.resize(24, 0);
    for (i, s) in s.iter().enumerate() {
        let stage = match s.st.short() {
            "vs" => 0,
            "ps" => 1,
            "gs" => 2,
            "hs" => 3,
            "ds" => 4,
            _ => 5,
        };
        let mut m = Vec::new();
        le(&mut m, &[stage, s.ctl.len() as u32, s.code.len() as u32, 0]);
        m.extend_from_slice(&s.code);
        m.extend_from_slice(&s.ctl);
        let z = lz4_flex::block::compress(&m);
        let name = format!("shaders/{i:06}.sbc");
        index.push(0);
        le(&mut index, &[name.len() as u32]);
        index.extend_from_slice(name.as_bytes());
        le(&mut index, &[m.len() as u32, z.len() as u32, 0, 0]);
        index.extend_from_slice(&(d.len() as u64 - 24).to_le_bytes());
        d.extend(z);
    }
    let head = [
        (s.len() as u32).to_le_bytes(),
        (index.len() as u32).to_le_bytes(),
    ]
    .concat();
    d[16..24].copy_from_slice(&head);
    d.extend(index);
    d
}

/// PAK2 whose entries are zlib resources around one GLSLC output, the output of a test game with other code
fn make_pak2(s: &[Shader]) -> Vec<u8> {
    let zlib = |d: &[u8]| {
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        z.write_all(d).unwrap();
        z.finish().unwrap()
    };
    let (mut d, mut index) = (b"PAK2\x01\0\x01\0".to_vec(), Vec::new());
    d.resize(0x28, 0);
    for (i, s) in s.iter().enumerate() {
        // one section: header of 0x90 bytes, the section's of 0x90, the control section, the code
        let mut g = vec![0u8; 0x120];
        let whole = g.len() + s.ctl.len() + s.code.len();
        let mut put = |o: usize, v: u32| g[o..o + 4].copy_from_slice(&v.to_le_bytes());
        put(0, 0x1986_6891);
        put(0x44, whole as u32);
        put(0x4c, 1);
        let h = 0x90;
        put(h, (s.ctl.len() + s.code.len()) as u32);
        put(h + 4, 0x120);
        put(h + 0x34, s.ctl.len() as u32);
        put(h + 0x38, s.code.len() as u32);
        put(h + 0x3c, s.ctl.len() as u32);
        g.extend_from_slice(&s.ctl);
        g.extend_from_slice(&s.code);
        let body = zlib(&g);
        let mut r = b"RSC0".to_vec();
        le(&mut r, &[body.len() as u32, g.len() as u32, 1]);
        r.resize(0x20, 0);
        r.extend(body);
        let at = d.len();
        index.extend_from_slice(&(i as u64).to_le_bytes());
        let padded = r.len().next_multiple_of(16);
        le(
            &mut index,
            &[
                at as u32,
                r.len() as u32,
                padded as u32,
                r.len() as u32,
                0,
                0,
            ],
        );
        d.extend(r);
        d.resize(at + padded, 0);
    }
    let at = d.len() as u64;
    d[8..16].copy_from_slice(&(s.len() as u64).to_le_bytes());
    d[16..24].copy_from_slice(&at.to_le_bytes());
    d.extend(index);
    d
}

/// CryEngine's LZSS, matches found by a table of the last place of three bytes
fn lzss(raw: &[u8]) -> Vec<u8> {
    let (mut out, mut last) = (Vec::new(), vec![usize::MAX; 1 << 16]);
    let (mut p, mut flag, mut bit) = (0usize, 0usize, 8);
    while p < raw.len() {
        if bit == 8 {
            flag = out.len();
            out.push(0u8);
            bit = 0;
        }
        let mut n = 0;
        let mut back = 0;
        if p + 3 <= raw.len() {
            let h = (raw[p] as usize * 31 + raw[p + 1] as usize * 257 + raw[p + 2] as usize * 4099)
                & 0xffff;
            let was = std::mem::replace(&mut last[h], p);
            if was != usize::MAX && p - was <= 4000 {
                back = p - was;
                n = (0..18.min(raw.len() - p))
                    .take_while(|&k| raw[was + k] == raw[p + k])
                    .count();
            }
        }
        if n >= 3 {
            let place = (p + 4078 + 8192 - back) & 4095;
            out.push(place as u8);
            out.push(((place >> 4) & 0xf0) as u8 | (n - 3) as u8);
            p += n;
        } else {
            out[flag] |= 1 << bit;
            out.push(raw[p]);
            p += 1;
        }
        bit += 1;
    }
    out
}

fn make_cpck(s: &[Shader]) -> Vec<u8> {
    let (mut d, mut dir) = (b"CPCK\x0a\0\0\0".to_vec(), Vec::new());
    d.resize(16, 0);
    for (i, s) in s.iter().enumerate() {
        let raw = [s.code.as_slice(), &s.ctl].concat();
        let at = d.len() as u32;
        le(&mut d, &[raw.len() as u32]);
        d.extend(lzss(&raw));
        let n = d.len() as u32 - at;
        le(&mut dir, &[i as u32, n | 1 << 31, at]);
    }
    let head = [
        (s.len() as u32).to_le_bytes(),
        (d.len() as u32).to_le_bytes(),
    ]
    .concat();
    d[8..16].copy_from_slice(&head);
    d.extend(dir);
    d
}

const NATIVE: &str = "cpck (native LZSS)";

fn main() {
    let n = std::env::args()
        .nth(1)
        .and_then(|a| a.parse().ok())
        .unwrap_or(5000);
    let s = shaders(n);
    let raw: usize = s.iter().map(|s| s.ctl.len() + s.code.len()).sum();
    println!("{n} shaders, {} KB", raw >> 10);
    type Built = fn(&[u8]) -> Vec<Shader>;
    let cases: [(&str, Vec<u8>, Built); 4] = [
        ("bpak", make_bpak(&s), |d| {
            bpak::bpak_shaders(&MemSource(d), "/x").unwrap()
        }),
        ("pak2", make_pak2(&s), |d| {
            pak2::pak2_shaders(d, "/x").unwrap()
        }),
        ("cpck", make_cpck(&s), |d| {
            cpck::cpck_shaders(d, "/x").unwrap()
        }),
        // the same reader with the app's own LZSS in place of its own
        (NATIVE, make_cpck(&s), |d| {
            cpck::cpck_shaders(d, "/x").unwrap()
        }),
    ];
    if let Some(dir) = std::env::args().nth(2) {
        for (name, d, _) in cases {
            std::fs::write(Path::new(&dir).join(format!("big.{name}")), d).unwrap();
        }
        return;
    }
    for (name, d, built) in cases {
        let file = name.split(' ').next().unwrap();
        let p = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("tests/readers/{file}.ibr"));
        let mut text = std::fs::read_to_string(p).unwrap();
        if name == NATIVE {
            text = text.replace("lzss(d[4..], ", "unpack(\"lzss\", d[4..], ");
        }
        let r = Reader::parse(&text).unwrap();
        let (mut a, mut b) = (f64::MAX, f64::MAX);
        for _ in 0..7 {
            let t = Instant::now();
            let x = built(&d);
            a = a.min(t.elapsed().as_secs_f64());
            let t = Instant::now();
            let y = try_file(&r, "x", &MemSource(&d), &[], &|_| {})
                .unwrap()
                .unwrap();
            b = b.min(t.elapsed().as_secs_f64());
            assert_eq!((x.len(), y.len()), (n, n), "{name}");
            assert!(
                x.iter()
                    .zip(&y)
                    .all(|(x, y)| x.ctl == y.ctl && x.code == y.code)
            );
        }
        println!(
            "{name}: {} KB, built-in {:.1} ms, reader {:.1} ms: {:.2} times",
            d.len() >> 10,
            a * 1e3,
            b * 1e3,
            b / a
        );
    }
}
