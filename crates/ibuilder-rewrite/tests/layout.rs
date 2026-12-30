//! `layout::relayout_module` (nxnative mod_layout.py, 17454fc3 + 65dfeb33: a module's writable data on a 16 KB page of its own) against the Python on synthetic modules:
//! `tests/fixtures/layout/` (tools/layoutcases.py) holds upstream test_mod_layout.py's images (FINAL FANTASY VIII's Math.nro shape, an NSO with MOD0 in text and DT_RELR,
//! the .eh_frame / LSDA variant, a module that already fits) and test_exl_mod.py's module with a raw .eh_frame, hand-made edge and error cases, and 120 fuzzed variants
//! (instructions of the function region, relocation addends, symbol values, dynamic tags, MOD0 offsets), each with the image SHA-256, the segments, D and the notes the
//! Python gave, or its error message.
//! No game files are needed: nothing is skipped.

use ibuilder_rewrite::layout::{relayout_module, shift_needed};
use sha2::{Digest, Sha256};
use std::path::Path;

fn dir() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/layout")
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn with_pokes(base: &[u8], pokes: &str) -> Vec<u8> {
    let mut b = base.to_vec();
    if pokes != "-" {
        for p in pokes.split(',') {
            let (o, w) = p.split_once('=').unwrap();
            let o = usize::from_str_radix(o.trim_start_matches("0x"), 16).unwrap();
            let w = u32::from_str_radix(w.trim_start_matches("0x"), 16).unwrap();
            b[o..o + 4].copy_from_slice(&w.to_le_bytes());
        }
    }
    b
}

#[test]
fn relayout_is_the_pythons_on_every_synthetic_case() {
    let manifest = std::fs::read_to_string(dir().join("manifest.tsv")).unwrap();
    let (mut moved, mut same, mut errors, mut bad) = (0, 0, 0, Vec::new());
    for row in manifest
        .lines()
        .filter(|l| !l.starts_with('#') && !l.is_empty())
    {
        let c: Vec<&str> = row.split('\t').collect();
        let (name, base, pokes) = (c[0], c[1], c[2]);
        let raw = with_pokes(
            &std::fs::read(dir().join(format!("base.{base}.bin"))).unwrap(),
            pokes,
        );
        let got = ibuilder_nso::load(&raw, name)
            .map_err(|e| format!("load: {}", e.0))
            .and_then(relayout_module);
        match (c[3], got) {
            ("error", Err(e)) if e == c[4] => errors += 1,
            ("crash", Err(_)) => errors += 1,
            (d, Ok((m, gd, notes))) if d != "error" && d != "crash" => {
                let seg = m
                    .segments
                    .iter()
                    .map(|(o, s)| format!("{o:#x}+{s:#x}"))
                    .collect::<Vec<_>>()
                    .join(" ");
                let n = if notes.is_empty() {
                    "-".to_string()
                } else {
                    notes.join("; ")
                };
                let want = (c[3], c[4], c[5], c[6]);
                let have = (format!("{gd:#x}"), seg, hex(&Sha256::digest(&m.image)), n);
                if (
                    have.0.as_str(),
                    have.1.as_str(),
                    have.2.as_str(),
                    have.3.as_str(),
                ) == want
                {
                    if gd == 0 { same += 1 } else { moved += 1 }
                } else {
                    bad.push(format!("{name}: Python {want:?}, Rust {have:?}"));
                }
            }
            (want, got) => bad.push(format!(
                "{name}: Python {want} {:?}, Rust {:?}",
                c.get(4),
                got.map(|(_, d, n)| (d, n))
            )),
        }
    }
    assert!(
        bad.is_empty(),
        "{} cases differ:\n  {}",
        bad.len(),
        bad.join("\n  ")
    );
    assert!(
        moved >= 120 && same >= 1 && errors >= 5,
        "moved {moved}, unchanged {same}, errors {errors}"
    );
    println!("{moved} moved, {same} unchanged, {errors} stopped: all as the Python");
}

