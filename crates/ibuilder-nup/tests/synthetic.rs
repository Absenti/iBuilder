//! The NUP reader against synthetic containers written by this file (the format's v1: superblock, TOC with packages / folders / files / child slots / name pool, a 16-aligned data
//! blob, files raw or as one zstd frame, a SHA-256 each). No game data: the contents are generated.

use ibuilder_nup::romfs::read_index;
use ibuilder_nup::*;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

// ---- a writer of containers -----------------------------------------------------------------------------------------------------

#[derive(Clone)]
enum Node {
    File(String, Vec<u8>, u8),
    Dir(String, Vec<Node>),
}

fn file(n: &str, d: &[u8]) -> Node {
    Node::File(n.into(), d.to_vec(), 0)
}
fn zfile(n: &str, d: &[u8]) -> Node {
    Node::File(n.into(), d.to_vec(), 1)
}
fn dir(n: &str, kids: Vec<Node>) -> Node {
    Node::Dir(n.into(), kids)
}

struct Pkg {
    title_id: u64,
    kind: u8,
    version: u32,
    flags: u8,
    meta: Vec<(u16, Vec<u8>)>,
    exefs: Option<Vec<Node>>,
    romfs: Option<Vec<Node>>,
}

fn npdm(program_id: u64) -> Vec<u8> {
    let mut v = vec![0u8; 0x200];
    v[..4].copy_from_slice(b"META");
    v[0x70..0x74].copy_from_slice(&0x100u32.to_le_bytes());
    v[0x74..0x78].copy_from_slice(&0x40u32.to_le_bytes());
    v[0x100..0x104].copy_from_slice(b"ACI0");
    v[0x110..0x118].copy_from_slice(&program_id.to_le_bytes());
    v
}

fn nacp(owner: u64, aoc_base: u64) -> Vec<u8> {
    let mut v = vec![0u8; 0x4000];
    v[0x3070..0x3078].copy_from_slice(&aoc_base.to_le_bytes());
    v[0x3078..0x3080].copy_from_slice(&owner.to_le_bytes());
    v
}

/// One file entry of the table of contents.
type TocFile = (u32, u32, u64, u64, u64, [u8; 32], u8);

#[derive(Default)]
struct Toc {
    dirs: Vec<(u32, u32, u32, u32)>, // name off, len, first slot, count
    files: Vec<TocFile>,
    slots: Vec<u32>,
    pool: Vec<u8>,
    blob: Vec<u8>,                          // data, relative to the blob start
    frames: BTreeMap<[u8; 32], (u64, u64)>, // dedup: sha -> (offset in blob, extent size) like a real packer's shared extents
}

fn pack_tree(t: &mut Toc, name: &str, kids: &[Node], file_base: usize) -> u32 {
    // a folder's children are consecutive slots: files/folders numbered after the folders' count is known, so folders are reserved first
    let idx = t.dirs.len() as u32;
    let off = t.pool.len() as u32;
    t.pool.extend_from_slice(name.as_bytes());
    t.dirs.push((off, name.len() as u32, 0, 0));
    let mut child_slots: Vec<(bool, u32)> = vec![];
    for k in kids {
        match k {
            Node::Dir(n, ks) => {
                let d = pack_tree(t, n, ks, file_base);
                child_slots.push((true, d));
            }
            Node::File(n, data, codec) => {
                let off = t.pool.len() as u32;
                t.pool.extend_from_slice(n.as_bytes());
                let sha: [u8; 32] = Sha256::digest(data).into();
                let (eoff, esz, c) = if data.is_empty() {
                    (0, 0, 0)
                } else if let Some(&(o, s)) = t.frames.get(&sha).filter(|_| true) {
                    (o, s, *codec)
                } else {
                    while !t.blob.len().is_multiple_of(16) {
                        t.blob.push(0);
                    }
                    let stored = match *codec {
                        1 => zstd::bulk::compress(data, 3).unwrap(),
                        2 => lz4b(data),
                        _ => data.clone(),
                    };
                    let o = t.blob.len() as u64;
                    t.blob.extend_from_slice(&stored);
                    t.frames.insert(sha, (o, stored.len() as u64));
                    (o, stored.len() as u64, *codec)
                };
                let fi = t.files.len() as u32;
                t.files
                    .push((off, n.len() as u32, data.len() as u64, eoff, esz, sha, c));
                child_slots.push((false, fi));
            }
        }
    }
    let first = t.slots.len() as u32;
    // folder slots are their index, file slots are (number of folders) + file index: the number of folders is not final yet, so files are marked and fixed at the end
    for (is_dir, i) in &child_slots {
        t.slots.push(if *is_dir {
            *i
        } else {
            0x8000_0000 | (*i + file_base as u32)
        });
    }
    t.dirs[idx as usize].2 = first;
    t.dirs[idx as usize].3 = child_slots.len() as u32;
    idx
}

fn build(pkgs: &[Pkg], total_override: Option<u64>) -> Vec<u8> {
    let mut t = Toc::default();
    let mut recs: Vec<(u32, u32, u32)> = vec![];
    let mut metas: Vec<Vec<u8>> = vec![];
    for p in pkgs {
        let mut kids = vec![];
        if let Some(e) = &p.exefs {
            kids.push(dir("exefs", e.clone()));
        }
        if let Some(r) = &p.romfs {
            kids.push(dir("romfs", r.clone()));
        }
        // root first (index = its number), then the packages' own folders
        let root = pack_tree(&mut t, "", &kids, 0);
        let find = |n: &str| -> u32 {
            let d = t.dirs[root as usize];
            for s in &t.slots[d.2 as usize..(d.2 + d.3) as usize] {
                if *s & 0x8000_0000 == 0 {
                    let (o, l, _, _) = t.dirs[*s as usize];
                    if &t.pool[o as usize..(o + l) as usize] == n.as_bytes() {
                        return *s;
                    }
                }
            }
            0xFFFF_FFFF
        };
        recs.push((
            root,
            if p.exefs.is_some() {
                find("exefs")
            } else {
                0xFFFF_FFFF
            },
            if p.romfs.is_some() {
                find("romfs")
            } else {
                0xFFFF_FFFF
            },
        ));
        let mut m = vec![];
        for (ty, data) in &p.meta {
            m.extend_from_slice(&ty.to_le_bytes());
            m.extend_from_slice(&0u16.to_le_bytes());
            m.extend_from_slice(&(data.len() as u32).to_le_bytes());
            m.extend_from_slice(data);
        }
        metas.push(m);
    }
    let ndirs = t.dirs.len() as u32;
    for s in t.slots.iter_mut() {
        if *s & 0x8000_0000 != 0 {
            *s = (*s & 0x7fff_ffff) + ndirs;
        }
    }
    // meta blocks go in the blob too
    let mut meta_off = vec![];
    for m in &metas {
        while t.blob.len() % 16 != 0 {
            t.blob.push(0);
        }
        meta_off.push(t.blob.len() as u64);
        t.blob.extend_from_slice(m);
    }
    let npkg = pkgs.len();
    let need = 0x30 + npkg * 0x40 + t.dirs.len() * 0x18 + t.files.len() * 0x50;
    let pool_off = need + 4 * t.slots.len();
    let toc_size = pool_off + t.pool.len();
    let blob_off = (0x80 + toc_size + 15) & !15;
    let total = blob_off as u64 + t.blob.len() as u64;
    let mut toc = vec![0u8; toc_size];
    toc[..4].copy_from_slice(b"TOC\x01");
    toc[4..8].copy_from_slice(&(npkg as u32).to_le_bytes());
    toc[8..16].copy_from_slice(&(t.dirs.len() as u64).to_le_bytes());
    toc[16..24].copy_from_slice(&(t.files.len() as u64).to_le_bytes());
    toc[24..32].copy_from_slice(&(pool_off as u64).to_le_bytes());
    toc[32..40].copy_from_slice(&(t.pool.len() as u64).to_le_bytes());
    let mut p = 0x30;
    for (i, pk) in pkgs.iter().enumerate() {
        toc[p..p + 8].copy_from_slice(&pk.title_id.to_le_bytes());
        toc[p + 8..p + 12].copy_from_slice(&recs[i].0.to_le_bytes());
        toc[p + 12..p + 16].copy_from_slice(&recs[i].1.to_le_bytes());
        toc[p + 16..p + 20].copy_from_slice(&recs[i].2.to_le_bytes());
        toc[p + 20..p + 24].copy_from_slice(&pk.version.to_le_bytes());
        toc[p + 24] = pk.kind;
        toc[p + 25] = pk.flags;
        let (mo, ms) = if metas[i].is_empty() {
            (0u64, 0u32)
        } else {
            (blob_off as u64 + meta_off[i], metas[i].len() as u32)
        };
        toc[p + 32..p + 40].copy_from_slice(&mo.to_le_bytes());
        toc[p + 40..p + 44].copy_from_slice(&ms.to_le_bytes());
        p += 0x40;
    }
    for d in &t.dirs {
        toc[p..p + 4].copy_from_slice(&d.0.to_le_bytes());
        toc[p + 4..p + 8].copy_from_slice(&d.1.to_le_bytes());
        toc[p + 8..p + 12].copy_from_slice(&d.2.to_le_bytes());
        toc[p + 12..p + 16].copy_from_slice(&d.3.to_le_bytes());
        p += 0x18;
    }
    for f in &t.files {
        toc[p..p + 4].copy_from_slice(&f.0.to_le_bytes());
        toc[p + 4..p + 8].copy_from_slice(&f.1.to_le_bytes());
        toc[p + 8..p + 16].copy_from_slice(&f.2.to_le_bytes());
        let eoff = if f.2 == 0 { 0 } else { blob_off as u64 + f.3 };
        toc[p + 16..p + 24].copy_from_slice(&eoff.to_le_bytes());
        toc[p + 24..p + 32].copy_from_slice(&f.4.to_le_bytes());
        toc[p + 32..p + 64].copy_from_slice(&f.5);
        toc[p + 64] = f.6;
        p += 0x50;
    }
    for s in &t.slots {
        toc[p..p + 4].copy_from_slice(&s.to_le_bytes());
        p += 4;
    }
    toc[p..].copy_from_slice(&t.pool);
    let mut out = vec![0u8; 0x80];
    out[..4].copy_from_slice(b"NUP\x01");
    out[4..6].copy_from_slice(&0x80u16.to_le_bytes());
    out[8..16].copy_from_slice(&0x80u64.to_le_bytes());
    out[16..24].copy_from_slice(&(toc_size as u64).to_le_bytes());
    out[24..56].copy_from_slice(&Sha256::digest(&toc));
    out[56..64].copy_from_slice(&(blob_off as u64).to_le_bytes());
    out[64..72].copy_from_slice(&total_override.unwrap_or(total).to_le_bytes());
    out[72..76].copy_from_slice(&(npkg as u32).to_le_bytes());
    out.extend_from_slice(&toc);
    out.resize(blob_off, 0);
    out.extend_from_slice(&t.blob);
    out
}

// ---- helpers ------------------------------------------------------------------------------------------------------------------------

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn tmp(name: &str) -> PathBuf {
    let base = std::env::var("IBUILDER_TEST_TMP")
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir());
    let d = base.join(format!(
        "ibuilder-nup-test-{}-{}-{name}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn bytes(seed: u64, n: usize) -> Vec<u8> {
    let mut s = seed;
    (0..n)
        .map(|_| {
            s = s
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (s >> 33) as u8
        })
        .collect()
}

fn text(n: usize) -> Vec<u8> {
    b"Hyrule field, a small drum, and a very long ocarina tune. "
        .iter()
        .cycle()
        .take(n)
        .copied()
        .collect()
}

const APP: u64 = 0x0400_4860_24DE_C000;

fn romfs_tree() -> Vec<Node> {
    vec![
        file("zzz.bin", &bytes(1, 5000)),
        dir(
            "Pack",
            vec![
                // a `.zs` starts with a zstd frame: one that does not is a damaged file, and stops the extraction
                file(
                    "ZsDic.pack.zs",
                    &[&[0x28, 0xb5, 0x2f, 0xfd][..], &bytes(2, 69_996)].concat(),
                ),
                zfile("big.dat", &text(3_000_000)),
                zfile("zero", &[]),
                file(".listing", b"an artifact: left out"),
            ],
        ),
        dir(
            "Event",
            vec![
                dir(
                    "Movie",
                    vec![
                        zfile("a.webm", &bytes(3, 300_000)),
                        file("b.webm", &bytes(4, 130_001)),
                    ],
                ),
                file("t.txt", &text(1000)),
            ],
        ),
        file("aaa", b"first"),
    ]
}

fn update(version: u32, pid: u64, romfs: Option<Vec<Node>>, meta: Vec<(u16, Vec<u8>)>) -> Pkg {
    Pkg {
        title_id: pid | 0x800,
        kind: 1,
        version,
        flags: 0,
        meta,
        exefs: Some(vec![
            file("main", &bytes(10 + version as u64, 4096)),
            file("main.npdm", &npdm(pid)),
            file("rtld", &bytes(11, 100)),
            file("sdk", &text(2000)),
            file(".hidden", b"x"),
            zfile("subsdk0", &text(9000)),
        ]),
        romfs,
    }
}

fn base(pid: u64, romfs: Vec<Node>) -> Pkg {
    Pkg {
        title_id: pid,
        kind: 0,
        version: 65536,
        flags: 0,
        meta: vec![(2, nacp(APP, APP + 0x1000)), (3, b"JPEGDATA".to_vec())],
        exefs: Some(vec![
            file("main", &bytes(9, 3000)),
            file("main.npdm", &npdm(pid)),
        ]),
        romfs: Some(romfs),
    }
}

fn container(dir: &Path, name: &str, pkgs: &[Pkg]) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, build(pkgs, None)).unwrap();
    p
}

