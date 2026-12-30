//! Format readers that are data (`src/readers.rs`, crate `ibuilder-readers`): built-in readers written again in the language (`tests/readers/*.ibr`) give the same shaders, byte for byte, as
//! the Rust ones, on whole containers and on damaged ones; and a split that uses them writes the same package as the built-in reader does.

use crate::common::copy_dir;
use ibuilder_readers::Reader;
use ibuilder_shadersplit::error::Failure;
use ibuilder_shadersplit::readers::{Readers, SINGLE, TAG, Verdict, judge, judge_row, try_file};
use ibuilder_shadersplit::scan_types::Shader;
use ibuilder_shadersplit::source::MemSource;
use ibuilder_shadersplit::{Carve, NoGate, Ruzstd, SplitOptions, SplitStats, split};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

fn data(p: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join(p)
}

fn text(name: &str) -> String {
    std::fs::read_to_string(data(&format!("readers/{name}.ibr"))).unwrap()
}

fn reader(name: &str) -> Reader {
    Reader::parse(&text(name)).unwrap_or_else(|e| panic!("{name}.ibr: {e}"))
}

/// a shader as a built-in reader would label it
fn plain(s: &str, reader: &str) -> String {
    s.replace(&format!("{TAG}{reader}"), "")
        .replace(SINGLE, "")
        // the Liquid reader names a shader by its archive's data file, a reader by the file it opened: the index
        .replace("/liq.idx/", "/liq.dat/")
}

fn ota(r: &Reader, rel: &str, d: &[u8]) -> Result<Vec<Shader>, String> {
    let v = try_file(r, rel, &MemSource(d), &[], &|_| {})?.unwrap_or_default();
    Ok(v.into_iter()
        .map(|mut s| {
            s.label = plain(&s.label, r.name());
            s
        })
        .collect())
}

type BuiltIn = fn(&[u8], &str) -> Result<Vec<Shader>, Failure>;

fn vbf(d: &[u8], label: &str) -> Result<Vec<Shader>, Failure> {
    use ibuilder_shadersplit::vbf;
    let src = MemSource(d);
    let mut out = Vec::new();
    for e in vbf::entries(&src).map_err(Failure::Red)? {
        if vbf::wanted(&e.0) {
            let m = vbf::read(&src, &e).map_err(Failure::Red)?;
            out.extend(ibuilder_shadersplit::nvn::phyre_shaders(
                &m,
                &format!("{label}/{}", e.0),
            )?);
        }
    }
    Ok(out)
}

const G: &str = "data/games/";

/// the reader, the Rust function it copies, containers of the crate's test games
const PAIRS: [(&str, BuiltIn, &[&str]); 7] = [
    (
        "bpak",
        |d, l| ibuilder_shadersplit::bpak::bpak_shaders(&MemSource(d), l),
        &["sync154-archives1/RomFS/Data/sh.bpak"],
    ),
    (
        "hvp",
        |d, l| ibuilder_shadersplit::hvp::hvp_shaders(&MemSource(d), l),
        &["sync154-archives1/RomFS/Data/fx.hvp"],
    ),
    (
        "sharc",
        ibuilder_shadersplit::sharc::sharc_shaders,
        &[
            "rest-sharc/RomFS/Data/shared/shader_switch.sharc",
            "rest-sharc/RomFS/Data/v10.sharc",
            "rest-sharc/RomFS/Data/cut.sharc",
            "rest-sharc/RomFS/Data/corrupt.sharc",
            "rest-sharc/RomFS/Data/short.sharc",
            "rest-sharc/RomFS/Data/props.sharc",
        ],
    ),
    (
        "ttarch2",
        ibuilder_shadersplit::telltale::ttarch2_shaders,
        &[
            "rest-telltale/RomFS/Data/SM3_nx_Shaders.ttarch2",
            "rest-telltale/RomFS/Data/Textures.ttarch2",
            "rest-telltale/RomFS/Data/Patch.ttarch2",
            "rest-telltale/RomFS/Data/Bad.ttarch2",
            "rest-telltale/RomFS/Data/Cut.ttarch2",
        ],
    ),
    (
        "vbf",
        vbf,
        &[
            "rest-vbf-zip-play/RomFS/Data/ffx.vbf",
            "rest-vbf-zip-play/RomFS/Data/bad.vbf",
        ],
    ),
    ("cpck", ibuilder_shadersplit::cpck::cpck_shaders, &[]),
    (
        "pak2",
        ibuilder_shadersplit::pak2::pak2_shaders,
        &["sync153-packs/RomFS/Data/overhead.pak2"],
    ),
];