#[test]
fn a_moved_module_reloads_as_it_is_and_needs_no_second_move() {
    let raw = std::fs::read(dir().join("base.math.bin")).unwrap();
    let m = ibuilder_nso::load(&raw, "Math").unwrap();
    let (out, d, _) = relayout_module(m).unwrap();
    assert_eq!(d, 0x2000);
    assert_eq!(
        out.segments,
        [(0, 0x1000), (0x1000, 0x3000), (0x4000, 0x1000)]
    );
    assert!(
        out.image[0x2000..0x4000].iter().all(|&b| b == 0),
        "the gap is zero"
    );
    // the embedded NRO header stays consistent: the image loads to the same module
    let again = ibuilder_nso::load(&out.image, "Math").unwrap();
    assert_eq!((again.segments, &again.image), (out.segments, &out.image));
    assert_eq!(relayout_module(again).unwrap().1, 0);
}

/// upstream test_exl_mod.py's `test_mod_layout_updates_raw_eh_frame_without_hdr`: MOD0 of a devkitA64 module points both of its `.eh_frame_hdr` fields at `.eh_frame`
#[test]
fn a_raw_eh_frame_without_a_header_follows_the_data() {
    let raw = std::fs::read(dir().join("base.raw-eh.bin")).unwrap();
    let m = ibuilder_nso::load(&raw, "subsdk9").unwrap();
    // the CIE's personality pointer, from read-only data that stays (0x1300 + ...) to the slot at 0x2200
    let personality = |image: &[u8]| i32::from_le_bytes(*image[0x1312..].first_chunk().unwrap());
    let before = personality(&m.image);
    let (out, d, _) = relayout_module(m).unwrap();
    assert_eq!(d, 0x2000);
    assert_eq!(
        (before, personality(&out.image)),
        (0x2200 - 0x1312, 0x4200 - 0x1312)
    );
}

#[test]
fn the_shift_is_whole_pages_up_to_the_code_s_16k_page() {
    assert_eq!(shift_needed(0x1000, 0x2000), 0x2000);
    assert_eq!(shift_needed(0x1000, 0x3000), 0x1000);
    assert_eq!(shift_needed(0x1000, 0x4000), 0);
    assert_eq!(shift_needed(0x11000, 0x12000), 0x2000);
    assert_eq!(shift_needed(0x4000, 0x4000), 0);
    assert_eq!(shift_needed(0x4001, 0x5000), 0x3000);
}

#[test]
fn a_module_that_fits_is_returned_untouched() {
    let raw = std::fs::read(dir().join("base.fitting.bin")).unwrap();
    let m = ibuilder_nso::load(&raw, "ok").unwrap();
    let (image, segments) = (m.image.clone(), m.segments);
    let (out, d, notes) = relayout_module(m).unwrap();
    assert_eq!((d, notes.len()), (0, 0));
    assert_eq!((out.image, out.segments), (image, segments));
}