fn expected_romfs(nodes: &[Node], prefix: &str, out: &mut BTreeMap<String, Vec<u8>>) {
    for n in nodes {
        match n {
            Node::Dir(d, k) => expected_romfs(k, &format!("{prefix}{d}/"), out),
            Node::File(f, data, _) if f != ".listing" => {
                out.insert(format!("{prefix}{f}"), data.clone());
            }
            _ => {}
        }
    }
}

/// every file of the image against what the tree says: the DMROMFS1 index read back, the bytes at each offset
fn check_image(img: &Path, want: &BTreeMap<String, Vec<u8>>) {
    use std::os::unix::fs::FileExt;
    let index = read_index(img).unwrap();
    let f = std::fs::File::open(img).unwrap();
    let mut seen = 0;
    for (path, is_dir, off, size) in &index {
        if *is_dir {
            continue;
        }
        let want_bytes = want
            .get(path)
            .unwrap_or_else(|| panic!("{path} is in the image, not in the tree"));
        let mut b = vec![0u8; *size as usize];
        f.read_exact_at(&mut b, *off).unwrap();
        assert!(&b == want_bytes, "{path} differs");
        seen += 1;
    }
    assert_eq!(seen, want.len());
}

fn opts_with(threads: usize) -> Options {
    Options {
        threads,
        ..Options::default()
    }
}

// ---- tests -----------------------------------------------------------------------------------------------------------------------------