/// The same shaders, in the same order: labels, stages, control sections, code. Else where they part (not the bytes: they are kilobytes). A reader's label has no control character: a name
/// damaged into one is shown with `?`.
fn alike(want: &[Shader], got: &[Shader]) -> Result<(), String> {
    if want.len() != got.len() {
        return Err(format!("{} shaders, not {}", got.len(), want.len()));
    }
    for (a, b) in want.iter().zip(got) {
        let label: String = a
            .label
            .chars()
            .map(|c| if c.is_control() { '?' } else { c })
            .collect();
        if label != b.label || a.st != b.st || a.ctl != b.ctl || a.code != b.code {
            return Err(format!("{:?} is not {:?}", b.label, a.label));
        }
    }
    Ok(())
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

/// a CPCK of `n` compressed and stored entries around the shaders of another container
fn cpck(shaders: &[Shader]) -> Vec<u8> {
    let mut d = b"CPCK\x0a\0\0\0".to_vec();
    d.resize(16, 0);
    let mut dir = Vec::new();
    for (i, s) in shaders.iter().enumerate() {
        let raw = [b"   header   ".as_slice(), &s.code, &s.ctl].concat();
        let (body, packed) = if i % 3 == 2 {
            (raw, 0)
        } else {
            let mut b = (raw.len() as u32).to_le_bytes().to_vec();
            b.extend(lzss(&raw));
            (b, 1u32 << 31)
        };
        for w in [
            0x1000 + i as u32,
            body.len() as u32 | packed,
            d.len() as u32,
        ] {
            dir.extend_from_slice(&w.to_le_bytes());
        }
        d.extend(body);
    }
    d[8..12].copy_from_slice(&(shaders.len() as u32).to_le_bytes());
    let at = d.len() as u32;
    d[12..16].copy_from_slice(&at.to_le_bytes());
    d.extend(dir);
    d
}

/// the encoder of CryEngine's LZSS (`cpck::cry_lzss`): the longest match in the window, spaces before the start with it
fn lzss(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let hist = [vec![b' '; 4096], raw.to_vec()].concat();
    let (mut p, mut flag, mut bit) = (4096usize, 0usize, 8);
    while p < hist.len() {
        if bit == 8 {
            flag = out.len();
            out.push(0u8);
            bit = 0;
        }
        let (mut best, mut back) = (0, 0);
        for b in 1..=4096usize {
            let n = (0..18.min(hist.len() - p))
                .take_while(|&k| hist[p + k - b] == hist[p + k])
                .count();
            if n > best {
                (best, back) = (n, b);
            }
            if best == 18 {
                break;
            }
        }
        if best >= 3 {
            let ring = p - 4096 + 4078;
            let place = (ring + 8192 - back) & 4095;
            out.push(place as u8);
            out.push(((place >> 4) & 0xf0) as u8 | (best - 3) as u8);
            p += best;
        } else {
            out[flag] |= 1 << bit;
            out.push(hist[p]);
            p += 1;
        }
        bit += 1;
    }
    out
}

fn containers(name: &str, files: &[&str]) -> Vec<(String, Vec<u8>)> {
    if name == "cpck" {
        let hvp = std::fs::read(data(&format!("{G}{}", PAIRS[1].2[0]))).unwrap();
        let mut s = PAIRS[1].1(&hvp, "x").unwrap();
        let bpak = std::fs::read(data(&format!("{G}{}", PAIRS[0].2[0]))).unwrap();
        s.extend(PAIRS[0].1(&bpak, "x").unwrap());
        assert!(s.len() >= 3);
        return vec![("made.fxcb".into(), cpck(&s))];
    }
    files
        .iter()
        .map(|f| {
            (
                f.to_string(),
                std::fs::read(data(&format!("{G}{f}"))).unwrap(),
            )
        })
        .collect()
}

#[test]
fn a_reader_written_again_gives_the_same_bytes() {
    for (name, built_in, files) in PAIRS {
        let r = reader(name);
        let mut shaders = 0;
        for (f, d) in containers(name, files) {
            assert!(r.matches(&f, &d.as_slice()), "{name}: {f}");
            let want = built_in(&d, &format!("/{f}"));
            let got = ota(&r, &f, &d);
            match (&want, &got) {
                (Ok(a), Ok(b)) => alike(a, b).unwrap_or_else(|e| panic!("{name}: {f}: {e}")),
                (Err(_), Err(_)) => {}
                (a, b) => panic!(
                    "{name}: {f}: {:?} / {:?}",
                    a.as_ref().err(),
                    b.as_ref().err()
                ),
            }
            shaders += got.map_or(0, |v| v.len());
        }
        assert!(shaders > 0, "{name}");
    }
}

/// The app's own LZSS and the one a reader writes in the language give the same bytes, and refuse the same cut streams
#[test]
fn the_codec_and_a_reader_s_own_decompressor_agree() {
    let own = reader("cpck");
    let native =
        Reader::parse(&text("cpck").replace("lzss(d[4..], ", "unpack(\"lzss\", d[4..], ")).unwrap();
    assert_ne!(own.digest(), native.digest());
    for (f, d) in containers("cpck", &[]) {
        let (a, b) = (ota(&own, &f, &d), ota(&native, &f, &d));
        match (a, b) {
            (Ok(a), Ok(b)) => alike(&a, &b).unwrap_or_else(|e| panic!("{f}: {e}")),
            (a, b) => assert_eq!(a.is_err(), b.is_err(), "{f}"),
        }
    }
}

/// Damaged containers: the same shaders, or both refuse. (A whole file is refused by one error in both, so a disagreement would show.)
#[test]
fn a_reader_written_again_refuses_what_the_built_in_one_refuses() {
    let mut rng = Rng(0x00c0_ffee_1234_5678);
    for (name, built_in, files) in PAIRS {
        let r = reader(name);
        let (mut same, mut refused) = (0, 0);
        let mut odd: Vec<String> = Vec::new();
        for (f, d) in containers(name, files) {
            if built_in(&d, "/x").is_err() {
                continue;
            }
            for _ in 0..300 {
                let mut m = d.clone();
                for _ in 0..1 + rng.below(3) {
                    // the headers and tables more often than the data
                    let n = if rng.below(2) == 0 {
                        m.len()
                    } else {
                        256.min(m.len())
                    };
                    let at = if rng.below(3) == 0 {
                        m.len() - 1 - rng.below(n)
                    } else {
                        rng.below(n)
                    };
                    m[at] = match rng.below(4) {
                        0 => 0,
                        1 => 0xff,
                        2 => m[at] ^ (1 << rng.below(8)),
                        _ => rng.next() as u8,
                    };
                }
                if rng.below(8) == 0 {
                    m.truncate(rng.below(m.len()));
                }
                if !r.matches(&f, &m.as_slice()) {
                    continue;
                }
                // (the HVP reader subtracts an offset past the end, which only a debug build stops at)
                let label = format!("/{f}");
                let want = std::panic::catch_unwind(|| built_in(&m, &label))
                    .unwrap_or_else(|_| Err(Failure::Red("panic".into())));
                match (want, ota(&r, &f, &m)) {
                    (Ok(a), Ok(b)) => {
                        alike(&a, &b).unwrap_or_else(|e| panic!("{name}: {f}: {e}"));
                        same += 1;
                    }
                    (Err(_), Err(_)) => refused += 1,
                    (a, b) => {
                        odd.push(format!(
                            "{f}: {:?} / {:?}",
                            a.map(|v| v.len()),
                            b.map(|v| v.len())
                        ));
                    }
                }
            }
        }
        println!(
            "{name}: {same} damaged copies read alike, {refused} refused by both, {} not",
            odd.len()
        );
        assert!(odd.is_empty(), "{name}: {odd:#?}");
        assert!(same > 10 && refused > 10, "{name}: {same} {refused}");
    }
}

// ---- whole splits -----------------------------------------------------------------------------------------------------------------------

/// a folder of this test, removed at the end
struct Temp(PathBuf);
impl Temp {
    fn new(name: &str) -> Temp {
        let p =
            std::env::temp_dir().join(format!("ibuilder-readers-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Temp(p)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// what a split wrote and said
#[derive(Debug, PartialEq, Eq)]
struct Out {
    files: Vec<(String, Vec<u8>)>,
    record: String,
    log: Vec<String>,
    reused: usize,
    ran: usize,
}

fn run(game: &Path, readers: Option<&Readers>, memo: Option<&Path>) -> Out {
    try_run(game, readers, memo).unwrap_or_else(|e| panic!("{}: {e}", game.display()))
}

fn try_run(game: &Path, readers: Option<&Readers>, memo: Option<&Path>) -> Result<Out, String> {
    let out = Temp::new(&format!(
        "out-{}-{}",
        game.file_name().unwrap().to_string_lossy(),
        std::thread::current()
            .name()
            .unwrap_or("x")
            .replace(':', "_")
    ));
    let (pkg, tables, record) = (
        out.0.join("pkg"),
        out.0.join("tables"),
        out.0.join("record"),
    );
    let (romfs, main, prof) = (game.join("RomFS"), game.join("main"), game.join("profile"));
    let mut o = SplitOptions::single(&romfs, &main, &pkg, &tables, &prof, "0100TESTTEST0000");
    let oodle = ibuilder_shadersplit::BuiltinOodle::new();
    o.oodle = Some(&oodle);
    o.jobs = 3;
    o.carve = Carve::Off;
    o.record = Some(&record);
    o.memo_dir = memo;
    o.readers = readers;
    let log = Mutex::new(Vec::new());
    let r = split(&o, &Ruzstd, &NoGate, &|l| {
        log.lock().unwrap().push(l.to_string())
    });
    let st: SplitStats = r.map_err(|e| e.to_string())?;
    let mut files = Vec::new();
    for d in [&pkg, &tables] {
        for e in std::fs::read_dir(d).unwrap() {
            let e = e.unwrap();
            files.push((
                e.file_name().to_string_lossy().into_owned(),
                std::fs::read(e.path()).unwrap(),
            ));
        }
    }
    files.sort();
    let mut log = log.into_inner().unwrap();
    log.sort(); // the threads' lines come in any order
    Ok(Out {
        files,
        record: std::fs::read_to_string(&record).unwrap(),
        log,
        reused: st.jobs_reused,
        ran: st.jobs_ran,
    })
}

const ALL: [&str; 8] = [
    "bpak", "hvp", "sharc", "ttarch2", "vbf", "cpck", "pak2", "liquid",
];

/// Every synthetic game of the crate that splits: with eight readers installed that none of them needs, the package, the tables, the record and the log are the ones without
#[test]
fn a_game_that_needs_no_reader_keeps_every_byte() {
    let set = Readers::new(ALL.iter().map(|n| reader(n)));
    let mut games: Vec<PathBuf> = std::fs::read_dir(data(G))
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    games.sort();
    let mut n = 0;
    for g in games {
        if !g.join("RomFS").is_dir() {
            continue;
        }
        let (bare, with) = (try_run(&g, None, None), try_run(&g, Some(&set), None));
        match (&bare, &with) {
            (Ok(a), Ok(b)) => {
                assert_eq!((&a.record, &a.log), (&b.record, &b.log), "{}", g.display());
                assert!(a == b, "{}", g.display());
                n += 1;
            }
            (Err(a), Err(b)) => assert_eq!(a, b),
            _ => panic!("{}: {:?} / {:?}", g.display(), bare.err(), with.err()),
        }
    }
    assert!(n > 40, "{n}");
}

/// The games of the containers, their magics changed so that no built-in reader knows them, read by the same readers told of the new magic: the package is the built-in reader's, byte for
/// byte, and so are the tables but for the source column's mark
#[test]
fn a_split_through_readers_writes_the_built_in_package() {
    // game, reader, the files that change, the bytes and what they become (in the file and in the reader's text)
    #[allow(clippy::type_complexity)] // one table, read here
    let cases: [(&str, &str, &[&str], (&[u8], &[u8]), (&str, &str)); 6] = [
        (
            "sync154-archives1",
            "bpak",
            &["Data/sh.bpak"],
            (b"BPAK", b"BPAX"),
            ("\"BPAK", "\"BPAX"),
        ),
        (
            "sync154-archives1",
            "hvp",
            &["Data/fx.hvp"],
            (b"\0\0\x06\0", b"\0\0\x07\0"),
            ("\"\\0\\0\\x06", "\"\\0\\0\\x07"),
        ),
        (
            "rest-sharc",
            "sharc",
            &[
                "Data/v10.sharc",
                "Data/cut.sharc",
                "Data/corrupt.sharc",
                "Data/short.sharc",
                "Data/props.sharc",
                "Data/shared/shader_switch.sharc",
            ],
            (b"RAHS", b"RAHT"),
            ("\"RAHS\"", "\"RAHT\""),
        ),
        (
            "rest-vbf-zip-play",
            "vbf",
            &["Data/ffx.vbf", "Data/bad.vbf"],
            (b"SRYK", b"SRYL"),
            ("\"SRYK\"", "\"SRYL\""),
        ),
        (
            "sync153-packs",
            "pak2",
            &["Data/overhead.pak2"],
            (b"PAK2", b"PAQ2"),
            ("\"PAK2", "\"PAQ2"),
        ),
        (
            "sync154-archives2",
            "liquid",
            &["Data/liq.idx", "Data/liq.str"],
            (b"\0\x05\x02", b"\0\x05\x09"),
            ("\\x02\"", "\\x09\""),
        ),
    ];
    for (game, name, files, (was, now), (t_was, t_now)) in cases {
        let from = data(&format!("{G}{game}"));
        let t = Temp::new(&format!("{game}-{name}"));
        let g = t.0.join("game");
        copy_dir(&from, &g);
        for f in files {
            let p = g.join("RomFS").join(f);
            let mut d = std::fs::read(&p).unwrap();
            assert!(d.starts_with(was), "{f}");
            d[..now.len()].copy_from_slice(now);
            std::fs::write(&p, d).unwrap();
        }
        let set = Readers::new([Reader::parse(&text(name).replace(t_was, t_now)).unwrap()]);
        let want = run(&from, None, None);
        let blind = run(&g, None, None);
        let got = run(&g, Some(&set), None);
        assert_ne!(want.files, blind.files, "{name}: nothing to find");
        let plain_map = |o: &Out| -> Vec<String> {
            let map = &o.files.iter().find(|f| f.0 == "shader_map.tsv").unwrap().1;
            String::from_utf8_lossy(map)
                .lines()
                .filter(|l| !l.starts_with('#'))
                .map(|l| plain(l, name))
                .collect()
        };
        if name == "pak2" {
            // two of its members are stored: the blind search of an unknown file finds those by itself, under another label, so the records are in another order; they are the same ones
            let keys = |o: &Out| -> std::collections::BTreeSet<String> {
                let rows = plain_map(o);
                rows.iter()
                    .map(|l| l.split('\t').skip(2).take(2).collect::<Vec<_>>().join(" "))
                    .collect()
            };
            assert_eq!(keys(&want), keys(&got));
            assert!(keys(&blind).len() < keys(&got).len());
            continue;
        }
        assert_eq!(plain_map(&want), plain_map(&got), "{name}");
        let others = |o: &Out| -> Vec<(String, Vec<u8>)> {
            o.files
                .iter()
                .filter(|f| f.0 != "shader_map.tsv")
                .cloned()
                .collect()
        };
        assert_eq!(others(&want).len(), others(&got).len());
        for (a, b) in others(&want).iter().zip(&others(&got)) {
            if name == "hvp" && a.0 == "shader_pairs.tsv" {
                // the built-in HVP reader leaves its vertex shaders without the pixel shaders they may be drawn with; a reader's get them (`SINGLE_STAGE`), for the vertex outputs' padding only
                let (a, b) = (String::from_utf8_lossy(&a.1), String::from_utf8_lossy(&b.1));
                assert!(b.contains("# cover") && a.lines().all(|l| b.contains(l)));
                continue;
            }
            assert!(a == b, "{name}: {} is not {}", b.0, a.0);
        }
        // what the library remembers, and what it says of the readers installed later
        let id = set.iter().next().unwrap().id();
        // (a container whose members the app could not all read says they were offered to the readers)
        let got = Out {
            record: got.record.replace("ota\t+members ", "ota\t"),
            ..got
        };
        assert!(
            got.record.ends_with(&format!("\nota\t{id}\n")),
            "{name}: {}",
            got.record
        );
        // and nothing else in its record is new
        assert_eq!(got.record, format!("{}ota\t{id}\n", blind.record), "{name}");
        assert!(
            got.log
                .iter()
                .any(|l| l.contains("no built-in reader knows were read"))
        );
    }
}

#[test]
fn a_library_is_split_again_only_for_a_reader_it_needs() {
    let t = Temp::new("judge");
    let g = t.0.join("game");
    copy_dir(&data(&format!("{G}sync154-archives1")), &g);
    let p = g.join("RomFS/Data/sh.bpak");
    let mut d = std::fs::read(&p).unwrap();
    d[..4].copy_from_slice(b"BPAX");
    std::fs::write(&p, d).unwrap();
    let new = |rev: &str| {
        Reader::parse(
            &text("bpak")
                .replace("\"BPAK", "\"BPAX")
                .replace("bpak 1", rev),
        )
        .unwrap()
    };
    let row = |rec: &str, k: &str| {
        rec.lines()
            .find_map(|l| l.strip_prefix(k)?.strip_prefix('\t'))
            .map(str::to_string)
    };
    let files = || ibuilder_shadersplit::readers::game_files(&g.join("RomFS"), &[]);
    let never = || -> Result<Vec<_>, String> { panic!("the game's files are not looked at") };

    // split without any reader: its record lists the kind
    let old = run(&g, None, None).record;
    let unknown = row(&old, "unknown").unwrap();
    assert!(unknown.contains(".bpak#42504158"));
    assert_eq!(row(&old, "ota"), None);
    let none = Readers::default();
    assert_eq!(judge(&none, "", Some(&unknown), never), None);
    // the readers that can read none of its kinds: nothing to do, nothing to look at, nothing to write
    let others = Readers::new(["sharc", "vbf", "pak2"].map(reader));
    assert_eq!(judge(&others, "", Some(&unknown), never), None);
    // the one it lacks
    let set = Readers::new([new("bpak 1")]);
    assert_eq!(
        judge(&set, "", Some(&unknown), files).unwrap(),
        "split without format reader bpak (revision 1), which reads its file /Data/sh.bpak"
    );
    // no files at hand: asked again another time
    assert_eq!(judge(&set, "", Some(&unknown), || Err("gone".into())), None);
    // split again with it
    let rec = run(&g, Some(&set), None).record;
    let had = row(&rec, "ota").unwrap();
    assert_eq!(judge(&set, &had, Some(&unknown), never), None);
    // a comment is not a change; another revision is; a reader taken away is not
    let same =
        Readers::new([
            Reader::parse(&(text("bpak").replace("\"BPAK", "\"BPAX") + "\n# read\n")).unwrap(),
        ]);
    assert_eq!(judge(&same, &had, Some(&unknown), never), None);
    let two = Readers::new([new("bpak 2")]);
    assert_eq!(
        judge(&two, &had, Some(&unknown), never).unwrap(),
        "split with another version of format reader bpak (revision 2 now)"
    );
    assert_eq!(judge(&none, &had, Some(&unknown), never), None);
    assert_eq!(judge(&others, &had, Some(&unknown), never), None);
    // a reader whose kind is there but not its file
    let near =
        Reader::parse("ibr 1 reader near 1 \"Near\" match magic 0 \"BPAX\\x02\" stop").unwrap();
    let set = Readers::new([new("bpak 1"), near.clone()]);
    assert_eq!(judge(&set, &had, Some(&unknown), files), None);
    // the answer is a row to keep: the files are not opened again
    let seen = format!("{had} {}-", near.id());
    assert_eq!(
        judge_row(&set, &had, Some(&unknown), files),
        Verdict::Kept(seen.clone())
    );
    assert_eq!(
        judge_row(&set, &seen, Some(&unknown), never),
        Verdict::Current
    );
    // a split made with it installed writes the same row
    assert_eq!(
        row(&run(&g, Some(&set), None).record, "ota").as_deref(),
        Some(seen.as_str())
    );
    // and so does one that no reader ran in
    let only = Readers::new([near]);
    let seen = row(&run(&g, Some(&only), None).record, "ota").unwrap();
    assert_eq!(seen, format!("{}-", only.iter().next().unwrap().id()));
    assert_eq!(
        judge_row(&only, &seen, Some(&unknown), never),
        Verdict::Current
    );
    // another version of it is asked again, and the game is read for it if it recognises a file now
    let now =
        Readers::new([
            Reader::parse("ibr 1 reader near 2 \"Near\" match magic 0 \"BPAX\" stop").unwrap(),
        ]);
    assert_eq!(
        judge(&now, &seen, Some(&unknown), files).unwrap(),
        "split without format reader near (revision 2), which reads its file /Data/sh.bpak"
    );
    // a library from before the kinds were recorded: its files are looked at
    assert!(judge(&set, "", None, files).is_some());
}

/// A reader that recognises a file a planner of the split takes (one of a store's, here a Liquid archive's names) never runs on it: the record says so, or the game would be split for ever
#[test]
fn a_file_a_planner_took_is_not_asked_for_again() {
    let g = data(&format!("{G}sync154-archives2"));
    let set = Readers::new([Reader::parse(
        "ibr 1 reader names 1 \"Names\" match ext \".str\" fail \"never run\"",
    )
    .unwrap()]);
    let out = run(&g, Some(&set), None);
    let row = |k: &str| {
        out.record
            .lines()
            .find_map(|l| l.strip_prefix(k)?.strip_prefix('\t'))
            .unwrap()
            .to_string()
    };
    assert_eq!(row("ota"), format!("{}!", set.iter().next().unwrap().id()));
    let never = || -> Result<Vec<_>, String> { panic!("the game's files are not looked at") };
    assert_eq!(judge(&set, &row("ota"), Some(&row("unknown")), never), None);
    assert_eq!(out.files, run(&g, None, None).files);
}

#[test]
fn an_interrupted_split_keeps_the_jobs_of_the_readers_that_did_not_change() {
    let t = Temp::new("memo");
    let g = t.0.join("game");
    copy_dir(&data(&format!("{G}sync154-archives1")), &g);
    for (f, m) in [("sh.bpak", b"BPAX".as_slice()), ("fx.hvp", b"\0\0\x07\0")] {
        let p = g.join("RomFS/Data").join(f);
        let mut d = std::fs::read(&p).unwrap();
        d[..4].copy_from_slice(m);
        std::fs::write(&p, d).unwrap();
    }
    let hvp = Reader::parse(&text("hvp").replace("\\x06", "\\x07")).unwrap();
    let bpak = |rev: &str| {
        Reader::parse(
            &text("bpak")
                .replace("\"BPAK", "\"BPAX")
                .replace("bpak 1", rev),
        )
        .unwrap()
    };
    let memo = t.0.join("memo");
    let set = Readers::new([hvp.clone(), bpak("bpak 1")]);
    let one = run(&g, Some(&set), Some(&memo));
    assert_eq!(one.reused, 0);
    let again = run(&g, Some(&set), Some(&memo));
    assert_eq!((again.reused, again.ran), (one.ran, 0));
    assert_eq!(one.files, again.files);
    let set = Readers::new([hvp, bpak("bpak 2")]);
    let next = run(&g, Some(&set), Some(&memo));
    assert_eq!((next.reused, next.ran), (one.ran - 1, 1));
    assert_eq!(one.files, next.files);
    // the memo of a split without readers serves one with them, and the other way round
    let bare = run(&g, None, Some(&memo));
    assert_eq!((bare.reused, bare.ran), (one.ran - 2, 0));
}

/// A reader that refuses its file, loops, or finds a member that is another container
#[test]
fn a_reader_that_fails_costs_its_file_only_and_members_are_read_in_turn() {
    let t = Temp::new("nest");
    let g = t.0.join("game");
    copy_dir(&data(&format!("{G}sync154-archives1")), &g);
    let bpak = std::fs::read(g.join("RomFS/Data/sh.bpak")).unwrap();
    let mut inner = bpak.clone();
    inner[..4].copy_from_slice(b"BPAX");
    std::fs::remove_file(g.join("RomFS/Data/sh.bpak")).unwrap();
    // a box in a box around the archive, its name first
    let boxed = |name: &str, d: &[u8]| {
        [b"BOX!".as_slice(), &[name.len() as u8], name.as_bytes(), d].concat()
    };
    let two = boxed("in.box", &boxed("sh.bpax", &inner));
    std::fs::write(g.join("RomFS/Data/a.box"), &two).unwrap();
    std::fs::write(g.join("RomFS/Data/b.bad"), b"BAD!0123456789abcdef").unwrap();
    std::fs::write(g.join("RomFS/Data/c.loop"), b"LOOP0123456789abcdef").unwrap();
    // big enough for its loop to be shared: each share refuses it, it is one file all the same
    let mut big = b"PAR!".to_vec();
    big.resize(17 << 20, 0);
    std::fs::write(g.join("RomFS/Data/d.par"), big).unwrap();
    let set = Readers::new([
        Reader::parse("ibr 1 reader box 1 \"Box\" match magic 0 \"BOX!\" let n = file[4] scan file[5 + n..] as file[5..+n]").unwrap(),
        Reader::parse(&text("bpak").replace("\"BPAK", "\"BPAX")).unwrap(),
        Reader::parse("ibr 1 reader bad 1 \"Bad\" match magic 0 \"BAD!\" log \"here\" need u32(file, 1000) == 0").unwrap(),
        Reader::parse("ibr 1 reader loop 1 \"Loop\" match magic 0 \"LOOP\" while 1 { }").unwrap(),
        Reader::parse("ibr 1 reader par 1 \"Par\" match magic 0 \"PAR!\" need file[4] == 1 for i in 0..9 parallel { }").unwrap(),
    ]);
    let out = run(&g, Some(&set), None);
    let map = String::from_utf8(
        out.files
            .iter()
            .find(|f| f.0 == "shader_map.tsv")
            .unwrap()
            .1
            .clone(),
    )
    .unwrap();
    assert!(
        map.contains("/Data/a.box#OTA:box/in.box#OTA:box/sh.bpax#OTA:bpak#STAGE@#BPAK@"),
        "{map}"
    );
    for want in [
        "reader bad: /Data/b.bad#OTA:bad: here",
        "[RED] Data/b.bad: reader bad: line 1: 4 byte(s) at 0x3e8 lie outside the 0x14 there are (its shaders are left out)",
        "[RED] Data/c.loop: reader loop: line 1: the reader does too much work on this file (its shaders are left out)",
    ] {
        assert!(out.log.iter().any(|l| l == want), "{want}\n{:#?}", out.log);
    }
    assert!(
        (out.log.iter()).any(|l| l.starts_with("[RED] 3 file(s) could not be read")),
        "{:#?}",
        out.log
    );
    // the shaders of the archive are the ones the built-in reader gives
    let whole = run(&data(&format!("{G}sync154-archives1")), None, None);
    let keys = |o: &Out| -> Vec<String> {
        let map = &o.files.iter().find(|f| f.0 == "shader_map.tsv").unwrap().1;
        let mut v: Vec<String> = String::from_utf8_lossy(map)
            .lines()
            .filter(|l| !l.starts_with('#'))
            .filter_map(|l| Some(l.split('\t').nth(3)?.to_string()))
            .collect();
        v.sort();
        v
    };
    assert_eq!(keys(&whole), keys(&out));
}

/// A reader that never sees a file of the game, only the members another one hands to the app, is one of the game's readers all the same: another version of it reads the game again, and a
/// split that was interrupted does not take what the version before found in them
#[test]
fn a_reader_of_members_is_one_of_the_games_readers() {
    let t = Temp::new("members");
    let g = t.0.join("game");
    copy_dir(&data(&format!("{G}sync154-archives1")), &g);
    let from = g.join("RomFS/Data/sh.bpak");
    let inner = [&b"BPAX"[..], &std::fs::read(&from).unwrap()[4..]].concat();
    std::fs::remove_file(from).unwrap();
    std::fs::write(
        g.join("RomFS/Data/a.box"),
        [b"BOX!".as_slice(), &inner].concat(),
    )
    .unwrap();
    let bpak = |rev: &str| {
        let text = text("bpak").replace("\"BPAK", "\"BPAX");
        Reader::parse(&text.replace("bpak 1", rev)).unwrap()
    };
    let nothing =
        Reader::parse("ibr 1 reader bpak 1 \"First try\" match magic 0 \"BPAX\" stop").unwrap();
    let with = |inner: Reader| {
        Readers::new([
            Reader::parse(
                "ibr 1 reader box 1 \"Box\" match magic 0 \"BOX!\" scan file[4..] as \"sh.bpax\"",
            )
            .unwrap(),
            inner,
        ])
    };
    let (blind, set, memo) = (with(nothing), with(bpak("bpak 1")), t.0.join("memo"));
    let want = run(&g, Some(&set), None);
    let less = run(&g, Some(&blind), Some(&memo));
    assert!(want.files != less.files);
    let resumed = run(&g, Some(&set), Some(&memo));
    assert!(want.files == resumed.files);
    assert_eq!(resumed.ran, 1, "the box, and nothing else");

    let row = |k: &str| {
        (want.record.lines())
            .find_map(|l| l.strip_prefix(k)?.strip_prefix('\t'))
            .unwrap()
            .to_string()
    };
    let ids: Vec<String> = set.iter().map(|r| r.id()).collect();
    // `set` is by name: box, then bpak
    let ids_by_name = {
        let mut v = ids.clone();
        v.sort();
        v.join(" ")
    };
    assert_eq!(row("ota"), format!("+members {ids_by_name}"));
    let never = || -> Result<Vec<_>, String> { panic!("the game's files are not looked at") };
    let ask = |s: &Readers| judge(s, &row("ota"), Some(&row("unknown")), never);
    assert_eq!(ask(&set), None);
    assert_eq!(
        ask(&with(bpak("bpak 2"))).unwrap(),
        "split with another version of format reader bpak (revision 2 now)"
    );

    // the version that found nothing in the member is named all the same: its correction reads the game again
    let ota = |rec: &str| {
        (rec.lines())
            .find_map(|l| l.strip_prefix("ota\t"))
            .unwrap()
            .to_string()
    };
    assert_eq!(
        judge(&set, &ota(&less.record), Some(&row("unknown")), never).unwrap(),
        "split with another version of format reader bpak (revision 1 now)"
    );
    assert_eq!(
        judge(&blind, &ota(&less.record), Some(&row("unknown")), never),
        None
    );
    // the reader of members was not installed yet
    let alone = Readers::new(set.iter().filter(|r| r.name() == "box").cloned());
    let had = ota(&run(&g, Some(&alone), None).record);
    assert_eq!(
        had,
        format!("+members {}", alone.iter().next().unwrap().id())
    );
    assert_eq!(judge(&alone, &had, Some(&row("unknown")), never), None);
    assert_eq!(
        judge(&set, &had, Some(&row("unknown")), never).unwrap(),
        "split without format reader bpak (revision 1), which may read members of its containers"
    );
    // one more that reads none of them: read again once, then it is in the row
    let other =
        Reader::parse("ibr 1 reader other 1 \"Other\" match magic 0 \"OTHR\" stop").unwrap();
    let more = Readers::new(set.iter().cloned().chain([other.clone()]));
    assert!(judge(&more, &row("ota"), Some(&row("unknown")), never).is_some());
    let had = ota(&run(&g, Some(&more), None).record);
    assert!(had.contains(&format!("{}-", other.id())), "{had}");
    assert_eq!(judge(&more, &had, Some(&row("unknown")), never), None);
    // one taken away changes nothing
    assert_eq!(
        judge(&alone, &row("ota"), Some(&row("unknown")), never),
        None
    );
}

/// Of the readers that recognise a file, the row says which ran: the ones after the one that takes it did not
#[test]
fn a_reader_that_was_never_tried_is_not_named_as_one_that_ran() {
    let t = Temp::new("tried");
    let g = t.0.join("game");
    copy_dir(&data(&format!("{G}sync154-archives1")), &g);
    let p = g.join("RomFS/Data/sh.bpak");
    let mut d = std::fs::read(&p).unwrap();
    d[..4].copy_from_slice(b"BPAX");
    std::fs::write(&p, d).unwrap();
    let bpak = Reader::parse(&text("bpak").replace("\"BPAK", "\"BPAX")).unwrap();
    let small = |name: &str, does: &str| {
        Reader::parse(&format!(
            "ibr 1 reader {name} 1 \"{name}\" match magic 0 \"BPAX\" {does}"
        ))
        .unwrap()
    };
    let (skips, later) = (small("aa", "skip"), small("zz", "fail \"never run\""));
    let set = Readers::new([skips.clone(), bpak.clone(), later.clone()]);
    let memo = t.0.join("memo");
    let out = run(&g, Some(&set), Some(&memo));
    let row = |rec: &str, k: &str| {
        (rec.lines())
            .find_map(|l| l.strip_prefix(k)?.strip_prefix('\t'))
            .unwrap()
            .to_string()
    };
    let want = format!("{} {} {}!", skips.id(), bpak.id(), later.id());
    assert_eq!(row(&out.record, "ota"), want);
    // the memo of the job says it too
    let again = run(&g, Some(&set), Some(&memo));
    assert_eq!(again.ran, 0);
    assert_eq!(again.record, out.record);
    // a version of the one never run that no longer takes the file: nothing to read again
    let gone = Readers::new([Reader::parse(
        "ibr 1 reader zz 2 \"zz\" match magic 0 \"BPAX\" and ext \".zz\" stop",
    )
    .unwrap()]);
    let files = || ibuilder_shadersplit::readers::game_files(&g.join("RomFS"), &[]);
    assert_eq!(
        judge(&gone, &want, Some(&row(&out.record, "unknown")), files),
        None
    );
}

/// A shader a reader cuts wrongly, in a way only the package or the merge sees, is left out: it does not end the split of the whole game
#[test]
fn a_shader_cut_wrongly_costs_the_shader_only() {
    let t = Temp::new("cut");
    let g = t.0.join("game");
    copy_dir(&data(&format!("{G}sync154-archives1")), &g);
    let bpak = std::fs::read(g.join("RomFS/Data/sh.bpak")).unwrap();
    let mut s = ibuilder_shadersplit::bpak::bpak_shaders(&MemSource(&bpak), "/x")
        .unwrap()
        .remove(0);
    s.ctl[0x700] ^= 0x55; // one the game does not hold
    s.ctl.resize(0x900, 7);
    s.ctl[0x20..0x24].copy_from_slice(&0x900u32.to_le_bytes());
    let file = |name: &str, ctl: usize, tail: &[u8]| {
        let mut d = b"RAW!".to_vec();
        d.extend((s.code.len() as u32).to_le_bytes());
        d.extend(((ctl + tail.len()) as u32).to_le_bytes());
        d.extend([0; 8]); // lengths right before the code are the built-in reader's (`length_prefixed_code`)
        d.extend(&s.code);
        d.extend(&s.ctl[..ctl]);
        d.extend(tail);
        std::fs::write(g.join("RomFS/Data").join(name), d).unwrap();
    };
    let set = Readers::new([Reader::parse(
        "ibr 1 reader raw 1 \"Raw\" match magic 0 \"RAW!\" let n = u32(file, 4) shader file[20 + n..+u32(file, 8)], file[20..+n] as \"s\"",
    )
    .unwrap()]);
    file("a.raw", 0x900, b"");
    let good = run(&g, Some(&set), None);
    let shaders = |o: &Out| -> usize {
        let map = &o.files.iter().find(|f| f.0 == "shader_map.tsv").unwrap().1;
        String::from_utf8_lossy(map).matches("#OTA:raw").count()
    };
    assert_eq!(shaders(&good), 1);
    // the end of its control section forgotten: the same key, not the same shader
    file("b.raw", 0x880, b"");
    // the start of the next record taken with it: the package could not be cut again
    file("c.raw", 0x900, b"BTCDBTCD");
    let out = run(&g, Some(&set), None);
    assert!(out.files == good.files);
    for f in ["b.raw", "c.raw"] {
        assert!(
            (out.log.iter()).any(|l| l.starts_with("[RED]") && l.contains(f)),
            "{f}: {:#?}",
            out.log
        );
    }
}

/// A block a reader asks to be Oodle and that is not, or is damaged: the built-in decoder does not count it as one of the game's it cannot read. A block counted ends the whole split, to be
/// made again with the game's own decoder, which needs a certificate: a game that was built without the reader would not be any more.
#[test]
fn a_block_a_reader_takes_for_oodle_is_no_miss() {
    let t = Temp::new("oodle");
    let g = t.0.join("game");
    copy_dir(&data(&format!("{G}sync154-archives1")), &g);
    let block = [
        b"ODL!".as_slice(),
        &[0x8c, 0x06],
        b"this is no Kraken stream at all",
    ]
    .concat();
    std::fs::write(g.join("RomFS/Data/a.odl"), block).unwrap();
    let set = Readers::new([Reader::parse(
        "ibr 1 reader odl 1 \"Odl\" match magic 0 \"ODL!\" try { scan unpack(\"oodle\", file[4..], 64) as \"m\" } else { log \"no\" }",
    )
    .unwrap()]);
    let (romfs, main, prof) = (g.join("RomFS"), g.join("main"), g.join("profile"));
    let (pkg, tables) = (t.0.join("pkg"), t.0.join("tables"));
    let mut o = SplitOptions::single(&romfs, &main, &pkg, &tables, &prof, "0100TESTTEST0000");
    let oodle = ibuilder_shadersplit::BuiltinOodle::new();
    o.oodle = Some(&oodle);
    o.carve = Carve::Off;
    o.readers = Some(&set);
    let log = Mutex::new(Vec::new());
    split(&o, &Ruzstd, &NoGate, &|l| {
        log.lock().unwrap().push(l.to_string())
    })
    .unwrap();
    let log = log.into_inner().unwrap();
    assert!(
        log.iter().any(|l| l.ends_with("#OTA:odl: no")),
        "the reader ran: {log:#?}"
    );
    assert_eq!(oodle.misses(), 0);
}

#[test]
fn the_files_no_reader_knows_are_named() {
    let t = Temp::new("unknown");
    let w = |n: &str, d: &[u8]| std::fs::write(t.0.join(n), d).unwrap();
    w(
        "a.dat",
        &[b"NEWFORMAT\x01\x02\x03\x04".as_slice(), &[7; 5000]].concat(),
    );
    w("b.dat", &[b"NEWF".as_slice(), &[7; 100]].concat());
    w("c.xyz", &[9; 300]);
    w("d.png", &[8; 9000]);
    w("e.bin", &[b"DDS ".as_slice(), &[7; 9000]].concat());
    w(
        "f.bpak",
        &std::fs::read(data(&format!("{G}sync154-archives1/RomFS/Data/sh.bpak"))).unwrap(),
    );
    let files = ibuilder_shadersplit::readers::game_files(&t.0, &[]).unwrap();
    let l = ibuilder_shadersplit::readers::unknown_containers(&files, 8);
    assert_eq!(
        l,
        [
            "/a.dat (5013 bytes) starts with 4e 45 57 46 4f 52 4d 41 54 01 02 03 04 07 07 07 |NEWFORMAT.......|, 2 files of this kind, 5117 bytes in all",
            "/c.xyz (300 bytes) starts with 09 09 09 09 09 09 09 09 09 09 09 09 09 09 09 09 |................|",
        ]
    );
    assert_eq!(
        ibuilder_shadersplit::readers::unknown_containers(&files, 1)[1],
        "... and 1 smaller kind(s)"
    );
}

/// The example of docs/OTA-READERS.md, as it is printed there, reads the archive it describes; and every function of the language is in the page.
#[test]
fn the_example_of_the_documentation_works() {
    let doc = std::fs::read_to_string(data("../../../docs/OTA-READERS.md")).unwrap();
    let text = doc.split("```ibr\n").nth(1).unwrap();
    let r = Reader::parse(text.split("```").next().unwrap()).unwrap();
    for (codec, _) in ibuilder_readers::Codec::ALL {
        assert!(doc.contains(codec), "{codec}");
    }

    let bpak = std::fs::read(data("data/games/sync154-archives1/RomFS/Data/sh.bpak")).unwrap();
    let shaders = ibuilder_shadersplit::bpak::bpak_shaders(&MemSource(&bpak), "/x").unwrap();
    let mut d = b"DPK1".to_vec();
    d.resize(12, 0);
    let mut table = Vec::new();
    for (i, s) in shaders.iter().enumerate() {
        let raw = [s.code.as_slice(), &s.ctl].concat();
        let stored = if i == 0 {
            raw.clone()
        } else {
            lz4_flex::block::compress(&raw)
        };
        for v in [d.len(), stored.len(), raw.len()] {
            table.extend_from_slice(&(v as u32).to_le_bytes());
        }
        let mut name = format!("{i}.shader").into_bytes();
        name.resize(32, 0);
        table.extend_from_slice(&name);
        d.extend_from_slice(&stored);
    }
    let head = [
        (shaders.len() as u32).to_le_bytes(),
        (d.len() as u32).to_le_bytes(),
    ]
    .concat();
    d[4..12].copy_from_slice(&head);
    d.extend_from_slice(&table);
    assert!(r.matches("a.dpk", &d.as_slice()) && !r.matches("a.bin", &d.as_slice()));
    let got = try_file(&r, "a.dpk", &MemSource(&d), &[], &|_| {})
        .unwrap()
        .unwrap();
    assert_eq!(got.len(), shaders.len());
    for (a, b) in shaders.iter().zip(&got) {
        assert!(
            a.ctl == b.ctl && a.code == b.code && a.st == b.st,
            "{}",
            b.label
        );
    }
    assert!(
        got[1].label.starts_with("/a.dpk#OTA:demo-pack/1.shader"),
        "{}",
        got[1].label
    );
}

/// One reader that reads a file ("OUTR", `outer`) and, in turn, the member it gives ("INNR", `inner`)
fn nest(member: &[u8], inner: &str, outer: &str) -> Result<(), String> {
    let text = format!(
        "ibr 1 reader nest 1 \"Nest\" match magic 0 \"OUTR\" match magic 0 \"INNR\" \
         if starts(file, \"INNR\") {{ {inner} }} else {{ {outer} }}"
    );
    let file = [b"OUTR".as_slice(), member].concat();
    let r = Reader::parse(&text).unwrap();
    try_file(&r, "a.bin", &MemSource(&file), &[], &|_| {}).map(|_| ())
}

fn spent(got: Result<(), String>, want: &str) {
    let e = got.expect_err(want);
    assert!(e.contains(want), "{e}");
}

/// The work of a file holds for the readers run on its members too: what they spend is spent, whether they give nothing for the member or refuse it
#[test]
fn the_work_of_readers_run_on_members_is_their_files() {
    // 150 members of a million steps each are more than the hundred million of a small file
    let burn = "for i in 0..1000000 { }";
    let each = "for i in 0..150 { try { scan file[4..] as \"m\" } else { } }";
    spent(nest(b"INNR", burn, each), "too much work");
    spent(
        nest(b"INNR", &format!("{burn} need 0"), each),
        "too much work",
    );
    nest(b"INNR", burn, "for i in 0..3 { scan file[4..] as \"m\" }").unwrap();
}

/// So do the bytes their decodes give
#[test]
fn what_readers_run_on_members_unpack_is_their_files() {
    // eight members of 64 MiB are more than the 256 MiB of a small file
    let mut packed = flate2::write::ZlibEncoder::new(b"INNR".to_vec(), flate2::Compression::fast());
    std::io::Write::write_all(&mut packed, &vec![0u8; 64 << 20]).unwrap();
    let member = packed.finish().unwrap();
    let decode = "let d = unpack(\"zlib\", file[4..], 67108864)";
    let each = "for i in 0..8 { try { scan file[4..] as \"m\" } else { } }";
    spent(nest(&member, decode, each), "unpacks to more");
    spent(
        nest(&member, &format!("{decode} need 0"), each),
        "unpacks to more",
    );
    // what the reader of the file decoded before counts against its members
    spent(
        nest(
            &member,
            decode,
            "for i in 0..2 { let d = unpack(\"zlib\", file[8..], 67108864) } for i in 0..3 { scan file[4..] as \"m\" }",
        ),
        "unpacks to more",
    );
    nest(&member, decode, "for i in 0..3 { scan file[4..] as \"m\" }").unwrap();
}

/// So does the depth of their calls, which stand on the same native stack as those of the reader that gave the member
#[test]
fn the_calls_of_readers_run_on_members_are_as_deep_as_their_files() {
    let nested = |turns: u32| {
        let text = format!(
            "ibr 1 reader nest 1 \"Nest\" match magic 0 \"OUTR\" match magic 0 \"INNR\" \
             if starts(file, \"INNR\") {{ down({turns}, 0) }} else {{ down({turns}, 1) }} \
             fn down(n: int, give: int) {{ if n > 0 {{ down(n - 1, give) }} else {{ if give {{ scan file[4..] as \"m\" }} }} }}"
        );
        let r = Reader::parse(&text).unwrap();
        try_file(&r, "a.bin", &MemSource(b"OUTRINNR"), &[], &|_| {}).map(|_| ())
    };
    // alone, each goes down as many turns as this; together they pass the limit of one file
    let alone = |turns: u32| {
        nest(
            b"INNR",
            "need 1",
            &format!(
                "let a = d({turns}) }} fn d(n: int) -> int {{ if n > 0 {{ return d(n - 1) }} return 0"
            ),
        )
    };
    let most = (1..256).take_while(|&n| alone(n).is_ok()).last().unwrap();
    assert!(most > 20, "{most}");
    nested(most / 4).unwrap();
    spent(nested(most * 3 / 4), "too deep");
}

/// The stages a reader names alike are one program, whichever share of its `parallel` loop read each of them
#[test]
fn a_shared_loop_keeps_the_pairs_that_fall_in_two_shares() {
    use ibuilder_shadersplit::ctl::St;
    let bpak = std::fs::read(data(&format!("{G}sync154-archives1/RomFS/Data/sh.bpak"))).unwrap();
    let shaders = ibuilder_shadersplit::bpak::bpak_shaders(&MemSource(&bpak), "/x").unwrap();
    let of = |st: St| shaders.iter().find(|s| s.st == st).unwrap();
    let parts = [
        &of(St::Vs).ctl,
        &of(St::Vs).code,
        &of(St::Ps).ctl,
        &of(St::Ps).code,
    ];
    let mut file = b"PRS!".to_vec();
    for p in parts {
        file.extend_from_slice(&(p.len() as u32).to_le_bytes());
    }
    for p in parts {
        file.extend_from_slice(p);
    }
    // two shares of 8 MiB, one turn of the loop each
    file.resize(9 << 20, 0);

    let t = Temp::new("pairs");
    let g = t.0.join("game");
    copy_dir(&data(&format!("{G}sync154-archives1")), &g);
    // no built-in reader gives the same two shaders
    std::fs::remove_file(g.join("RomFS/Data/sh.bpak")).unwrap();
    std::fs::write(g.join("RomFS/Data/a.prs"), file).unwrap();
    let reader = |shared: &str| {
        let text = format!(
            "ibr 1 reader prs 1 \"Paires\" match magic 0 \"PRS!\" \
             let a = u32(file, 4) let b = u32(file, 8) let c = u32(file, 12) let d = u32(file, 16) \
             for i in 0..2 {shared} {{ \
                 if i == 0 {{ shader file[20..+a], file[20 + a..+b] as \"p\" pair }} \
                 else {{ shader file[20 + a + b..+c], file[20 + a + b + c..+d] as \"p\" pair }} \
             }}"
        );
        Readers::new([Reader::parse(&text).unwrap()])
    };
    let pairs = |o: &Out| -> String {
        let f = o.files.iter().find(|f| f.0 == "shader_pairs.tsv").unwrap();
        String::from_utf8(f.1.clone()).unwrap()
    };
    let whole = run(&g, Some(&reader("")), None);
    let rows = |s: &str| s.lines().filter(|l| !l.starts_with('#')).count();
    let none = run(&g, None, None);
    assert_eq!(
        rows(&pairs(&whole)),
        rows(&pairs(&none)) + 1,
        "{}",
        pairs(&whole)
    );
    let memo = t.0.join("memo");
    let shared = run(&g, Some(&reader("parallel")), Some(&memo));
    assert_eq!(pairs(&shared), pairs(&whole));
    assert_eq!(shared.files, whole.files);
    // and from the jobs a first split kept
    let again = run(&g, Some(&reader("parallel")), Some(&memo));
    assert_eq!(again.ran, 0);
    assert_eq!(again.files, whole.files);
}