/// the whole rewrite of a moved module (patched.bin, fixups.tsv, sites.tsv, gates.tsv, cuts.tsv, obs.tsv, changed.tsv and what it printed) against the engine's
/// patch_nso.py with mod_layout.py called after the load, as upstream does (`rewrite.tsv`, tools/layoutcases.py --rewrite-oracle)
#[test]
fn the_rewrite_of_a_moved_module_is_the_pythons() {
    use ibuilder_rewrite::{Options, rewrite};
    use std::collections::BTreeMap;
    let manifest = std::fs::read_to_string(dir().join("manifest.tsv")).unwrap();
    let inputs: BTreeMap<&str, (&str, &str)> = manifest
        .lines()
        .filter(|l| !l.starts_with('#') && !l.is_empty())
        .map(|l| {
            let c: Vec<&str> = l.split('\t').collect();
            (c[0], (c[1], c[2]))
        })
        .collect();
    let oracle = std::fs::read_to_string(dir().join("rewrite.tsv")).unwrap();
    let mut want: BTreeMap<&str, BTreeMap<&str, &str>> = BTreeMap::new();
    for l in oracle
        .lines()
        .filter(|l| !l.starts_with('#') && !l.is_empty())
    {
        let c: Vec<&str> = l.splitn(3, '\t').collect();
        want.entry(c[0]).or_default().insert(c[1], c[2]);
    }
    let sha = |b: &[u8]| hex(&Sha256::digest(b));
    let (mut same, mut stopped) = (0, 0);
    for (name, files) in &want {
        let (base, pokes) = inputs[name];
        let raw = with_pokes(
            &std::fs::read(dir().join(format!("base.{base}.bin"))).unwrap(),
            pokes,
        );
        let opts = Options {
            workers: 2,
            ..Default::default()
        };
        match (files.get("error"), rewrite(&raw, name, "nro0", &opts)) {
            (Some(line), Err(e)) => {
                if line.starts_with("[RED]") {
                    assert_eq!(
                        &e.msg, line,
                        "{name}: the message differs from the Python's"
                    );
                }
                stopped += 1;
            }
            (None, Ok(r)) => {
                let mut got: BTreeMap<&str, String> = BTreeMap::new();
                got.insert("stdout", sha(format!("{}\n", r.log.join("\n")).as_bytes()));
                let mut bin = Vec::new();
                r.write_patched(&mut bin).unwrap();
                got.insert("patched.bin", sha(&bin));
                for (k, v) in [
                    ("fixups.tsv", &r.fixups),
                    ("sites.tsv", &r.sites),
                    ("gates.tsv", &r.gates),
                    ("cuts.tsv", &r.cuts),
                    ("obs.tsv", &r.obs),
                    ("changed.tsv", &r.changed),
                ] {
                    got.insert(k, sha(v.as_bytes()));
                }
                if let Some(m) = &r.match_tsv {
                    got.insert("match.tsv", sha(m.as_bytes()));
                }
                let want: BTreeMap<&str, String> =
                    files.iter().map(|(k, v)| (*k, v.to_string())).collect();
                assert_eq!(got, want, "{name}: the rewrite differs from the Python's");
                same += 1;
            }
            (w, g) => panic!(
                "{name}: the Python {:?}, the Rust {:?}",
                w,
                g.map(|_| "finished").map_err(|e| e.msg)
            ),
        }
    }
    assert!(
        same >= 30 && stopped >= 5,
        "{same} rewrites, {stopped} stops"
    );
    println!(
        "{same} rewrites of moved modules identical to the Python's, {stopped} stopped as it did"
    );
}

/// Where `with_lsda` puts its tables in Math.nro's read-only data, which does not move
const LSDA: usize = 0x1800;
/// The type info slot its type table points at, in the data that moves
const SLOT: u64 = 0x2100;

/// base.math.bin with a function that catches C++ exceptions: an `.eh_frame` whose CIE names a personality, and an LSDA with the type table
/// encoding `tte`. The actions name type 1 (through a chain), 2 (a null entry, `catch (...)`), 4 (an entry that stays in read-only data) and,
/// only in an exception specification, 3. Returns the module and the offset of the type table's end (the personality's `TType` base).
fn with_lsda(tte: u8) -> (Vec<u8>, usize) {
    let mut m = std::fs::read(dir().join("base.math.bin")).unwrap();
    let (hdr, frame, func) = (0x1600usize, 0x1700usize, 0x80i64);
    let put = |m: &mut Vec<u8>, at: usize, b: &[u8]| m[at..at + b.len()].copy_from_slice(b);
    let rel = |to: i64, at: usize| (to - at as i64) as i32;
    put(&mut m, hdr, &[1, 0x1b, 0x0b, 0xff]);
    put(&mut m, hdr + 4, &rel(frame as i64, hdr + 4).to_le_bytes());
    put(&mut m, hdr + 8, &1i32.to_le_bytes());
    // CIE: "zPLR", code and data alignment, return register, then personality, LSDA and FDE pointer encodings
    put(&mut m, frame, &[24, 0, 0, 0, 0, 0, 0, 0]);
    put(&mut m, frame + 8, b"\x01zPLR\0\x04\x78\x1e\x07\x1b");
    put(&mut m, frame + 19, &rel(func, frame + 19).to_le_bytes());
    put(&mut m, frame + 23, &[0x1b, 0x1b]);
    // the FDE and the terminator
    let fde = frame + 28;
    put(&mut m, fde, &20u32.to_le_bytes());
    put(&mut m, fde + 4, &((fde + 4 - frame) as u32).to_le_bytes());
    put(&mut m, fde + 8, &rel(func, fde + 8).to_le_bytes());
    put(&mut m, fde + 12, &24u32.to_le_bytes());
    put(&mut m, fde + 16, &[4]);
    put(&mut m, fde + 17, &rel(LSDA as i64, fde + 17).to_le_bytes());
    put(&mut m, fde + 24, &[0; 4]);
    // call sites (start, length, landing pad, 1 + offset of the action): none of them names types 1 or 3 directly
    let calls = [0u8, 4, 16, 3, 4, 4, 16, 5, 8, 4, 20, 9, 12, 4, 0, 0];
    // actions (type filter, offset of the next from its own field): [0] type 1; [2] type 2 then [0]; [4] specification -1; [8] type 4
    let actions = [1u8, 0, 2, 0x7d, 0x7f, 0, 0, 0, 4, 0];
    let table = 0x40; // the type table's end, from the LSDA
    let after_offset = 3; // lpstart, encoding, one byte of offset
    let mut lsda = vec![
        0xff,
        tte,
        (table - after_offset) as u8,
        0x01,
        calls.len() as u8,
    ];
    lsda.extend_from_slice(&calls);
    lsda.extend_from_slice(&actions);
    put(&mut m, LSDA, &lsda);
    let base = LSDA + table;
    for (index, target) in [(1u64, SLOT), (3, SLOT + 8), (4, 0x1500)] {
        let at = base - 4 * index as usize;
        put(&mut m, at, &rel(target as i64, at).to_le_bytes());
    }
    // the specification list: type 3, then its end
    put(&mut m, base, &[3, 0]);
    (m, base)
}