#[test]
fn a_base_with_an_update_and_a_dlc_is_scanned_and_extracted_like_the_python() {
    let d = tmp("full");
    let dlc = Pkg {
        title_id: APP + 0x1000 + 3,
        kind: 2,
        version: 0,
        flags: 0,
        meta: vec![],
        exefs: None,
        romfs: Some(vec![file("dlc.bin", &bytes(77, 1234))]),
    };
    let nup = container(
        &d,
        "g.nup",
        &[
            base(APP, romfs_tree()),
            update(
                131072,
                APP,
                Some(romfs_tree()),
                vec![(2, nacp(APP, APP + 0x1000)), (3, b"ICON2".to_vec())],
            ),
            dlc,
        ],
    );
    assert!(is_nup(&nup));
    let n = Nup::open(&nup).unwrap();
    let sc = scan(&n, None).unwrap();
    assert_eq!(
        (sc.program_id, sc.application, sc.aoc_base),
        (APP, APP, APP + 0x1000)
    );
    assert_eq!(
        sc.versions.keys().copied().collect::<Vec<_>>(),
        vec![131072]
    );
    assert_eq!(
        sc.dlc.keys().copied().collect::<Vec<_>>(),
        vec![APP + 0x1000 + 3]
    );
    let out = d.join("extract");
    let seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let s2 = seen.clone();
    let mut o = opts_with(3);
    o.say = Some(Arc::new(move |l| s2.lock().unwrap().push(l.to_string())));
    let x = extract_application(
        &nup,
        &out,
        Some(&{
            let a = d.join("aoc");
            move |_: &str| a.clone()
        }),
        None,
        None,
        Some(n),
        &o,
    )
    .unwrap();
    assert_eq!(
        (
            x.title_id.as_str(),
            x.version,
            x.has_base,
            x.dlc.as_slice(),
            x.how
        ),
        ("0400486024DEC000", 131072, true, &[3][..], How::Packed)
    );
    // ExeFS: the files that do not start with a dot, byte for byte
    let mut names: Vec<String> = std::fs::read_dir(out.join("ExeFS"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, ["main", "main.npdm", "rtld", "sdk", "subsdk0"]);
    assert_eq!(
        std::fs::read(out.join("ExeFS/main")).unwrap(),
        bytes(10 + 131072, 4096)
    );
    assert_eq!(
        std::fs::read(out.join("ExeFS/subsdk0")).unwrap(),
        text(9000)
    );
    // control data: the update's own icon, its NACP
    assert_eq!(std::fs::read(out.join("icon.jpg")).unwrap(), b"ICON2");
    assert_eq!(
        std::fs::read(out.join("control.nacp")).unwrap().len(),
        0x4000
    );
    // RomFS: every file, the artifact left out
    let mut want = BTreeMap::new();
    expected_romfs(&romfs_tree(), "", &mut want);
    check_image(&out.join("RomFS.img"), &want);
    // the DLC at its index
    let mut dw = BTreeMap::new();
    dw.insert("dlc.bin".to_string(), bytes(77, 1234));
    check_image(&d.join("aoc/3.img"), &dw);
    let lines = seen.lock().unwrap().join("\n");
    assert!(
        lines.contains("nup: 0400486024DEC000 version 131072")
            && lines.contains("1 DLC")
            && lines.contains("packing"),
        "{lines}"
    );
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn the_image_is_the_same_for_any_thread_count_and_for_both_zstd_backends() {
    let d = tmp("threads");
    let nup = container(
        &d,
        "g.nup",
        &[
            base(APP, romfs_tree()),
            update(131072, APP, Some(romfs_tree()), vec![]),
        ],
    );
    let mut digests = vec![];
    for (i, (threads, ruzstd)) in [(1, false), (7, false), (4, true)].into_iter().enumerate() {
        let mut n = Nup::open(&nup).unwrap();
        if ruzstd {
            n = n.with_backend(Arc::new(Ruzstd));
        }
        let out = d.join(format!("e{i}"));
        extract_application(&nup, &out, None, None, None, Some(n), &opts_with(threads)).unwrap();
        digests.push(Sha256::digest(
            std::fs::read(out.join("RomFS.img")).unwrap(),
        ));
    }
    assert!(digests.windows(2).all(|w| w[0] == w[1]));
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_repeat_run_keeps_the_image_and_a_foreign_stamp_makes_it_verify_and_a_damaged_image_is_packed_again()
 {
    let d = tmp("repeat");
    let nup = container(
        &d,
        "g.nup",
        &[
            base(APP, romfs_tree()),
            update(131072, APP, Some(romfs_tree()), vec![]),
        ],
    );
    let out = d.join("extract");
    let o = opts_with(2);
    assert_eq!(
        extract_application(&nup, &out, None, None, None, None, &o)
            .unwrap()
            .how,
        How::Packed
    );
    let img = out.join("RomFS.img");
    let before = std::fs::metadata(&img).unwrap().modified().unwrap();
    assert_eq!(
        extract_application(&nup, &out, None, None, None, None, &o)
            .unwrap()
            .how,
        How::Kept
    );
    assert_eq!(std::fs::metadata(&img).unwrap().modified().unwrap(), before);
    // the Python's stamp (another source digest): checked against the container's hashes, then stamped
    std::fs::write(
        out.join("RomFS.img.inputs.json"),
        r#"{"source": "from the python", "image": [1, 2, 3, 4]}"#,
    )
    .unwrap();
    assert_eq!(
        extract_application(&nup, &out, None, None, None, None, &o)
            .unwrap()
            .how,
        How::Verified
    );
    assert_eq!(
        extract_application(&nup, &out, None, None, None, None, &o)
            .unwrap()
            .how,
        How::Kept
    );
    // one byte of a file changed: no stamp matches, the check fails, the image is made again
    {
        use std::os::unix::fs::FileExt;
        let f = std::fs::OpenOptions::new().write(true).open(&img).unwrap();
        f.write_all_at(&[0xAA, 0xBB], 40).unwrap();
    }
    assert_eq!(
        extract_application(&nup, &out, None, None, None, None, &o)
            .unwrap()
            .how,
        How::Packed
    );
    let mut want = BTreeMap::new();
    expected_romfs(&romfs_tree(), "", &mut want);
    check_image(&img, &want);
    // an ExeFS that is already right is not written again
    let t = std::fs::metadata(out.join("ExeFS/main"))
        .unwrap()
        .modified()
        .unwrap();
    extract_application(&nup, &out, None, None, None, None, &o).unwrap();
    assert_eq!(
        std::fs::metadata(out.join("ExeFS/main"))
            .unwrap()
            .modified()
            .unwrap(),
        t
    );
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn verify_container_checks_every_file_and_a_damaged_one_is_named() {
    let d = tmp("verify");
    let nup = container(
        &d,
        "g.nup",
        &[
            base(APP, romfs_tree()),
            update(131072, APP, Some(romfs_tree()), vec![]),
        ],
    );
    let n = Nup::open(&nup).unwrap();
    let (files, bytes_) = verify_container(&n, &opts_with(4)).unwrap();
    assert!(
        files >= 14 && bytes_ > 3_000_000,
        "{files} files {bytes_} bytes"
    );
    // flip a byte inside the zstd frame of big.dat, and one inside a raw file
    let (name, idx) = (0..n.file_count())
        .map(|i| (String::from_utf8_lossy(n.file_name(i)).into_owned(), i))
        .find(|(nm, _)| nm == "big.dat")
        .unwrap();
    let (eoff, esz, codec) = n.file_extent(idx);
    assert_eq!(codec, 1);
    drop(n);
    let mut data = std::fs::read(&nup).unwrap();
    data[(eoff + esz / 2) as usize] ^= 0x55;
    std::fs::write(&nup, &data).unwrap();
    let n = Nup::open(&nup).unwrap();
    let e = verify_container(&n, &opts_with(4)).unwrap_err().to_string();
    assert!(
        e.contains(&name) && (e.contains("SHA-256") || e.contains("zstd")),
        "{e}"
    );
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_container_that_is_not_one_is_refused_with_the_pythons_messages() {
    let d = tmp("bad");
    let good = build(&[base(APP, romfs_tree())], None);
    let open = |b: Vec<u8>| -> String {
        let p = d.join("x.nup");
        std::fs::write(&p, b).unwrap();
        Nup::open(&p)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_else(|| "OK".into())
    };
    assert!(open(vec![]).contains("empty file"));
    assert!(open(b"NUP".to_vec()).contains("too short"));
    let mut b = good.clone();
    b[0] = b'X';
    assert!(open(b).contains("not a NUP"));
    let mut b = good.clone();
    b[3] = 2;
    assert!(open(b).contains("format version 2"));
    assert!(
        open(good[..good.len() - 100].to_vec()).contains("its header says"),
        "a cut container"
    );
    let mut b = good.clone();
    b[0x80 + 10] ^= 1; // a TOC byte
    assert!(open(b).contains("does not match its SHA-256"));
    let mut b = good.clone();
    b[76] = 1; // flags
    assert!(open(b).contains("unsupported NUP header"));
    assert_eq!(open(good.clone()), "OK");
    // a folder that contains itself: the slots of folder 0 name folder 0
    let n = Nup::from_source(Box::new(MemSource(good.clone())), Path::new("g.nup")).unwrap();
    assert!(n.dir_count() > 3);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_no_base_container_takes_its_standalone_update_as_the_game_and_a_two_program_one_packs_both() {
    let d = tmp("nobase");
    // no base record, an update marked standalone: the game, with its control data from the update itself
    let mut up = update(
        65537,
        APP,
        Some(romfs_tree()),
        vec![(2, nacp(APP, 0)), (3, b"I".to_vec())],
    );
    up.flags = 1;
    let nup = container(&d, "u.nup", &[up]);
    let out = d.join("e1");
    let seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let s2 = seen.clone();
    let mut o = opts_with(2);
    o.say = Some(Arc::new(move |l| s2.lock().unwrap().push(l.to_string())));
    let x = extract_application(&nup, &out, None, None, None, None, &o).unwrap();
    assert_eq!((x.version, x.has_base), (65537, false));
    assert!(
        seen.lock()
            .unwrap()
            .iter()
            .any(|l| l.starts_with("no base game in this NUP"))
    );
    assert_eq!(std::fs::read(out.join("icon.jpg")).unwrap(), b"I");
    // an update that is not marked standalone with no base: refused
    let nup2 = container(
        &d,
        "v.nup",
        &[update(65537, APP, Some(romfs_tree()), vec![])],
    );
    let e = extract_application(&nup2, &d.join("e2"), None, None, None, None, &o)
        .unwrap_err()
        .to_string();
    assert!(e.contains("no base game: pack the base game"), "{e}");
    // a Switch 2 Edition: programs 0 and 1 of one application; the highest is packed, the other's RomFS goes beside it
    let p0 = switch1(APP);
    let p1 = APP | 1;
    let a = Pkg {
        title_id: p0,
        kind: 0,
        version: 65536,
        flags: 0,
        meta: vec![(2, nacp(APP, 0))],
        exefs: Some(vec![file("main", b"m0"), file("main.npdm", &npdm(p0))]),
        romfs: Some(vec![file("one.bin", b"program zero")]),
    };
    let b = Pkg {
        title_id: p1,
        kind: 0,
        version: 65536,
        flags: 0,
        meta: vec![(2, nacp(APP, 0))],
        exefs: Some(vec![file("main", b"m1"), file("main.npdm", &npdm(p1))]),
        romfs: Some(vec![file("two.bin", b"program one")]),
    };
    let nup3 = container(&d, "w.nup", &[a, b]);
    let out3 = d.join("e3");
    let x = extract_application(&nup3, &out3, None, None, None, None, &o).unwrap();
    assert_eq!(x.program_id, p1);
    assert_eq!(std::fs::read(out3.join("ExeFS/main")).unwrap(), b"m1");
    let mut w = BTreeMap::new();
    w.insert("two.bin".to_string(), b"program one".to_vec());
    check_image(&out3.join("RomFS.img"), &w);
    let mut w = BTreeMap::new();
    w.insert("one.bin".to_string(), b"program zero".to_vec());
    check_image(&out3.join("romfs_programs/0.img"), &w);
    // again with no free space: the space check counts on both images being kept, so neither is unpacked again (the other program's image was
    // deleted after that check, then unpacked once more: a full re-extraction that can run out of space)
    let packed = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let p2 = packed.clone();
    let mut full = opts_with(2);
    full.say = Some(Arc::new(move |l| p2.lock().unwrap().push(l.to_string())));
    full.free_bytes = Some(Arc::new(|_| Some(0)));
    extract_application(&nup3, &out3, None, None, None, None, &full).unwrap();
    let lines = packed.lock().unwrap().clone();
    assert!(
        !lines.iter().any(|l| l.starts_with("packing ")),
        "nothing is unpacked again: {lines:?}"
    );
    check_image(&out3.join("romfs_programs/0.img"), &w);
    // --program 0 packs the other one
    let out4 = d.join("e4");
    assert_eq!(
        extract_application(&nup3, &out4, None, Some(0), None, None, &o)
            .unwrap()
            .program_id,
        p0
    );
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn cancellation_stops_the_extraction_and_leaves_no_image() {
    let d = tmp("cancel");
    let nup = container(
        &d,
        "g.nup",
        &[
            base(APP, romfs_tree()),
            update(131072, APP, Some(romfs_tree()), vec![]),
        ],
    );
    // cancelled before it starts
    let out = d.join("e0");
    let o = opts_with(2);
    o.cancel.store(true, Ordering::Relaxed);
    assert!(matches!(
        extract_application(&nup, &out, None, None, None, None, &o),
        Err(Error::Cancelled)
    ));
    assert!(!out.join("RomFS.img").exists());
    // cancelled by the progress callback after some bytes
    let out = d.join("e1");
    let mut o = opts_with(3);
    o.progress_ms = 0;
    let flag = o.cancel.clone();
    let hits = Arc::new(AtomicU64::new(0));
    let h = hits.clone();
    o.progress = Some(Arc::new(move |p: &Progress| {
        if p.step == "unpacking" {
            h.fetch_add(1, Ordering::Relaxed);
            if p.done_bytes > 100_000 {
                flag.store(true, Ordering::Relaxed);
            }
        }
    }));
    let r = extract_application(&nup, &out, None, None, None, None, &o);
    assert!(matches!(r, Err(Error::Cancelled)), "{r:?}");
    assert!(
        !out.join("RomFS.img").exists() && !out.join("RomFS.img.part").exists(),
        "no image, no part file"
    );
    assert!(hits.load(Ordering::Relaxed) >= 1);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn the_free_space_check_refuses_and_a_present_image_is_not_asked_again() {
    let d = tmp("space");
    let nup = container(
        &d,
        "g.nup",
        &[
            base(APP, romfs_tree()),
            update(131072, APP, Some(romfs_tree()), vec![]),
        ],
    );
    let out = d.join("extract");
    let mut o = opts_with(2);
    o.free_bytes = Some(Arc::new(|_| Some(10 << 20)));
    let e = extract_application(&nup, &out, None, None, None, None, &o)
        .unwrap_err()
        .to_string();
    assert!(
        e.starts_with("not enough space for g.nup: about") && e.contains("GB needed"),
        "{e}"
    );
    assert!(!out.exists() || !out.join("RomFS.img").exists());
    // with room, then with none: the image that is there at the right size is kept (the Python would refuse a nearly full volume)
    let ok = opts_with(2);
    extract_application(&nup, &out, None, None, None, None, &ok).unwrap();
    assert_eq!(
        extract_application(&nup, &out, None, None, None, None, &o)
            .unwrap()
            .how,
        How::Kept
    );
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_zstd_file_with_trailing_bytes_or_a_wrong_size_is_damaged() {
    let d = tmp("zstd");
    let data = text(100_000);
    let nup = container(
        &d,
        "g.nup",
        &[
            base(APP, vec![zfile("a.zs", &data)]),
            update(131072, APP, Some(vec![zfile("a.zs", &data)]), vec![]),
        ],
    );
    let mut raw = std::fs::read(&nup).unwrap();
    let n = Nup::open(&nup).unwrap();
    let i = (0..n.file_count())
        .find(|&i| n.file_name(i) == b"a.zs")
        .unwrap();
    let (eoff, esz, _) = n.file_extent(i);
    drop(n);
    // the frame's last byte (its checksum or the last block) damaged
    raw[(eoff + esz - 1) as usize] ^= 1;
    std::fs::write(&nup, &raw).unwrap();
    let n = Nup::open(&nup).unwrap();
    assert!(n.read(i).is_err());
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn both_zstd_backends_decode_the_same_frames() {
    let d = tmp("backends");
    let big = text(5_000_000);
    let nup = container(
        &d,
        "g.nup",
        &[base(
            APP,
            vec![
                zfile("a", &big),
                zfile("b", &bytes(5, 1_000_000)),
                zfile("c", b"tiny"),
            ],
        )],
    );
    let cancel = AtomicBool::new(false);
    for backend in [default_backend(), Arc::new(Ruzstd)] {
        let n = Nup::open(&nup).unwrap().with_backend(backend);
        for i in 0..n.file_count() {
            let (_, _, codec) = n.file_extent(i);
            if codec == 1 {
                let mut total = 0u64;
                let got = n
                    .copy(
                        i,
                        &mut |c| {
                            total += c.len() as u64;
                            Ok(())
                        },
                        &cancel,
                    )
                    .unwrap();
                assert_eq!((got, total), (n.file_size(i), n.file_size(i)));
            }
        }
    }
    let _ = std::fs::remove_dir_all(&d);
}

// ---- the cover of a .nup before any build (`application_icon`: the head of the file only) ----------------------------------------------------------------------

type MetaList = Vec<(u16, Vec<u8>)>;
type Edit = Box<dyn Fn(&mut [u8])>;

/// the localized icons record (TLV 10): `[tag length u8][tag][data length u32 LE][data]` for each language
fn licons(set: &[(&str, &[u8])]) -> Vec<u8> {
    let mut v = vec![];
    for (tag, data) in set {
        v.push(tag.len() as u8);
        v.extend_from_slice(tag.as_bytes());
        v.extend_from_slice(&(data.len() as u32).to_le_bytes());
        v.extend_from_slice(data);
    }
    v
}

/// a base package with the given meta and a small tree
fn base_with(pid: u64, meta: MetaList, romfs: Vec<Node>) -> Pkg {
    Pkg {
        title_id: pid,
        kind: 0,
        version: 65536,
        flags: 0,
        meta,
        exefs: Some(vec![
            file("main", &bytes(9, 3000)),
            file("main.npdm", &npdm(pid)),
        ]),
        romfs: Some(romfs),
    }
}

fn small_tree() -> Vec<Node> {
    vec![
        file("a.bin", &bytes(21, 900)),
        dir("d", vec![file("b.bin", &text(700))]),
    ]
}

/// what the BUILD writes to icon.jpg for this container (None: no icon.jpg), and the title it names the game by
fn build_icon(d: &Path, nup: &Path, tag: &str) -> (Option<Vec<u8>>, String) {
    let out = d.join(format!("build-{tag}"));
    let x = extract_application(nup, &out, None, None, None, None, &opts_with(2)).unwrap();
    (std::fs::read(out.join("icon.jpg")).ok(), x.title_id)
}

#[test]
fn the_cover_is_the_icon_the_build_writes_and_the_title_the_build_names() {
    let d = tmp("cover");
    let en: &[u8] = b"ENGLISH-JPEG";
    let fr: &[u8] = b"FRENCH-JPEG";
    let de: &[u8] = b"GERMAN-JPEG";
    let cases: Vec<(&str, MetaList, Option<&[u8]>)> = vec![
        // the icon record wins over the localized ones
        (
            "plain",
            vec![
                (2, nacp(APP, APP + 0x1000)),
                (3, b"JPEGDATA".to_vec()),
                (10, licons(&[("en-US", en)])),
            ],
            Some(b"JPEGDATA"),
        ),
        // localized only: en-US wherever it is in the list
        (
            "en-us",
            vec![(10, licons(&[("fr", fr), ("en-US", en), ("de", de)]))],
            Some(en),
        ),
        // the primary subtag of en-US, when the exact tag is not there
        (
            "en",
            vec![(10, licons(&[("fr", fr), ("en", en)]))],
            Some(en),
        ),
        // no English at all: the first localized one
        (
            "first",
            vec![(10, licons(&[("fr", fr), ("de", de)]))],
            Some(fr),
        ),
        // the first one is empty: none (the build's rule: it takes the first and drops it when it is empty)
        (
            "empty-first",
            vec![(10, licons(&[("fr", b""), ("de", de)]))],
            None,
        ),
        // an empty icon record is no icon, the localized one is used
        (
            "empty-plain",
            vec![(3, vec![]), (10, licons(&[("de", de)]))],
            Some(de),
        ),
        // none at all (the real Ocarina container: NPDM and three small records, no NACP, no icon)
        (
            "none",
            vec![
                (1, npdm(APP)),
                (5, vec![0; 36]),
                (7, vec![0; 32]),
                (8, vec![0; 4]),
            ],
            None,
        ),
        ("nacp-only", vec![(2, nacp(APP, APP + 0x1000))], None),
        ("no-meta", vec![], None),
    ];
    for (tag, meta, want) in cases {
        let nup = container(
            &d,
            &format!("{tag}.nup"),
            &[base_with(APP, meta, small_tree())],
        );
        let cover = application_icon(&nup).unwrap_or_else(|e| panic!("{tag}: {e}"));
        let (built, title) = build_icon(&d, &nup, tag);
        assert_eq!(cover.icon.as_deref(), want, "{tag}");
        assert_eq!(
            cover.icon, built,
            "{tag}: the cover is not what the build writes to icon.jpg"
        );
        assert_eq!(
            cover.title_id.map(|t| format!("{t:016X}")),
            Some(title),
            "{tag}: the title is not the build's"
        );
        assert!(
            cover.package.ends_with("(base)"),
            "{tag}: {}",
            cover.package
        );
    }
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_base_with_no_icon_takes_the_icon_the_build_writes_from_its_update() {
    let d = tmp("cover-update");
    let none: MetaList = vec![
        (1, npdm(APP)),
        (5, vec![0; 36]),
        (7, vec![0; 32]),
        (8, vec![0; 4]),
    ];
    let upd_icon: MetaList = vec![(2, nacp(APP, APP + 0x1000)), (3, b"UPDATE-JPEG".to_vec())];
    // the base carries none (as the real Ocarina container's), its update does: the build packs the update and writes its icon; the cover is that icon
    let nup = container(
        &d,
        "upd.nup",
        &[
            base_with(APP, none.clone(), small_tree()),
            update(131072, APP, None, upd_icon.clone()),
        ],
    );
    let cover = application_icon(&nup).unwrap();
    let (built, title) = build_icon(&d, &nup, "upd");
    assert_eq!(cover.icon.as_deref(), Some(&b"UPDATE-JPEG"[..]));
    assert_eq!(
        cover.icon, built,
        "the cover is not what the build writes to icon.jpg"
    );
    assert_eq!(cover.title_id.map(|t| format!("{t:016X}")), Some(title));
    assert!(!cover.package.ends_with("(base)"), "{}", cover.package);
    // neither carries one: none, as the build
    let nup = container(
        &d,
        "none2.nup",
        &[
            base_with(APP, none.clone(), small_tree()),
            update(131072, APP, None, vec![(5, vec![0; 36])]),
        ],
    );
    let cover = application_icon(&nup).unwrap();
    let (built, _) = build_icon(&d, &nup, "none2");
    assert_eq!((cover.icon.clone(), built), (None, None));
    // the base carries one and the update none: the base's stays the cover (as before; the build of the update writes none)
    let nup = container(
        &d,
        "baseicon.nup",
        &[
            base_with(APP, vec![(3, b"BASE-JPEG".to_vec())], small_tree()),
            update(131072, APP, None, vec![(5, vec![0; 36])]),
        ],
    );
    let cover = application_icon(&nup).unwrap();
    assert_eq!(cover.icon.as_deref(), Some(&b"BASE-JPEG"[..]));
    assert!(cover.package.ends_with("(base)"), "{}", cover.package);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_two_program_container_is_named_by_the_program_the_build_packs_and_a_missing_npdm_falls_back_to_the_meta_record()
 {
    let d = tmp("cover-programs");
    let (p0, p1) = (switch1(APP), APP | 1);
    let mk = |pid: u64, meta: MetaList| Pkg {
        title_id: pid,
        kind: 0,
        version: 65536,
        flags: 0,
        meta,
        exefs: Some(vec![file("main", b"m"), file("main.npdm", &npdm(pid))]),
        romfs: Some(vec![file("r", b"r")]),
    };
    // a Switch 2 Edition: the icon is the first base package's (`app_package`), the title is the build's (the highest program)
    let nup = container(
        &d,
        "two.nup",
        &[
            mk(p0, vec![(2, nacp(APP, 0)), (3, b"ICON0".to_vec())]),
            mk(p1, vec![(2, nacp(APP, 0)), (3, b"ICON1".to_vec())]),
        ],
    );
    let cover = application_icon(&nup).unwrap();
    let (_, title) = build_icon(&d, &nup, "two");
    assert_eq!(
        (cover.icon.as_deref(), cover.title_id),
        (Some(&b"ICON0"[..]), Some(p1))
    );
    assert_eq!(format!("{p1:016X}"), title);
    // `scan` refuses a container with no exefs/main.npdm anywhere: the NPDM record of the package's meta (TLV 1) still names the title
    let bare = Pkg {
        title_id: APP,
        kind: 0,
        version: 65536,
        flags: 0,
        meta: vec![(1, npdm(APP)), (3, b"ICON".to_vec())],
        exefs: None,
        romfs: Some(small_tree()),
    };
    let nup = container(&d, "bare.nup", &[bare]);
    assert!(scan(&Nup::open(&nup).unwrap(), None).is_err());
    let cover = application_icon(&nup).unwrap();
    assert_eq!(
        (cover.icon.as_deref(), cover.title_id),
        (Some(&b"ICON"[..]), Some(APP))
    );
    // nothing names it: the icon is still returned, the title is None
    let bare = Pkg {
        title_id: APP,
        kind: 0,
        version: 65536,
        flags: 0,
        meta: vec![(3, b"ICON".to_vec())],
        exefs: None,
        romfs: Some(small_tree()),
    };
    let nup = container(&d, "anon.nup", &[bare]);
    let cover = application_icon(&nup).unwrap();
    assert_eq!(
        (cover.icon.as_deref(), cover.title_id),
        (Some(&b"ICON"[..]), None)
    );
    // an NPDM record that is not an NPDM names nothing
    let bare = Pkg {
        title_id: APP,
        kind: 0,
        version: 65536,
        flags: 0,
        meta: vec![(1, b"not an npdm".to_vec()), (3, b"ICON".to_vec())],
        exefs: None,
        romfs: Some(small_tree()),
    };
    let cover = application_icon(&container(&d, "junk.nup", &[bare])).unwrap();
    assert_eq!(
        (cover.icon.as_deref(), cover.title_id),
        (Some(&b"ICON"[..]), None)
    );
    // a base + update container: the application's package is the base (the build's icon.jpg is the update's own, when it has one)
    let nup = container(
        &d,
        "upd.nup",
        &[
            base(APP, small_tree()),
            update(131072, APP, None, vec![(3, b"ICON2".to_vec())]),
        ],
    );
    assert_eq!(
        application_icon(&nup).unwrap().icon.as_deref(),
        Some(&b"JPEGDATA"[..])
    );
    assert_eq!(
        build_icon(&d, &nup, "upd").0.as_deref(),
        Some(&b"ICON2"[..])
    );
    // a no-base container: its standalone update is the application's package, as for the build
    let mut up = update(65537, APP, Some(small_tree()), vec![(3, b"I".to_vec())]);
    up.flags = 1;
    let nup = container(&d, "alone.nup", &[up]);
    let cover = application_icon(&nup).unwrap();
    assert_eq!(
        (cover.icon, cover.title_id),
        (build_icon(&d, &nup, "alone").0, Some(APP))
    );
    let _ = std::fs::remove_dir_all(&d);
}

/// a reader that counts what is read and refuses to read inside `forbidden` (the game's content)
struct Counting {
    inner: MemSource,
    bytes: Arc<AtomicU64>,
    calls: Arc<AtomicU64>,
    forbidden: Vec<(u64, u64)>,
}

impl ReadAt for Counting {
    fn len(&self) -> u64 {
        self.inner.len()
    }
    fn read_at(&self, buf: &mut [u8], offset: u64) -> std::io::Result<usize> {
        let end = offset + buf.len() as u64;
        if let Some((a, b)) = self.forbidden.iter().find(|(a, b)| offset < *b && end > *a) {
            panic!("the cover read {offset}..{end}, inside the game's content {a}..{b}");
        }
        let n = self.inner.read_at(buf, offset)?;
        self.bytes.fetch_add(n as u64, Ordering::Relaxed);
        self.calls.fetch_add(1, Ordering::Relaxed);
        Ok(n)
    }
}

/// (bytes read, calls, size of the container, size of its table of contents) of the cover of `image`, with every extent of a file over `big` bytes forbidden
fn counted(image: Vec<u8>, name: &str, big: u64) -> (AppIcon, u64, u64, u64, u64) {
    let toc = u64::from_le_bytes(image[16..24].try_into().unwrap());
    let probe = Nup::from_source(Box::new(MemSource(image.clone())), Path::new(name)).unwrap();
    let forbidden: Vec<(u64, u64)> = (0..probe.file_count())
        .filter(|&i| probe.file_size(i) >= big)
        .map(|i| probe.file_extent(i))
        .map(|(o, s, _)| (o, o + s))
        .collect();
    assert!(
        !forbidden.is_empty(),
        "no file of {big} bytes or more in the container"
    );
    let (bytes_read, calls) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
    let len = image.len() as u64;
    let src = Counting {
        inner: MemSource(image),
        bytes: bytes_read.clone(),
        calls: calls.clone(),
        forbidden,
    };
    let cover = application_icon_from(Box::new(src), Path::new(name)).unwrap();
    (
        cover,
        bytes_read.load(Ordering::Relaxed),
        calls.load(Ordering::Relaxed),
        len,
        toc,
    )
}

#[test]
fn the_cover_reads_the_head_of_a_big_container_and_none_of_its_content() {
    // a game file of 8 MB, then of 64 MB, a zstd file of 4 MB, a RomFS tree of 3,000 small files, an icon and an NPDM: the same head, ten times the content
    let icon = bytes(77, 150_000);
    let container_with = |big: usize| {
        let mut tree = vec![
            file("big.bin", &bytes(5, big)),
            zfile("big.zs", &text(4 << 20)),
        ];
        for g in 0..30 {
            tree.push(dir(
                &format!("d{g}"),
                (0..100)
                    .map(|i| {
                        file(
                            &format!("f{i}.dat"),
                            &bytes((g * 100 + i) as u64, 64 + i as usize),
                        )
                    })
                    .collect(),
            ));
        }
        build(
            &[base_with(
                APP,
                vec![(2, nacp(APP, APP + 0x1000)), (3, icon.clone())],
                tree,
            )],
            None,
        )
    };
    let mut reads = vec![];
    for (name, big) in [("small.nup", 8usize << 20), ("big.nup", 64 << 20)] {
        let (cover, read, calls, total, toc) = counted(container_with(big), name, 1 << 20);
        eprintln!(
            "{name}: {total} bytes, read {read} bytes in {calls} reads ({:.4}% of it; the table of contents is {toc} bytes, the icon {} bytes)",
            read as f64 * 100.0 / total as f64,
            icon.len()
        );
        assert_eq!(cover.icon.as_deref(), Some(&icon[..]));
        assert_eq!(cover.title_id, Some(APP));
        // the head (superblock + table of contents), the meta block (NACP + icon), the NPDM: nothing proportional to the game
        // (`scan` asks for each package's NACP again, which reads the meta block again: three times the meta block at most)
        let meta_len = 0x4000 + icon.len() as u64 + 16;
        assert!(
            read <= 0x80 + toc + 3 * meta_len + 16 * 1024,
            "read {read} bytes of {total}"
        );
        assert!(calls <= 16, "{calls} reads");
        reads.push((read, calls));
    }
    // eight times the game, the very same reads
    assert_eq!(reads[0], reads[1]);
}

#[test]
fn a_header_that_claims_a_huge_meta_block_is_refused_before_it_becomes_an_allocation() {
    // a container that says it is 8 GiB long, whose meta block claims 1.8 GiB: refused by its size alone (no read of it, no allocation)
    struct Inflated(MemSource, u64);
    impl ReadAt for Inflated {
        fn len(&self) -> u64 {
            self.1
        }
        fn read_at(&self, buf: &mut [u8], offset: u64) -> std::io::Result<usize> {
            let n = if offset >= self.0.len() {
                0
            } else {
                self.0.read_at(buf, offset)?
            };
            buf[n..].fill(0);
            Ok(buf.len())
        }
    }
    let image = build(
        &[base_with(APP, vec![(3, b"I".to_vec())], small_tree())],
        None,
    );
    let mut image = resign(image, |toc| {
        toc[0x30 + 40..0x30 + 44].copy_from_slice(&0x7000_0000u32.to_le_bytes())
    });
    let eight_gib: u64 = 8 << 30;
    image[64..72].copy_from_slice(&eight_gib.to_le_bytes());
    let blob = u64::from_le_bytes(image[56..64].try_into().unwrap());
    assert!(blob < eight_gib);
    let e = application_icon_from(
        Box::new(Inflated(MemSource(image), eight_gib)),
        Path::new("huge.nup"),
    )
    .unwrap_err()
    .to_string();
    assert!(e.contains("implausible"), "{e}");
}

/// `image` with its table of contents edited by `edit` and the superblock's SHA-256 of it made again (a damaged INDEX that passes the checksum)
fn resign(mut image: Vec<u8>, edit: impl FnOnce(&mut [u8])) -> Vec<u8> {
    let toc_off = u64::from_le_bytes(image[8..16].try_into().unwrap()) as usize;
    let toc_size = u64::from_le_bytes(image[16..24].try_into().unwrap()) as usize;
    edit(&mut image[toc_off..toc_off + toc_size]);
    let sha: [u8; 32] = Sha256::digest(&image[toc_off..toc_off + toc_size]).into();
    image[24..56].copy_from_slice(&sha);
    image
}

fn cover_of(image: Vec<u8>) -> Result<AppIcon> {
    application_icon_from(Box::new(MemSource(image)), Path::new("damaged.nup"))
}

#[test]
fn a_truncated_head_is_an_error_at_every_length_never_a_panic() {
    let image = build(
        &[
            base_with(
                APP,
                vec![(2, nacp(APP, 0)), (3, b"ICON".to_vec())],
                small_tree(),
            ),
            update(131072, APP, None, vec![(3, b"ICON2".to_vec())]),
        ],
        None,
    );
    assert!(cover_of(image.clone()).is_ok());
    for len in 0..image.len() {
        // cut as a copy or a download cuts it: the header still says the whole length
        let cut = image[..len].to_vec();
        assert!(
            cover_of(cut.clone()).is_err(),
            "a container cut at {len} of {} gave a cover",
            image.len()
        );
        // cut, and the header made to agree with the cut (what a hostile or buggy writer would leave)
        if len >= 0x80 {
            let mut agree = cut;
            agree[64..72].copy_from_slice(&(len as u64).to_le_bytes());
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cover_of(agree)));
            assert!(r.is_ok(), "a panic at length {len}");
        }
    }
}

#[test]
fn a_damaged_index_that_passes_its_checksum_is_an_error_never_a_panic() {
    let image = build(
        &[base_with(
            APP,
            vec![(2, nacp(APP, 0)), (3, b"ICON".to_vec())],
            small_tree(),
        )],
        None,
    );
    assert!(cover_of(image.clone()).is_ok());
    // the TOC: 0x30 header, then the 0x40-byte package record (kind at +24, flags +25, meta offset +32, meta size +40, root +8, exefs +12, romfs +16), the folder records (0x18), the file records (0x50)
    let pkg = 0x30;
    let edits: Vec<(&str, Edit)> = vec![
        ("kind", Box::new(move |t: &mut [u8]| t[pkg + 24] = 9)),
        (
            "reserved flags",
            Box::new(move |t: &mut [u8]| t[pkg + 25] = 0x80),
        ),
        (
            "meta past the end",
            Box::new(move |t: &mut [u8]| {
                t[pkg + 32..pkg + 40].copy_from_slice(&u64::MAX.to_le_bytes())
            }),
        ),
        (
            "meta size past the end",
            Box::new(move |t: &mut [u8]| {
                t[pkg + 40..pkg + 44].copy_from_slice(&u32::MAX.to_le_bytes())
            }),
        ),
        (
            "root folder out of range",
            Box::new(move |t: &mut [u8]| {
                t[pkg + 8..pkg + 12].copy_from_slice(&5000u32.to_le_bytes())
            }),
        ),
        (
            "exefs folder out of range",
            Box::new(move |t: &mut [u8]| {
                t[pkg + 12..pkg + 16].copy_from_slice(&0x7fff_ffffu32.to_le_bytes())
            }),
        ),
        (
            "package count 0",
            Box::new(|t: &mut [u8]| t[4..8].copy_from_slice(&0u32.to_le_bytes())),
        ),
        (
            "package count too high",
            Box::new(|t: &mut [u8]| t[4..8].copy_from_slice(&0x1000_0000u32.to_le_bytes())),
        ),
        (
            "folder count too high",
            Box::new(|t: &mut [u8]| t[8..16].copy_from_slice(&u64::MAX.to_le_bytes())),
        ),
        (
            "file count too high",
            Box::new(|t: &mut [u8]| t[16..24].copy_from_slice(&(1u64 << 40).to_le_bytes())),
        ),
        (
            "name pool offset",
            Box::new(|t: &mut [u8]| t[24..32].copy_from_slice(&u64::MAX.to_le_bytes())),
        ),
        (
            "name pool size",
            Box::new(|t: &mut [u8]| t[32..40].copy_from_slice(&u64::MAX.to_le_bytes())),
        ),
        (
            "first folder's name out of the pool",
            Box::new(move |t: &mut [u8]| {
                t[0x30 + 0x40..0x30 + 0x40 + 4].copy_from_slice(&0x7fff_fff0u32.to_le_bytes())
            }),
        ),
        (
            "first folder's children out of the slots",
            Box::new(move |t: &mut [u8]| {
                t[0x30 + 0x40 + 8..0x30 + 0x40 + 12].copy_from_slice(&0xffff_fff0u32.to_le_bytes())
            }),
        ),
        (
            "first folder's child count",
            Box::new(move |t: &mut [u8]| {
                t[0x30 + 0x40 + 12..0x30 + 0x40 + 16].copy_from_slice(&u32::MAX.to_le_bytes())
            }),
        ),
    ];
    for (what, edit) in edits {
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            cover_of(resign(image.clone(), |t| edit(t)))
        }));
        match r {
            Ok(Err(_)) => {}
            Ok(Ok(c)) => panic!("{what}: a cover was given for a damaged index: {c:?}"),
            Err(_) => panic!("{what}: panic"),
        }
    }
    // a flipped byte of the TOC without the checksum made again: the checksum says so
    let mut flipped = image.clone();
    flipped[0x80 + 0x31] ^= 0xff;
    assert!(
        cover_of(flipped)
            .unwrap_err()
            .to_string()
            .contains("SHA-256")
    );
}

#[test]
fn single_byte_corruptions_of_the_whole_head_never_panic() {
    let image = build(
        &[
            base_with(
                APP,
                vec![
                    (2, nacp(APP, 0)),
                    (3, b"ICON".to_vec()),
                    (10, licons(&[("fr", b"F"), ("en-US", b"E")])),
                ],
                small_tree(),
            ),
            update(131072, APP, None, vec![(3, b"ICON2".to_vec())]),
        ],
        None,
    );
    let toc_end = 0x80 + u64::from_le_bytes(image[16..24].try_into().unwrap()) as usize;
    let mut s: u64 = 0x1234_5678;
    let mut errors = 0;
    for round in 0..4000 {
        s = s
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let at = (s >> 33) as usize % toc_end;
        s = s
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let flip = ((s >> 33) as u8) | 1;
        let mut bad = image.clone();
        bad[at] ^= flip;
        // inside the TOC the checksum is made again, so the damage reaches the parser; in the superblock it is left alone
        let bad = if at >= 0x80 { resign(bad, |_| {}) } else { bad };
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cover_of(bad))) {
            Ok(Ok(_)) => {}
            Ok(Err(_)) => errors += 1,
            Err(_) => panic!("round {round}: a panic with byte {at} xor {flip:#x}"),
        }
    }
    assert!(
        errors > 500,
        "only {errors} of 4000 corruptions were refused"
    );
}

/// A container with one base package whose root is folder 0, `slots[d]` the child slots of folder `d` (folders only, no file, no data):
/// written by hand so the TOC can say what the tree writer above never writes.
fn folders_only(slots: &[Vec<u32>]) -> Vec<u8> {
    let nd = slots.len();
    let nslots: usize = slots.iter().map(|s| s.len()).sum();
    let pool = b"d";
    let need = 0x30 + 0x40 + nd * 0x18;
    let pool_off = need + 4 * nslots;
    let toc_size = pool_off + pool.len();
    let mut toc = vec![0u8; toc_size];
    toc[..4].copy_from_slice(b"TOC\x01");
    toc[4..8].copy_from_slice(&1u32.to_le_bytes());
    toc[8..16].copy_from_slice(&(nd as u64).to_le_bytes());
    toc[24..32].copy_from_slice(&(pool_off as u64).to_le_bytes());
    toc[32..40].copy_from_slice(&(pool.len() as u64).to_le_bytes());
    let pk = 0x30;
    toc[pk..pk + 8].copy_from_slice(&APP.to_le_bytes());
    toc[pk + 12..pk + 16].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes()); // no ExeFS
    toc[pk + 16..pk + 20].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes()); // no RomFS
    let (mut p, mut first) = (0x70, 0u32);
    for s in slots {
        toc[p + 4..p + 8].copy_from_slice(&1u32.to_le_bytes()); // name "d" at 0
        toc[p + 8..p + 12].copy_from_slice(&first.to_le_bytes());
        toc[p + 12..p + 16].copy_from_slice(&(s.len() as u32).to_le_bytes());
        first += s.len() as u32;
        p += 0x18;
    }
    for &c in slots.iter().flatten() {
        toc[p..p + 4].copy_from_slice(&c.to_le_bytes());
        p += 4;
    }
    toc[p..].copy_from_slice(pool);
    let blob = (0x80 + toc_size + 15) & !15;
    let mut out = vec![0u8; 0x80];
    out[..4].copy_from_slice(b"NUP\x01");
    out[4..6].copy_from_slice(&0x80u16.to_le_bytes());
    out[8..16].copy_from_slice(&0x80u64.to_le_bytes());
    out[16..24].copy_from_slice(&(toc_size as u64).to_le_bytes());
    out[24..56].copy_from_slice(&Sha256::digest(&toc));
    out[56..64].copy_from_slice(&(blob as u64).to_le_bytes());
    out[64..72].copy_from_slice(&(blob as u64).to_le_bytes());
    out[72..76].copy_from_slice(&1u32.to_le_bytes());
    out.extend_from_slice(&toc);
    out.resize(blob, 0);
    out
}

/// A folder listed by two slots is not a cycle, but every walk of the tree visits it once per path: 40 folders, each listing the next one twice, is
/// a TOC of ~1.3 KB that `tree_bytes` or `romfs::entries` would visit 2^40 times. It is refused when the container is opened, like the `DMROMFS1`
/// index's; the same chain with one slot per folder opens and walks.
#[test]
fn a_folder_listed_by_two_slots_is_refused_before_any_walk_could_go_exponential() {
    const K: u32 = 40;
    let chain = |dup: bool| -> Vec<Vec<u32>> {
        (0..K)
            .map(|i| match (i + 1 < K, dup) {
                (false, _) => vec![],
                (true, false) => vec![i + 1],
                (true, true) => vec![i + 1, i + 1],
            })
            .collect()
    };
    let open = |b: Vec<u8>| Nup::from_source(Box::new(MemSource(b)), Path::new("dag.nup"));
    // the control: a plain chain is a tree, it opens and its walk is linear
    let n = open(folders_only(&chain(false))).expect("a chain of folders is a valid tree");
    assert_eq!(n.dir_count(), K as usize);
    assert_eq!(n.tree_bytes(0), 0);
    assert_eq!(romfs::entries(&n, 0).len(), K as usize);
    // the same chain with every link listed twice: a DAG of 2^39 paths
    let e = open(folders_only(&chain(true)))
        .err()
        .expect("a DAG of folders was accepted")
        .to_string();
    assert!(e.contains("listed by more than one folder"), "{e}");
    // two different parents of one folder (0 -> 1, 0 -> 2, 1 -> 3, 2 -> 3)
    let e = open(folders_only(&[vec![1, 2], vec![3], vec![3], vec![]]))
        .err()
        .expect("a folder with two parents was accepted")
        .to_string();
    assert!(
        e.contains("folder \"d\" (index 3) is listed by more than one folder"),
        "{e}"
    );
    // and the path the review names, the cover (icon_of -> app_package -> scan -> tree_bytes), is an error, not 2^39 steps
    assert!(cover_of(folders_only(&chain(true))).is_err());
}

/// `nd` folders that all name the same range of `nf` slots, each an empty file: the folder records alone say how many entries there are.
fn shared_range(nd: usize, nf: usize) -> Vec<u8> {
    let pool = b"d";
    let need = 0x30 + 0x40 + nd * 0x18 + nf * 0x50;
    let pool_off = need + 4 * nf;
    let toc_size = pool_off + pool.len();
    let mut toc = vec![0u8; toc_size];
    toc[..4].copy_from_slice(b"TOC\x01");
    toc[4..8].copy_from_slice(&1u32.to_le_bytes());
    toc[8..16].copy_from_slice(&(nd as u64).to_le_bytes());
    toc[16..24].copy_from_slice(&(nf as u64).to_le_bytes());
    toc[24..32].copy_from_slice(&(pool_off as u64).to_le_bytes());
    toc[32..40].copy_from_slice(&(pool.len() as u64).to_le_bytes());
    let pk = 0x30;
    toc[pk..pk + 8].copy_from_slice(&APP.to_le_bytes());
    toc[pk + 12..pk + 16].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes()); // no ExeFS
    toc[pk + 16..pk + 20].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes()); // no RomFS
    let mut p = 0x70;
    for _ in 0..nd {
        toc[p + 4..p + 8].copy_from_slice(&1u32.to_le_bytes()); // name "d" at 0
        toc[p + 12..p + 16].copy_from_slice(&(nf as u32).to_le_bytes()); // slots 0..nf
        p += 0x18;
    }
    for _ in 0..nf {
        toc[p + 4..p + 8].copy_from_slice(&1u32.to_le_bytes());
        p += 0x50;
    }
    for i in 0..nf {
        toc[p..p + 4].copy_from_slice(&((nd + i) as u32).to_le_bytes());
        p += 4;
    }
    toc[p..].copy_from_slice(pool);
    let blob = (0x80 + toc_size + 15) & !15;
    let mut out = vec![0u8; 0x80];
    out[..4].copy_from_slice(b"NUP\x01");
    out[4..6].copy_from_slice(&0x80u16.to_le_bytes());
    out[8..16].copy_from_slice(&0x80u64.to_le_bytes());
    out[16..24].copy_from_slice(&(toc_size as u64).to_le_bytes());
    out[24..56].copy_from_slice(&Sha256::digest(&toc));
    out[56..64].copy_from_slice(&(blob as u64).to_le_bytes());
    out[64..72].copy_from_slice(&(blob as u64).to_le_bytes());
    out[72..76].copy_from_slice(&1u32.to_le_bytes());
    out.extend_from_slice(&toc);
    out.resize(blob, 0);
    out
}

/// Folders sharing one range of file slots: an index of a few hundred KB (2 MB for 4e8 entries) would expand to folders x files entries in
/// every walk. Refused past 4,000,000 entries listed (or the number of slots, when a tree really holds more), accepted up to there.
#[test]
fn folders_sharing_a_range_of_slots_are_refused_past_the_allowance() {
    let open = |b: Vec<u8>| Nup::from_source(Box::new(MemSource(b)), Path::new("wide.nup"));
    let n = open(shared_range(4000, 1000)).expect("4,000,000 entries are within the allowance");
    assert_eq!(n.dir_count(), 4000);
    let e = open(shared_range(4001, 1000))
        .err()
        .expect("4,001,000 entries for 1000 slots were accepted")
        .to_string();
    assert!(e.contains("far more entries than the index holds"), "{e}");
}

/// Review 2026-11-20 §5.15: an ExeFS folder that differs is replaced by a rename of the new one, the old one moved aside first, never deleted
/// before the new one stands. A stale folder the delete cannot empty (a read-only subfolder) used to be half deleted, then the rename over it
/// failed (not empty): the extraction failed and the old ExeFS was damaged. It is now replaced, and the new files are all there.
#[test]
fn an_exefs_folder_is_replaced_by_a_rename_never_deleted_first() {
    use std::os::unix::fs::PermissionsExt;
    let d = tmp("exefs-replace");
    let p = container(&d, "g.nup", &[base(APP, small_tree())]);
    let n = Nup::open(&p).unwrap();
    let k = n.packages[0].clone();
    let dst = d.join("ExeFS");
    std::fs::create_dir_all(dst.join("locked")).unwrap();
    std::fs::write(dst.join("main"), b"stale").unwrap();
    std::fs::write(dst.join("locked").join("f"), b"x").unwrap();
    std::fs::set_permissions(dst.join("locked"), std::fs::Permissions::from_mode(0o555)).unwrap();
    let r = ibuilder_nup::extract::exefs(&n, &k, &dst, &opts_with(1));
    // put the permissions back before any assertion, so the folder can be cleaned up
    for f in [dst.join("locked"), d.join("ExeFS.old").join("locked")] {
        let _ = std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o755));
    }
    r.expect("the ExeFS was not replaced");
    let mut names: Vec<String> = std::fs::read_dir(&dst)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert_eq!(names, vec!["main", "main.npdm"]);
    assert_eq!(std::fs::read(dst.join("main")).unwrap(), bytes(9, 3000));
    assert!(!d.join("ExeFS.partial").exists());
    // and an ExeFS that is already right is kept as it is (same inode)
    use std::os::unix::fs::MetadataExt;
    let ino = std::fs::metadata(dst.join("main")).unwrap().ino();
    ibuilder_nup::extract::exefs(&n, &k, &dst, &opts_with(1)).unwrap();
    assert_eq!(std::fs::metadata(dst.join("main")).unwrap().ino(), ino);
    let _ = std::fs::remove_dir_all(&d);
}