fn moved(raw: &[u8]) -> Result<(Vec<u8>, u64), String> {
    let module = ibuilder_nso::load(raw, "Math").map_err(|e| e.0)?;
    relayout_module(module).map(|(m, d, _)| (m.image, d))
}

/// The C++ personality reads a catch clause's type from the LSDA's type table, relative to the entry itself: an entry whose type info is in the
/// data that moves must move with it, or `catch (const T&)` reads another address.
#[test]
fn an_exception_type_table_follows_the_data_it_points_at() {
    // indirect | pcrel | sdata4, what compilers give position independent code, and pcrel | sdata4
    for tte in [0x9b, 0x1b] {
        let (raw, base) = with_lsda(tte);
        let (image, d) = moved(&raw).unwrap();
        assert_eq!(d, 0x2000);
        let entry =
            |img: &[u8], at: usize| i32::from_le_bytes(img[at..at + 4].try_into().unwrap()) as i64;
        let target = |at: usize| (at as i64 + entry(&image, at)) as u64;
        assert_eq!(
            target(base - 4),
            SLOT + d,
            "type 1, reached through a chain"
        );
        assert_eq!(entry(&image, base - 8), 0, "catch (...) stays null");
        assert_eq!(
            target(base - 12),
            SLOT + 8 + d,
            "type 3, only in a specification"
        );
        assert_eq!(target(base - 16), 0x1500, "a type info that does not move");
        let mut want = raw[LSDA..base + 2].to_vec();
        for at in [base - 4, base - 12] {
            want[at - LSDA..at - LSDA + 4].copy_from_slice(&image[at..at + 4]);
        }
        assert_eq!(
            &image[LSDA..base + 2],
            &want[..],
            "nothing else of the LSDA changes"
        );
    }
    // no type table, or absolute entries (which relocations move): the LSDA is left as it is
    for tte in [0xff, 0x00, 0x80] {
        let (mut raw, base) = with_lsda(tte);
        if tte == 0xff {
            // without a type table the encoding is followed by the call site encoding
            raw.copy_within(LSDA + 3..LSDA + 40, LSDA + 2);
        }
        let (image, _) = moved(&raw).unwrap();
        assert_eq!(&image[LSDA..base + 2], &raw[LSDA..base + 2], "{tte:#x}");
    }
}

/// A type table the move cannot rewrite stops it, by name, rather than leave a module whose `catch` reads elsewhere.
#[test]
fn a_type_table_of_an_encoding_that_is_not_read_is_refused() {
    // datarel | sdata4, pcrel | sdata2, funcrel | sdata4
    for tte in [0x3b, 0x1a, 0x4b] {
        let (raw, _) = with_lsda(tte);
        let e = moved(&raw).unwrap_err();
        assert!(e.contains("type table encoding"), "{tte:#x}: {e}");
    }
    // a filter past the table's start would be read in the actions
    let (mut raw, _) = with_lsda(0x9b);
    // the fifth action's filter
    let last = LSDA + 5 + 16 + 8;
    assert_eq!(raw[last], 4);
    raw[last] = 0x3f;
    let e = moved(&raw).unwrap_err();
    assert!(e.contains("type table"), "{e}");
}