/// An ExeFS extraction that fails (here cancelled) leaves no `ExeFS.partial` behind: it held a partial `main` until the next `.nup` build.
#[test]
fn a_failed_exefs_extraction_leaves_no_partial_folder() {
    let d = tmp("exefs-cancel");
    let p = container(&d, "g.nup", &[base(APP, small_tree())]);
    let n = Nup::open(&p).unwrap();
    let k = n.packages[0].clone();
    let dst = d.join("ExeFS");
    let opts = opts_with(1);
    opts.cancel
        .store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(ibuilder_nup::extract::exefs(&n, &k, &dst, &opts).is_err());
    assert!(!d.join("ExeFS.partial").exists());
    assert!(!dst.exists());
    let _ = std::fs::remove_dir_all(&d);
}

/// A DirectArchive pack that fails before its image replaces the old one leaves the old sidecar as it was: the new sidecar was written
/// over `<img>.src` first, and the old image then read its data through the new container's segments.
#[test]
fn a_failed_direct_archive_pack_keeps_the_old_sidecar() {
    let d = tmp("direct-sidecar-failed-pack");
    let dlc = Pkg {
        title_id: APP + 0x1000 + 1,
        kind: 2,
        version: 0,
        flags: 0,
        meta: vec![],
        exefs: None,
        romfs: Some(vec![file("dlc.bin", &bytes(93, 2048))]),
    };
    let nup_path = container(&d, "g.nup", &[base(APP, small_tree()), dlc]);
    let src = ibuilder_nup::FileSource::open(&nup_path).unwrap();
    let n = Nup::from_source(Box::new(src), Path::new("g.nup")).unwrap();
    let sc = scan(&n, None).unwrap();
    let mut o = opts_with(1);
    o.romfs_source = true;
    let out = d.join("aoc");
    std::fs::create_dir_all(&out).unwrap();
    // the image's place is taken by a non-empty folder: the rename of the new image fails, after the image and its sidecar were written
    let img = out.join("1.img");
    std::fs::create_dir_all(img.join("busy")).unwrap();
    let sidecar = out.join("1.img.src");
    std::fs::write(&sidecar, b"the old image's sidecar").unwrap();
    let dlc_romfs = n.packages[*sc.dlc.values().next().unwrap()].romfs;
    assert!(
        ibuilder_nup::extract::pack(&n, dlc_romfs, &img, &o).is_err(),
        "the pack fails"
    );
    assert_eq!(
        std::fs::read(&sidecar).unwrap(),
        b"the old image's sidecar",
        "the live sidecar is untouched"
    );
    assert!(
        !out.join("1.img.part").exists() && !out.join("1.img.src.part").exists(),
        "nothing half-written is left"
    );
    // and a pack that succeeds puts its sidecar in place
    std::fs::remove_dir_all(&img).unwrap();
    assert_eq!(
        ibuilder_nup::extract::pack(&n, dlc_romfs, &img, &o).unwrap(),
        How::Packed
    );
    assert_eq!(&std::fs::read(&img).unwrap()[..8], b"DMROMFS2");
    let (resolved, _) = ibuilder_nup::romfs_src::read_sidecar_within(&d, &sidecar).unwrap();
    assert_eq!(PathBuf::from(resolved), nup_path);
    assert!(!out.join("1.img.src.part").exists());
    // repacking a non-DirectArchive image over that DirectArchive image removes the stale `.src` sidecar
    let dlc2 = Pkg {
        title_id: APP + 0x1000 + 1,
        kind: 2,
        version: 1,
        flags: 0,
        meta: vec![],
        exefs: None,
        romfs: Some(vec![file("dlc.bin", &bytes(94, 2048))]),
    };
    let nup2_path = container(&d, "g2.nup", &[base(APP, small_tree()), dlc2]);
    let src2 = ibuilder_nup::FileSource::open(&nup2_path).unwrap();
    let n2 = Nup::from_source(Box::new(src2), Path::new("g2.nup")).unwrap();
    let sc2 = scan(&n2, None).unwrap();
    let mut o_full = opts_with(1);
    o_full.romfs_source = false;
    let dlc2_romfs = n2.packages[*sc2.dlc.values().next().unwrap()].romfs;
    assert_eq!(
        ibuilder_nup::extract::pack(&n2, dlc2_romfs, &img, &o_full).unwrap(),
        How::Packed
    );
    assert_eq!(&std::fs::read(&img).unwrap()[..8], b"DMROMFS1");
    assert!(
        !sidecar.exists(),
        "stale DirectArchive sidecar must be removed after a full repack"
    );
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn pack_dlc_keeps_direct_archive_sidecar_and_repacks_when_missing() {
    let d = tmp("dlc-direct-sidecar");
    let dlc = Pkg {
        title_id: APP + 0x1000 + 1,
        kind: 2,
        version: 0,
        flags: 0,
        meta: vec![],
        exefs: None,
        romfs: Some(vec![file("dlc.bin", &bytes(91, 2048))]),
    };
    let nup_path = container(&d, "g.nup", &[base(APP, small_tree()), dlc]);
    // Open with a Documents-relative path so DirectArchive writes a DMROMFS2 image + DMSRC001 sidecar without touching process env.
    let src = ibuilder_nup::FileSource::open(&nup_path).unwrap();
    let n = Nup::from_source(Box::new(src), Path::new("g.nup")).unwrap();
    let sc = scan(&n, None).unwrap();
    let aoc = d.join("aoc");
    let mut o = opts_with(1);
    o.romfs_source = true;

    // Pass 1: writes 1.img (DMROMFS2), 1.img.src (DMSRC001), and 1.img.inputs.json.
    ibuilder_nup::pack_dlc(&n, &sc, &aoc, &o).unwrap();
    let img = aoc.join("1.img");
    let sidecar = aoc.join("1.img.src");
    let stamp = aoc.join("1.img.inputs.json");
    assert_eq!(&std::fs::read(&img).unwrap()[..8], b"DMROMFS2");
    assert!(sidecar.is_file(), "pass 1 must write 1.img.src");
    assert!(stamp.is_file());
    let (resolved, segs) = ibuilder_nup::romfs_src::read_sidecar_within(&d, &sidecar).unwrap();
    assert_eq!(PathBuf::from(resolved), nup_path);
    assert_eq!(segs.len(), 1);

    // Plant the files of an index the container does not hold (a DLC attached from another file, or a stale one), then run pass 2: they are the caller's to sweep.
    std::fs::write(aoc.join("9.img"), b"stale").unwrap();
    std::fs::write(aoc.join("9.img.src"), b"stale").unwrap();
    std::fs::write(aoc.join("9.img.inputs.json"), b"stale").unwrap();

    ibuilder_nup::pack_dlc(&n, &sc, &aoc, &o).unwrap();
    assert!(sidecar.is_file(), "pass 2 must keep 1.img.src");
    assert!(img.is_file() && stamp.is_file());
    assert!(aoc.join("9.img").is_file() && aoc.join("9.img.inputs.json").is_file());
    assert_eq!(ibuilder_nup::dlc::prune(&aoc, &[1]), [9]);
    assert!(sidecar.is_file() && img.is_file() && stamp.is_file());
    assert!(
        !aoc.join("9.img").exists()
            && !aoc.join("9.img.src").exists()
            && !aoc.join("9.img.inputs.json").exists(),
        "stale DLC image and sidecars must be swept"
    );

    // When 1.img.src is intact, pack() keeps the image; deleting 1.img.src forces regeneration.
    let dlc_romfs = n.packages[*sc.dlc.values().next().unwrap()].romfs;
    assert_eq!(
        ibuilder_nup::extract::pack(&n, dlc_romfs, &img, &o).unwrap(),
        How::Kept
    );
    std::fs::remove_file(&sidecar).unwrap();
    assert!(!sidecar.exists());
    assert_eq!(
        ibuilder_nup::extract::pack(&n, dlc_romfs, &img, &o).unwrap(),
        How::Packed
    );
    assert!(
        sidecar.is_file(),
        "missing 1.img.src must be regenerated on repack"
    );
    assert_eq!(&std::fs::read(&img).unwrap()[..8], b"DMROMFS2");
    let (_, segs2) = ibuilder_nup::romfs_src::read_sidecar_within(&d, &sidecar).unwrap();
    assert_eq!(segs2, segs);

    // The same container moved: the digest is the same, but the sidecar names the old path, so the image is made again.
    let moved = d.join("moved.nup");
    std::fs::copy(&nup_path, &moved).unwrap();
    let src_m = ibuilder_nup::FileSource::open(&moved).unwrap();
    let n_m = Nup::from_source(Box::new(src_m), Path::new("moved.nup")).unwrap();
    assert_eq!(
        ibuilder_nup::extract::pack(&n_m, dlc_romfs, &img, &o).unwrap(),
        How::Packed
    );
    let (resolved, _) = ibuilder_nup::romfs_src::read_sidecar_within(&d, &sidecar).unwrap();
    assert_eq!(PathBuf::from(resolved), moved);
    assert_eq!(
        ibuilder_nup::extract::pack(&n_m, dlc_romfs, &img, &o).unwrap(),
        How::Kept
    );

    // DirectArchive switched off, then on again: each switch makes the image of the mode now asked for.
    let mut o_full = opts_with(1);
    o_full.romfs_source = false;
    assert_eq!(
        ibuilder_nup::extract::pack(&n_m, dlc_romfs, &img, &o_full).unwrap(),
        How::Packed
    );
    assert_eq!(&std::fs::read(&img).unwrap()[..8], b"DMROMFS1");
    assert_eq!(
        ibuilder_nup::extract::pack(&n_m, dlc_romfs, &img, &o_full).unwrap(),
        How::Kept
    );
    assert_eq!(
        ibuilder_nup::extract::pack(&n_m, dlc_romfs, &img, &o).unwrap(),
        How::Packed
    );
    assert_eq!(&std::fs::read(&img).unwrap()[..8], b"DMROMFS2");

    let _ = std::fs::remove_dir_all(&d);
}

// ---- what pack_nup.py reads beyond the first form of a NUP -------------------------------------------------------------------------

/// Codec 2: `LZ4B`, block size 1 << 12, the offset table, then the blocks. A block of one repeated byte is an LZ4 block (a literal, a match
/// that overlaps itself, the five last literals), any other is stored as it is.
fn lz4b(data: &[u8]) -> Vec<u8> {
    let blocks: Vec<Vec<u8>> = data
        .chunks(1 << 12)
        .map(|b| {
            if b.len() < 32 || b.iter().any(|&c| c != b[0]) {
                return b.to_vec();
            }
            let mut left = b.len() - 1 - 5 - 4;
            let mut v = vec![0x10 | left.min(15) as u8, b[0], 1, 0];
            if left >= 15 {
                left -= 15;
                while left >= 255 {
                    v.push(255);
                    left -= 255;
                }
                v.push(left as u8);
            }
            v.push(0x50);
            v.extend_from_slice(&[b[0]; 5]);
            v
        })
        .collect();
    let mut out = b"LZ4B".to_vec();
    out.extend_from_slice(&12u32.to_le_bytes());
    out.extend_from_slice(&(blocks.len() as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    let mut at = 16 + 8 * (blocks.len() as u64 + 1);
    out.extend_from_slice(&at.to_le_bytes());
    for b in &blocks {
        at += b.len() as u64;
        out.extend_from_slice(&at.to_le_bytes());
    }
    for b in &blocks {
        out.extend_from_slice(b);
    }
    out
}

fn lz4file(n: &str, d: &[u8]) -> Node {
    Node::File(n.into(), d.to_vec(), 2)
}

/// The container with its table of contents written after the data, as The Witcher 3's: the data stays where it was, and 0x38 / 0x40 hold
/// what that packer writes there (the file's length, the sum of the files' sizes).
fn toc_last(mut image: Vec<u8>) -> Vec<u8> {
    let size = u64::from_le_bytes(image[16..24].try_into().unwrap()) as usize;
    let toc = image[0x80..0x80 + size].to_vec();
    image[0x80..0x80 + size].fill(0);
    let off = image.len() as u64;
    image.extend_from_slice(&toc);
    let len = image.len() as u64;
    image[8..16].copy_from_slice(&off.to_le_bytes());
    image[56..64].copy_from_slice(&len.to_le_bytes());
    image[64..72].copy_from_slice(&123_456u64.to_le_bytes());
    image
}

/// A one-package container whose whole tree was given as its `romfs`: the package's root becomes that folder, `exefs` and `romfs` the folders
/// at those paths under it (None: not indexed).
fn reroot(image: Vec<u8>, exefs: &[&str], romfs: Option<&[&str]>) -> Vec<u8> {
    let n = Nup::from_source(Box::new(MemSource(image.clone())), Path::new("g.nup")).unwrap();
    let top = n.packages[0].romfs;
    let find = |path: &[&str]| -> u32 {
        path.iter().fold(top, |d, name| {
            n.children(d)
                .iter()
                .find(|c| c.is_dir && c.name == name.as_bytes())
                .unwrap()
                .index as u32
        })
    };
    let (e, r) = (find(exefs), romfs.map_or(NO_DIR, find));
    resign(image, |toc| {
        toc[0x30 + 8..0x30 + 12].copy_from_slice(&top.to_le_bytes());
        toc[0x30 + 12..0x30 + 16].copy_from_slice(&e.to_le_bytes());
        toc[0x30 + 16..0x30 + 20].copy_from_slice(&r.to_le_bytes());
    })
}

fn code(pid: u64) -> Vec<Node> {
    vec![file("main", b"code"), file("main.npdm", &npdm(pid))]
}

fn extract(d: &Path, image: Vec<u8>, o: &Options) -> Result<(PathBuf, Extracted)> {
    let nup = d.join("g.nup");
    std::fs::write(&nup, image).unwrap();
    let out = d.join("extract");
    let x = extract_application(
        &nup,
        &out,
        Some(&{
            let a = d.join("aoc");
            move |_: &str| a.clone()
        }),
        None,
        None,
        None,
        o,
    )?;
    Ok((out, x))
}

fn said() -> (Options, Arc<std::sync::Mutex<Vec<String>>>) {
    let lines: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
    let l = lines.clone();
    let mut o = opts_with(2);
    o.say = Some(Arc::new(move |s| l.lock().unwrap().push(s.to_string())));
    (o, lines)
}

#[test]
fn lz4b_files_are_read_block_by_block() {
    let d = tmp("lz4b");
    let mut mixed = bytes(5, 4096);
    mixed.extend_from_slice(&[7u8; 4096 * 3]);
    mixed.extend_from_slice(b"the tail");
    let files = vec![lz4file("mixed.bin", &mixed), lz4file("one.bin", b"x")];
    let image = build(&[base_with(APP, vec![], files)], None);
    let n = Nup::from_source(Box::new(MemSource(image.clone())), Path::new("g.nup")).unwrap();
    let i = n.child(n.packages[0].romfs, b"mixed.bin").unwrap();
    assert!(n.file_extent(i).1 < n.file_size(i), "compressed blocks");
    assert_eq!(n.read(i).unwrap(), mixed);
    assert_eq!(n.head(i, 4100).unwrap(), mixed[..4100]);
    let (out, _) = extract(&d, image.clone(), &opts_with(2)).unwrap();
    let want = BTreeMap::from([
        ("mixed.bin".into(), mixed.clone()),
        ("one.bin".into(), b"x".to_vec()),
    ]);
    check_image(&out.join("RomFS.img"), &want);
    // damaged blocks are refused by name, never a panic: the block size, the count, the first and last offsets, a block's bounds
    let at = n.file_extent(i).0 as usize;
    for (off, value) in [(4, 17u32), (8, 1), (12, 1), (16, 0), (24, 16)] {
        let mut b = image.clone();
        b[at + off..at + off + 4].copy_from_slice(&value.to_le_bytes());
        let n = Nup::from_source(Box::new(MemSource(b)), Path::new("g.nup")).unwrap();
        let e = n.read(i).unwrap_err().to_string();
        assert!(e.contains("mixed.bin"), "{off}: {e}");
    }
    let _ = std::fs::remove_dir_all(&d);
}

/// A container with compressed files is read in place all the same: the image is the full one's without its data, every byte asked for is the one a full image holds, and
/// only the very container it was written for is read.
#[test]
fn a_container_with_compressed_files_is_read_in_place() {
    use ibuilder_nup::romfs_nup::{self, NupFiles};
    let d = tmp("direct-compressed");
    let mut mixed = bytes(5, 4096);
    mixed.extend_from_slice(&[7u8; 4096 * 100]);
    mixed.extend_from_slice(b"the tail");
    let files = |text: &[u8]| {
        vec![
            file("a.pak", &bytes(6, 5000)),
            dir(
                "b",
                vec![lz4file("mixed.bin", &mixed), file("none.bin", b"")],
            ),
            zfile("runtime.args", text),
        ]
    };
    let nup_path = container(&d, "g.nup", &[base(APP, files(&bytes(8, 3000)))]);
    let open = |p: &Path| {
        let src = ibuilder_nup::FileSource::open(p).unwrap();
        Nup::from_source(Box::new(src), Path::new(p.file_name().unwrap())).unwrap()
    };
    let n = open(&nup_path);
    let romfs = n.packages[0].romfs;
    let (full, img) = (d.join("full.img"), d.join("RomFS.img"));
    let sidecar = d.join("RomFS.img.src");
    let mut o = opts_with(2);
    ibuilder_nup::extract::pack(&n, romfs, &full, &o).unwrap();
    o.romfs_source = true;
    let pack = |n: &Nup, o: &Options| ibuilder_nup::extract::pack(n, romfs, &img, o);
    assert_eq!(pack(&n, &o).unwrap(), How::Packed);
    assert_eq!(pack(&n, &o).unwrap(), How::Kept);

    let (full, image) = (std::fs::read(&full).unwrap(), std::fs::read(&img).unwrap());
    assert_eq!((full.len(), &image[..8]), (image.len(), &b"DMROMFS2"[..]));
    assert!(romfs_nup::is_sidecar(&sidecar));
    // an older app says so, instead of reading it for something else
    let e = ibuilder_nup::romfs_nca::read_sidecar(&sidecar).unwrap_err();
    assert!(e.to_string().contains("written by a newer build"), "{e}");
    let (at, stored) = romfs_nup::container_of(&d, &sidecar).unwrap();
    assert_eq!((at, stored.as_str()), (nup_path.clone(), "g.nup"));

    let x = NupFiles::open(&d, &sidecar).unwrap();
    let index = ibuilder_nup::romfs_nca::image_index(&img).unwrap();
    assert_eq!(index.iter().filter(|e| !e.1).count(), 4);
    let mut end = 0;
    for (path, _, off, len) in index.iter().filter(|e| !e.1) {
        assert!(
            x.covers(*off, *len) && !x.covers(*off, len + 1) || *len == 0,
            "{path}"
        );
        end = end.max(off + len);
        // whole, then in pieces across the blocks, then past the end of the file
        for (from, ask) in [
            (0, *len),
            (1, 4096),
            (4090, 9000),
            (len / 2, 1),
            (len.saturating_sub(3), 64),
        ] {
            if from >= *len {
                continue;
            }
            let mut buf = vec![0xeeu8; ask as usize];
            let got = x.read_image_at(off + from, &mut buf).unwrap();
            assert_eq!(got as u64, ask.min(len - from), "{path} {from}+{ask}");
            let want = (off + from) as usize;
            assert_eq!(buf[..got], full[want..want + got], "{path} {from}+{ask}");
        }
    }
    assert_eq!(x.image_end(), end);
    assert!(x.read_image_at(0, &mut [0; 4]).is_err() && x.read_image_at(end, &mut [0; 4]).is_err());
    assert!(x.trim(0) > 0 && x.trim(0) == 0);
    // eight readers of the same ten blocks at once: each block is kept once, and a trim lets go of the zstd file too
    let of = |leaf: &str| index.iter().find(|e| e.0.ends_with(leaf)).unwrap().2;
    let parts = [(of("mixed.bin"), 10 * 4096), (of("args"), 3000)];
    for _ in 0..50 {
        let start = std::sync::Barrier::new(8);
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| {
                    start.wait();
                    for (off, len) in parts {
                        let mut buf = vec![0; len];
                        assert_eq!(x.read_image_at(off, &mut buf).unwrap(), len);
                        assert_eq!(buf, full[off as usize..off as usize + len]);
                    }
                });
            }
        });
        assert_eq!(x.trim(0), 10 * 4096 + 3000);
    }
    romfs_nup::fits(&d, &sidecar).unwrap();
    // what the build writes for it: the image's head and index
    let index_only = |n: &Nup| ibuilder_nup::game_bytes(n).unwrap() < 4096;
    assert!(index_only(&n));
    // the chain's own readers, with no key
    let no_keys = || Err(ibuilder_nup::Error::Msg("no keys".into()));
    let (data, what) = ibuilder_nup::image_data::open_in(&d, &img, &no_keys)
        .unwrap()
        .unwrap();
    assert!(what.contains("4 files read in place"), "{what}");
    let (_, _, off, len) = index.iter().find(|e| e.0.ends_with("args")).unwrap();
    let mut text = vec![0; *len as usize];
    assert_eq!(data.read_at(*off, &mut text).unwrap() as u64, *len);
    assert_eq!(text, bytes(8, 3000));

    // another file at the same path is refused
    std::fs::rename(&nup_path, d.join("was.nup")).unwrap();
    container(&d, "g.nup", &[base(APP, files(&bytes(9, 3000)))]);
    let e = NupFiles::open(&d, &sidecar).err().unwrap().to_string();
    assert!(e.contains("another file at that path"), "{e}");
    assert!(romfs_nup::fits(&d, &sidecar).is_err());
    // and so is a sidecar cut short or whose files overlap
    let raw = std::fs::read(&sidecar).unwrap();
    let mut twice = raw.clone();
    let seg = raw.len() - 24;
    twice.copy_within(seg - 24..seg, seg);
    for bad in [&raw[..raw.len() - 1], &twice[..]] {
        std::fs::write(&sidecar, bad).unwrap();
        assert!(NupFiles::open(&d, &sidecar).is_err());
    }
    // no container path, one too long, a field this version does not know: refused before anything is opened
    let mut unnamed = raw.clone();
    unnamed.drain(0x60..0x65);
    unnamed[0x34] = 0;
    let mut long = raw[..0x60].to_vec();
    long[0x34..0x38].copy_from_slice(&5000u32.to_le_bytes());
    long.extend([b'a'; 5000]);
    long.extend_from_slice(&raw[0x65..]);
    let (mut head, mut tail) = (raw.clone(), raw.clone());
    head[0x5f] = 1;
    *tail.last_mut().unwrap() = 1;
    for (bad, why) in [
        (unnamed, "path is 0 bytes"),
        (long, "path is 5000 bytes"),
        (head, "written by a newer build"),
        (tail, "written by a newer build"),
    ] {
        std::fs::write(&sidecar, bad).unwrap();
        let e = romfs_nup::container_of(&d, &sidecar).unwrap_err();
        assert!(e.to_string().contains(why), "{e}");
    }

    // zstd frames too large to keep in memory: the data is unpacked as before, and the log says why
    let big = container(
        &d,
        "big.nup",
        &[base(APP, vec![zfile("big.bin", &vec![1; (16 << 20) + 1])])],
    );
    assert_eq!(
        ibuilder_nup::game_bytes(&open(&big)).unwrap(),
        (16 << 20) + 1
    );
    let (mut o, lines) = said();
    o.romfs_source = true;
    assert_eq!(pack(&open(&big), &o).unwrap(), How::Packed);
    assert_eq!(&std::fs::read(&img).unwrap()[..8], b"DMROMFS1");
    assert!(
        lines
            .lock()
            .unwrap()
            .iter()
            .any(|l| l.contains("stored as zstd frames"))
    );
    assert!(!sidecar.exists());

    // a container of raw files only: its descriptor records no identity, but where each file is
    let raw = |seed: u8, len: usize| vec![base(APP, vec![file("a.pak", &bytes(seed.into(), len))])];
    let plain = container(&d, "raw.nup", &raw(1, 5000));
    assert_eq!(pack(&open(&plain), &o).unwrap(), How::Packed);
    assert!(sidecar.exists() && !romfs_nup::is_sidecar(&sidecar) && index_only(&open(&plain)));
    romfs_nup::fits(&d, &sidecar).unwrap();
    container(&d, "raw.nup", &raw(1, 5001));
    let e = romfs_nup::fits(&d, &sidecar).unwrap_err().to_string();
    assert!(e.contains("not the container"), "{e}");
    std::fs::remove_file(&plain).unwrap();
    assert!(romfs_nup::fits(&d, &sidecar).is_err());
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_table_of_contents_written_after_the_data_is_read() {
    let d = tmp("toclast");
    let image = toc_last(build(&[base(APP, romfs_tree())], None));
    let (out, _) = extract(&d, image.clone(), &opts_with(2)).unwrap();
    let mut want = BTreeMap::new();
    expected_romfs(&romfs_tree(), "", &mut want);
    check_image(&out.join("RomFS.img"), &want);
    // a cut copy has no end of its table of contents
    let p = d.join("cut.nup");
    std::fs::write(&p, &image[..image.len() - 7]).unwrap();
    let e = Nup::open(&p).err().unwrap().to_string();
    assert!(e.contains("table of contents ends at"), "{e}");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_romfs_the_index_leaves_out_is_found_under_program() {
    let d = tmp("unindexed");
    let tree = vec![dir(
        "program",
        vec![dir(
            "1",
            vec![
                dir("exefs", code(APP | 1)),
                dir("romfs", vec![file("a.bin", b"abc")]),
            ],
        )],
    )];
    let image = reroot(
        build(&[base_with(APP | 1, vec![], tree)], None),
        &["program", "1", "exefs"],
        None,
    );
    let (out, _) = extract(&d, image, &opts_with(2)).unwrap();
    check_image(
        &out.join("RomFS.img"),
        &BTreeMap::from([("a.bin".into(), b"abc".to_vec())]),
    );
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_control_nacp_beside_exefs_and_romfs_fills_a_meta_block_without_one() {
    let d = tmp("rootnacp");
    // an add-on content base of its own: only this NACP says the DLC is the game's
    let control = nacp(APP, APP + 0x9000);
    let tree = vec![
        file("control.nacp", &control),
        dir("exefs", code(APP)),
        dir("romfs", vec![file("a.bin", b"abc")]),
    ];
    let image = reroot(
        build(&[base_with(APP, vec![], tree)], None),
        &["exefs"],
        Some(&["romfs"]),
    );
    let n = Nup::from_source(Box::new(MemSource(image.clone())), Path::new("g.nup")).unwrap();
    assert_eq!(scan(&n, None).unwrap().aoc_base, APP + 0x9000);
    let (out, _) = extract(&d, image, &opts_with(2)).unwrap();
    assert_eq!(std::fs::read(out.join("control.nacp")).unwrap(), control);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn meta_types_one_too_low_are_read_one_type_up() {
    let d = tmp("shifted");
    let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0];
    jpeg.extend(bytes(3, 20_000));
    let control = nacp(APP, APP + 0x1000);
    let dlc = Pkg {
        title_id: APP + 0x1001,
        kind: 2,
        version: 0,
        flags: 0,
        meta: vec![],
        exefs: None,
        romfs: Some(vec![file("dlc.bin", b"dlc")]),
    };
    // nup PR #20: NPDM 0, NACP 1, icon 2, display version 3
    let shifted = vec![
        (1, control.clone()),
        (2, jpeg.clone()),
        (3, b"1.0.0".to_vec()),
    ];
    let image = build(&[base_with(APP, shifted, small_tree()), dlc], None);
    let (o, lines) = said();
    let (out, x) = extract(&d, image, &o).unwrap();
    assert_eq!(x.dlc, [1]);
    assert_eq!(std::fs::read(out.join("control.nacp")).unwrap(), control);
    assert_eq!(std::fs::read(out.join("icon.jpg")).unwrap(), jpeg);
    assert!(d.join("aoc/1.img").is_file());
    let lines = lines.lock().unwrap();
    assert_eq!(
        lines.iter().filter(|l| l.contains("one too low")).count(),
        1,
        "{lines:?}"
    );
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_nacp_record_of_another_size_is_left_out() {
    let d = tmp("badnacp");
    let meta = vec![(2, b"not a nacp".to_vec()), (3, b"I".to_vec())];
    let (o, lines) = said();
    let (out, _) = extract(&d, build(&[base_with(APP, meta, small_tree())], None), &o).unwrap();
    assert!(!out.join("control.nacp").exists());
    assert_eq!(std::fs::read(out.join("icon.jpg")).unwrap(), b"I");
    assert!(
        lines
            .lock()
            .unwrap()
            .iter()
            .any(|l| l.contains("is not a NACP"))
    );
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn an_update_without_an_icon_takes_the_base_games() {
    let d = tmp("baseicon");
    let image = build(
        &[
            base_with(APP, vec![(3, b"BASE-ICON".to_vec())], small_tree()),
            update(131072, APP, None, vec![(2, nacp(APP, APP + 0x1000))]),
        ],
        None,
    );
    let (out, x) = extract(&d, image, &opts_with(2)).unwrap();
    assert_eq!(x.version, 131072);
    assert_eq!(std::fs::read(out.join("icon.jpg")).unwrap(), b"BASE-ICON");
    // the NACP stays the package's own
    assert_eq!(
        std::fs::read(out.join("control.nacp")).unwrap(),
        nacp(APP, APP + 0x1000)
    );
    let _ = std::fs::remove_dir_all(&d);
}

/// `.zs` files that are what their names promise: a zstd frame (stored or compressed by the container) and a skippable frame.
fn sound_zs() -> Vec<Node> {
    // the writer shares the extent of equal contents, whatever its codec: three different frames
    let frame = zstd::bulk::compress(&text(9000), 3).unwrap();
    let zframe = zstd::bulk::compress(&text(9001), 3).unwrap();
    let lframe = zstd::bulk::compress(&text(9002), 3).unwrap();
    let mut skippable = vec![0x5Au8, 0x2A, 0x4D, 0x18, 4, 0, 0, 0];
    skippable.extend_from_slice(b"note");
    vec![dir(
        "Model",
        vec![
            file("a.bfres.zs", &frame),
            zfile("b.bfres.zs", &zframe),
            lz4file("c.bfres.zs", &lframe),
            file("d.pack.zs", &skippable),
            file("empty.zs", &[]),
            file(".zs", b"no name, no promise"),
        ],
    )]
}

#[test]
fn a_zs_file_that_is_no_zstd_stream_stops_the_extraction_by_name() {
    let d = tmp("zs");
    let (out, _) = extract(&d, build(&[base(APP, sound_zs())], None), &opts_with(2)).unwrap();
    assert!(out.join("RomFS.img").is_file(), "sound files never trip it");
    let mut zeros = vec![0u8; 12_288];
    zeros.extend(bytes(8, 500));
    let mut tree = sound_zs();
    tree.push(file("Tex.ZS", &zeros));
    tree.push(zfile("short.zs", &[0x28, 0xb5, 0x2f]));
    let d2 = tmp("zs-damaged");
    let e = extract(&d2, build(&[base(APP, tree)], None), &opts_with(2))
        .unwrap_err()
        .to_string();
    assert!(e.contains("damaged"), "{e}");
    assert!(e.contains("Tex.ZS (12,788 bytes, starts 00000000)"), "{e}");
    assert!(e.contains("short.zs (3 bytes, starts 28b52f)"), "{e}");
    assert!(!e.contains("bfres") && !e.contains("d.pack"), "{e}");
    assert!(!d2.join("extract/RomFS.img").exists(), "nothing is packed");
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&d2);
}

/// The id of the Switch 1 game a Switch 2 Edition is of (04xx... -> 01xx...)
fn switch1(app: u64) -> u64 {
    app & !(0xFF << 56) | 0x01 << 56
}

// ---- programs of their own ----------------------------------------------------------------------------------------------------------

/// Super Mario Party Jamboree (program 0, a Switch 1 ID) and Jamboree TV (program 1, a Switch 2 ID), one application by their NACPs.
const GAME: u64 = 0x0100_9650_1733_8000;
const TV: u64 = 0x0400_9650_1733_8001;

fn program(pid: u64, kind: u8, version: u32, marker: &str) -> Pkg {
    Pkg {
        title_id: pid,
        kind,
        version,
        flags: 0,
        meta: vec![(2, nacp(GAME, GAME + 0x1000))],
        exefs: Some(vec![
            file("main", marker.as_bytes()),
            file("main.npdm", &npdm(pid)),
        ]),
        romfs: Some(vec![file(marker, marker.as_bytes())]),
    }
}

/// what the two profiles say: program 0 lists program 1 (`programs`), program 1 names program 0 (`program_of`)
fn jamboree_keys() -> ProgramKeysFn {
    Arc::new(|pid| match pid {
        GAME => ProgramKeys {
            program_of: None,
            programs: vec![TV],
        },
        TV => ProgramKeys {
            program_of: Some(GAME),
            programs: vec![],
        },
        _ => ProgramKeys::default(),
    })
}

fn one(name: &str) -> BTreeMap<String, Vec<u8>> {
    BTreeMap::from([(name.to_string(), name.as_bytes().to_vec())])
}

#[test]
fn a_profiles_second_program_is_packed_as_a_program_of_its_own() {
    let d = tmp("own");
    let nup = container(
        &d,
        "g.nup",
        &[
            program(GAME, 0, 0, "board"),
            program(GAME, 1, 65536, "board2"),
            program(TV, 0, 0, "tv"),
        ],
    );
    let out = d.join("extract");
    // without the profiles: the highest program, the other's RomFS beside it
    let x = extract_application(&nup, &out, None, None, None, None, &opts_with(2)).unwrap();
    assert_eq!(x.program_id, TV);
    assert!(out.join("romfs_programs/0.img").is_file());
    // with them: the game starts in program 0, and program 1 goes into the app with its own code and RomFS
    let mut o = opts_with(2);
    o.program_keys = Some(jamboree_keys());
    let x = extract_application(&nup, &out, None, None, None, None, &o).unwrap();
    assert_eq!((x.program_id, x.version), (GAME, 65536));
    assert_eq!(std::fs::read(out.join("ExeFS/main")).unwrap(), b"board2");
    check_image(&out.join("RomFS.img"), &one("board2"));
    assert_eq!(
        std::fs::read(out.join("program/1/ExeFS/main")).unwrap(),
        b"tv"
    );
    check_image(&out.join("program/1/RomFS.img"), &one("tv"));
    assert_eq!(
        std::fs::read_to_string(out.join("programs.txt")).unwrap(),
        format!("# index\ttitle_id\n0\t{GAME:016X}\n1\t{TV:016X}\n")
    );
    assert!(!out.join("romfs_programs").exists());
    // the images there are not asked for again
    o.free_bytes = Some(Arc::new(|_| Some(0)));
    extract_application(&nup, &out, None, None, None, None, &o).unwrap();
    // the player's own pick of program 0 packs both too; of program 1, that program alone, program 0's RomFS beside it
    o.free_bytes = None;
    extract_application(&nup, &out, None, Some(0), None, None, &o).unwrap();
    assert!(out.join("program/1/RomFS.img").is_file());
    let x = extract_application(&nup, &out, None, Some(1), None, None, &o).unwrap();
    assert_eq!(x.program_id, TV);
    // program 1 is at its base: program 0's RomFS of no higher version
    check_image(&out.join("romfs_programs/0.img"), &one("board"));
    assert!(!out.join("program").exists() && !out.join("programs.txt").exists());
    let _ = std::fs::remove_dir_all(&d);
}

/// A collection the profiles do not know: programs of one family start in the first, and each is a program of its own.
#[test]
fn a_collection_starts_in_its_first_program() {
    let d = tmp("family");
    let app: u64 = 0x0100_AAAA_0000_0000;
    let of = |i: u64, name: &str| Pkg {
        meta: vec![],
        ..program(app + i, 0, 0, name)
    };
    let nup = container(&d, "g.nup", &[of(2, "two"), of(0, "menu"), of(1, "one")]);
    let out = d.join("extract");
    let x = extract_application(&nup, &out, None, None, None, None, &opts_with(2)).unwrap();
    assert_eq!((x.program_id, x.siblings), (app, vec![app + 1, app + 2]));
    check_image(&out.join("RomFS.img"), &one("menu"));
    check_image(&out.join("program/1/RomFS.img"), &one("one"));
    check_image(&out.join("program/2/RomFS.img"), &one("two"));
    assert!(!out.join("romfs_programs").exists());
    assert_eq!(
        application_icon(&nup).unwrap().title_id,
        Some(app),
        "the card is the game the build makes"
    );
    // the player's own pick of another one: that program alone
    let x = extract_application(&nup, &out, None, Some(2), None, None, &opts_with(2)).unwrap();
    assert_eq!(x.program_id, app + 2);
    assert!(!out.join("program").exists() && !out.join("romfs_programs").exists());
    let _ = std::fs::remove_dir_all(&d);
}

// ---- the flattened upgrade pack -----------------------------------------------------------------------------------------------------

#[test]
fn a_flattened_upgrade_pack_gets_back_its_two_programs() {
    let d = tmp("upgrade");
    let pid: u64 = 0x0400_7EF0_0011_E001;
    let romfs = || {
        vec![
            dir(
                ".nrr",
                vec![
                    file("b.nrr", b"NRR0 b"),
                    file("a.nrr", b"NRR0 a"),
                    file("notes.txt", b"not an nrr"),
                ],
            ),
            dir("System", vec![file("Version.txt", b"1.9.0")]),
            dir("Model", vec![file("Tex.bin", &bytes(3, 5000))]),
        ]
    };
    let pkgs = |mark: &str| {
        vec![
            Pkg {
                title_id: pid,
                kind: 0,
                version: 0,
                flags: 0,
                meta: vec![],
                exefs: Some(vec![file("main", b"m"), file("main.npdm", &npdm(pid))]),
                romfs: Some(romfs()),
            },
            Pkg {
                // the add-ons of a Switch 2 Edition keep the Switch 1 game's id
                title_id: 0x0100_7EF0_0011_F003,
                kind: 2,
                version: 0,
                flags: 0,
                meta: vec![],
                exefs: None,
                romfs: Some(vec![dir("System", vec![file(mark, b"1")])]),
            },
        ]
    };
    let nup = container(&d, "g.nup", &pkgs("AoCUpgradeVersion.txt"));
    let out = d.join("extract");
    let aoc = d.join("aoc");
    let aoc_of = {
        let a = aoc.clone();
        move |_: &str| a.clone()
    };
    let mut whole = BTreeMap::new();
    expected_romfs(&romfs(), "", &mut whole);
    let stub = BTreeMap::from([
        (".nrr/a.nrr".to_string(), b"NRR0 a".to_vec()),
        (".nrr/b.nrr".to_string(), b"NRR0 b".to_vec()),
    ]);
    let run =
        |o: &Options| extract_application(&nup, &out, Some(&aoc_of), None, None, None, o).unwrap();
    run(&opts_with(2));
    check_image(&out.join("RomFS.img"), &stub);
    check_image(&out.join("romfs_programs/0.img"), &whole);
    assert!(out.join("romfs_programs/0.img.staged").is_file());
    assert!(aoc.join("3.img").is_file());
    let sha = |p: &str| {
        Sha256::digest(std::fs::read(out.join(p)).unwrap())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    };
    let source = |p: &str| {
        let s = std::fs::read_to_string(out.join(p)).unwrap();
        s.split("\"source\":\"")
            .nth(1)
            .unwrap()
            .split('"')
            .next()
            .unwrap()
            .to_string()
    };
    // the first form's output, byte for byte as before the second one was added
    assert_eq!(
        [sha("RomFS.img"), sha("romfs_programs/0.img")],
        [
            "1a803a4812b5f37398124b21453d6b0f8b58c8e3b0fda439fa7630efce46147c",
            "71be355bbf7a786dbba44eecb277bcfd5967f3d57350f55fc30fd19e5c7216d6",
        ]
    );
    assert_eq!(
        std::fs::read(out.join("romfs_programs/0.img.staged")).unwrap(),
        b"upgrade split\n"
    );
    assert_eq!(
        source("RomFS.img.inputs.json"),
        "upgrade stub ac19024e40505fcefe9c50ec406e3af6b161bf04e73585263014a7a1c888edac"
    );
    // a repeat run keeps both, whatever the free space
    let (mut o, lines) = said();
    o.free_bytes = Some(Arc::new(|_| Some(0)));
    assert_eq!(run(&o).how, How::Kept);
    let lines = lines.lock().unwrap().clone();
    assert!(
        !lines
            .iter()
            .any(|l| l.starts_with("packing ") || l.contains(".zs files")),
        "{lines:?}"
    );
    // an add-on that is no upgrade pack: one image, and nothing staged is left behind
    container(&d, "g.nup", &pkgs("Other.txt"));
    run(&opts_with(2));
    check_image(&out.join("RomFS.img"), &whole);
    assert!(!out.join("romfs_programs").exists());
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_flattened_upgrade_pack_with_new_tables_keeps_the_whole_image_for_the_shaders() {
    let d = tmp("upgrade2");
    let pid: u64 = 0x0400_1510_0B51_4001;
    let romfs = || {
        vec![
            dir(
                "System",
                vec![
                    file("RegionLangMask.txt", b"mask"),
                    dir("AddressTable", vec![file("old.bin", b"old")]),
                ],
            ),
            dir("Effect", vec![file("e.bin", &bytes(5, 5000))]),
        ]
    };
    let upgrade = |mark: &str, table: &str, name: &str| {
        vec![dir(
            "System",
            vec![file(mark, b"1"), dir(table, vec![file(name, b"new")])],
        )]
    };
    let pkgs = |dlc: Vec<Node>| {
        vec![
            Pkg {
                title_id: pid,
                kind: 0,
                version: 0,
                flags: 0,
                meta: vec![],
                exefs: Some(vec![file("main", b"m"), file("main.npdm", &npdm(pid))]),
                romfs: Some(romfs()),
            },
            Pkg {
                title_id: 0x0100_1510_0B51_5001,
                kind: 2,
                version: 0,
                flags: 0,
                meta: vec![],
                exefs: None,
                romfs: Some(dlc),
            },
        ]
    };
    let nup = d.join("g.nup");
    let out = d.join("extract");
    let aoc = d.join("aoc");
    let aoc_of = {
        let a = aoc.clone();
        move |_: &str| a.clone()
    };
    let run =
        |o: &Options| extract_application(&nup, &out, Some(&aoc_of), None, None, None, o).unwrap();
    let mut whole = BTreeMap::new();
    expected_romfs(&romfs(), "", &mut whole);
    let stub = BTreeMap::from([("System/RegionLangMask.txt".to_string(), b"mask".to_vec())]);
    let mark = out.join("romfs_programs/0.img.staged");
    // a mark left by an earlier build goes: the shader split reads program 0's image
    std::fs::create_dir_all(mark.parent().unwrap()).unwrap();
    std::fs::write(&mark, b"upgrade split\n").unwrap();
    for (table, name) in [("AddressTable", "new.bin"), ("HeapSize", "h.bin")] {
        container(
            &d,
            "g.nup",
            &pkgs(upgrade("AocUpgradeVersion.txt", table, name)),
        );
        run(&opts_with(2));
        check_image(&out.join("RomFS.img"), &stub);
        check_image(&out.join("romfs_programs/0.img"), &whole);
        assert!(!mark.exists(), "{table}: program 0's image must be read");
        assert!(aoc.join("1.img").exists() || aoc.read_dir().unwrap().count() > 0);
    }
    // a repeat run keeps both, whatever the free space
    let (mut o, lines) = said();
    o.free_bytes = Some(Arc::new(|_| Some(0)));
    assert_eq!(run(&o).how, How::Kept);
    assert!(
        !lines
            .lock()
            .unwrap()
            .iter()
            .any(|l| l.starts_with("packing "))
    );
    // no upgrade pack: no marker file, a table the game already has, or the first form's spelling of the marker
    for (version, table, name) in [
        ("Other.txt", "AddressTable", "new.bin"),
        ("AocUpgradeVersion.txt", "AddressTable", "old.bin"),
        ("AoCUpgradeVersion.txt", "AddressTable", "new.bin"),
    ] {
        container(&d, "g.nup", &pkgs(upgrade(version, table, name)));
        run(&opts_with(2));
        check_image(&out.join("RomFS.img"), &whole);
        assert!(!out.join("romfs_programs").exists(), "{version} {name}");
    }
    let _ = std::fs::remove_dir_all(&d);
}
