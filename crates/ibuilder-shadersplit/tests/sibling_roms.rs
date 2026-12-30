use flate2::Compression;
use flate2::write::ZlibEncoder;
use ibuilder_shadersplit::ctl::{CTL_MAGIC, GFX_MAGIC, St};
use ibuilder_shadersplit::snowdrop::SNOWDROP_NVN2;
use ibuilder_shadersplit::{Carve, CarveLimits, NoGate, Ruzstd, SplitOptions, split};
use std::io::Write;
use std::path::{Path, PathBuf};

struct TestDir(PathBuf);

impl TestDir {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!(
            "ibuilder-sibling-roms-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn minimal_nso(rodata: &[u8]) -> Vec<u8> {
    let mut padded = rodata.to_vec();
    let len = padded.len().max(1).div_ceil(0x1000) * 0x1000;
    padded.resize(len, 0);
    let len32 = len as u32;
    let mut out = vec![0u8; 0x100];
    out[..4].copy_from_slice(b"NSO0");
    // rodata segment: file_off=0x100, mem_off=0, size=len32
    out[0x20..0x24].copy_from_slice(&0x100u32.to_le_bytes());
    out[0x24..0x28].copy_from_slice(&0u32.to_le_bytes());
    out[0x28..0x2c].copy_from_slice(&len32.to_le_bytes());
    // data segment: file_off=0x100+len32, mem_off=len32, size=0
    out[0x30..0x34].copy_from_slice(&(0x100u32 + len32).to_le_bytes());
    out[0x34..0x38].copy_from_slice(&len32.to_le_bytes());
    out[0x64..0x68].copy_from_slice(&len32.to_le_bytes());
    out.extend_from_slice(&padded);
    out
}

fn nvn2_shader(stage: St, tag_byte: u8) -> (Vec<u8>, Vec<u8>) {
    let mut ctl = vec![0u8; 0x80];
    let mut code = vec![0u8; 0x100];
    code[0x80] = tag_byte;
    let ctl_len = ctl.len() as u32;
    let code_len = code.len() as u32;
    ctl[..4].copy_from_slice(&CTL_MAGIC);
    ctl[0x04..0x08].copy_from_slice(&0xc9u32.to_le_bytes());
    ctl[0x30..0x34].copy_from_slice(&ctl_len.to_le_bytes());
    ctl[0x44..0x48].copy_from_slice(&code_len.to_le_bytes());
    match stage {
        St::Cs => ctl[0x56] = 5,
        _ => {
            let idx: u32 = match stage {
                St::Vs => 1,
                St::Ps => 5,
                _ => 1,
            };
            code[0x00..0x04].copy_from_slice(&((idx << 10) | 1).to_le_bytes());
            if stage == St::Ps {
                code[0x18..0x1c].copy_from_slice(&1u32.to_le_bytes());
            }
        }
    }
    (ctl, code)
}

fn nvn1_shader(stage: St, tag_byte: u8) -> (Vec<u8>, Vec<u8>) {
    let mut ctl = vec![0u8; 0x880];
    let mut code = vec![0u8; 0x100];
    code[0x80] = tag_byte;
    let ctl_len = ctl.len() as u32;
    let code_len = code.len() as u32;
    ctl[..4].copy_from_slice(&CTL_MAGIC);
    ctl[0x20..0x24].copy_from_slice(&ctl_len.to_le_bytes());
    ctl[0x704..0x708].copy_from_slice(&code_len.to_le_bytes());
    code[..4].copy_from_slice(&GFX_MAGIC);
    let idx: u32 = match stage {
        St::Vs => 1,
        St::Ps => 5,
        _ => 1,
    };
    code[0x30..0x34].copy_from_slice(&((idx << 10) | 1).to_le_bytes());
    if stage == St::Ps {
        code[0x48..0x4c].copy_from_slice(&1u32.to_le_bytes());
    }
    (ctl, code)
}

fn wrap_mcache(shaders: &[(Vec<u8>, Vec<u8>)]) -> Vec<u8> {
    let mut body = b"meta".to_vec();
    for (ctl, code) in shaders {
        body.extend_from_slice(ctl);
        body.extend_from_slice(code);
    }
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
    enc.write_all(&body).unwrap();
    let z = enc.finish().unwrap();
    let mut out = Vec::new();
    out.extend_from_slice(SNOWDROP_NVN2);
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&(z.len() as u32).to_le_bytes());
    out.extend_from_slice(&z);
    out
}

fn setup_profile(root: &Path, game: &str) -> PathBuf {
    let prof = root.join("profiles");
    let gdir = prof.join(game);
    std::fs::create_dir_all(&gdir).unwrap();
    std::fs::write(
        gdir.join("game.tsv"),
        "name\tSiblingTest\nshader_note\ttest\n",
    )
    .unwrap();
    prof
}

#[test]
fn switch2_target_scans_sibling_roms_nvn2_only_with_program_tag() {
    let td = TestDir::new("sw2");
    let exefs = td.path().join("exefs");
    let primary = td.path().join("romfs");
    let sibling = td.path().join("sib1");
    let pkg = td.path().join("pkg");
    let tables = td.path().join("tables");
    std::fs::create_dir_all(&exefs).unwrap();
    std::fs::create_dir_all(&primary).unwrap();
    std::fs::create_dir_all(&sibling).unwrap();

    // Switch 2 SDK (`spec: Ounce` -> sdk_target_nvn2 == Some(true))
    let main_nso = exefs.join("main");
    std::fs::write(&main_nso, minimal_nso(b"main-sw2")).unwrap();
    std::fs::write(exefs.join("sdk"), minimal_nso(b"nnSdk spec: Ounce\0")).unwrap();

    // Primary has NVN2 shader #1 (shared with sibling)
    let shared_nvn2 = nvn2_shader(St::Vs, 0x11);
    std::fs::write(
        primary.join("base.mcache"),
        wrap_mcache(std::slice::from_ref(&shared_nvn2)),
    )
    .unwrap();

    // Sibling has: shared NVN2 #1, unique NVN2 #2, and an NVN1 shader (must be filtered out)
    let sib_only_nvn2 = nvn2_shader(St::Ps, 0x22);
    let sib_nvn1 = nvn1_shader(St::Vs, 0x33);
    std::fs::write(
        sibling.join("extra.mcache"),
        wrap_mcache(&[shared_nvn2, sib_only_nvn2, sib_nvn1]),
    )
    .unwrap();

    let prof = setup_profile(td.path(), "0100TESTTEST0000");
    let mut o = SplitOptions::single(
        &primary,
        &main_nso,
        &pkg,
        &tables,
        &prof,
        "0100TESTTEST0000",
    );
    o.sibling_roms = vec![sibling.as_path()];
    o.jobs = 1;

    let stats = split(&o, &Ruzstd, &NoGate, &|_| {}).unwrap();
    let map = std::fs::read_to_string(tables.join("shader_map.tsv")).unwrap();
    assert_eq!(
        stats.shaders, 2,
        "expected 2 NVN2 shaders (NVN1 filtered out); map:\n{map}"
    );
    let rows: Vec<&str> = map
        .lines()
        .filter(|l| !l.starts_with('#') && !l.is_empty())
        .skip(1) // column header
        .collect();
    assert_eq!(rows.len(), 2);
    // Primary keeps ownership of shared shader
    assert!(rows.iter().any(|r| r.contains("/base.mcache")));
    // Sibling-only NVN2 shader is tagged /program/sib1/...
    assert!(
        rows.iter()
            .any(|r| r.contains("/program/sib1/extra.mcache"))
    );
}

#[test]
fn switch1_target_ignores_sibling_roms() {
    let td = TestDir::new("sw1");
    let exefs = td.path().join("exefs");
    let primary = td.path().join("romfs");
    let sibling = td.path().join("sib1");
    let pkg = td.path().join("pkg");
    let tables = td.path().join("tables");
    std::fs::create_dir_all(&exefs).unwrap();
    std::fs::create_dir_all(&primary).unwrap();
    std::fs::create_dir_all(&sibling).unwrap();

    // Switch 1 SDK (no `spec: Ounce` -> sdk_target_nvn2 == Some(false))
    let main_nso = exefs.join("main");
    std::fs::write(&main_nso, minimal_nso(b"main-sw1")).unwrap();
    std::fs::write(exefs.join("sdk"), minimal_nso(b"nnSdk spec: NX\0")).unwrap();

    let base_nvn1 = nvn1_shader(St::Vs, 0x44);
    std::fs::write(primary.join("base.mcache"), wrap_mcache(&[base_nvn1])).unwrap();

    let sib_nvn1 = nvn1_shader(St::Ps, 0x55);
    let sib_nvn2 = nvn2_shader(St::Ps, 0x66);
    std::fs::write(
        sibling.join("extra.mcache"),
        wrap_mcache(&[sib_nvn1, sib_nvn2]),
    )
    .unwrap();

    let prof = setup_profile(td.path(), "0100TESTTEST0000");
    let mut o = SplitOptions::single(
        &primary,
        &main_nso,
        &pkg,
        &tables,
        &prof,
        "0100TESTTEST0000",
    );
    o.sibling_roms = vec![sibling.as_path()];
    o.jobs = 1;

    let stats = split(&o, &Ruzstd, &NoGate, &|_| {}).unwrap();
    assert_eq!(stats.shaders, 1, "Switch 1 target must ignore sibling_roms");

    let map = std::fs::read_to_string(tables.join("shader_map.tsv")).unwrap();
    assert!(!map.contains("/program/sib1/"));
}

/// A made-up Switch 1 application: the launcher's RomFS and main, and the other programs' as `extract/program/<n>/` holds them.
struct Collection {
    td: TestDir,
}

impl Collection {
    fn new(tag: &str, programs: usize) -> Self {
        let c = Collection {
            td: TestDir::new(tag),
        };
        for n in 0..=programs {
            let dir = c.program(n);
            std::fs::create_dir_all(dir.join("romfs")).unwrap();
            std::fs::create_dir_all(dir.join("ExeFS")).unwrap();
            std::fs::write(
                dir.join("ExeFS/main"),
                minimal_nso(format!("main-{n}").as_bytes()),
            )
            .unwrap();
            std::fs::write(dir.join("ExeFS/sdk"), minimal_nso(b"nnSdk spec: NX\0")).unwrap();
            std::fs::write(
                dir.join("romfs/own.mcache"),
                wrap_mcache(&[nvn1_shader(St::Vs, 0x10 + n as u8)]),
            )
            .unwrap();
        }
        c
    }

    fn program(&self, n: usize) -> PathBuf {
        match n {
            0 => self.td.path().join("extract"),
            n => self.td.path().join(format!("extract/program/{n}")),
        }
    }

    /// The split of the application, the first `programs` programs beside the launcher: (shaders, shader map, memo fingerprint)
    fn split(&self, programs: usize) -> (usize, String, String) {
        let pkg = self.td.path().join("pkg");
        let tables = self.td.path().join("tables");
        let memo = self.td.path().join("memo");
        for d in [&pkg, &tables, &memo] {
            let _ = std::fs::remove_dir_all(d);
        }
        let prof = setup_profile(self.td.path(), "0100TESTTEST0000");
        let roots: Vec<(PathBuf, PathBuf)> = (0..=programs)
            .map(|n| {
                let d = self.program(n);
                (d.join("romfs"), d.join("ExeFS/main"))
            })
            .collect();
        let mut o = SplitOptions::single(
            &roots[0].0,
            &roots[0].1,
            &pkg,
            &tables,
            &prof,
            "0100TESTTEST0000",
        );
        o.programs = roots[1..]
            .iter()
            .map(|(r, m)| (r.as_path(), m.as_path()))
            .collect();
        o.memo_dir = Some(&memo);
        o.jobs = 1;
        let stats = split(&o, &Ruzstd, &NoGate, &|_| {}).unwrap();
        let map = std::fs::read_to_string(tables.join("shader_map.tsv")).unwrap();
        let print = std::fs::read_to_string(memo.join("scan-fingerprint.txt")).unwrap();
        (stats.shaders, map, print)
    }
}

#[test]
fn switch1_collection_reads_every_program_into_one_library() {
    let c = Collection::new("collection", 2);
    let (n, map, with) = c.split(2);
    assert_eq!(n, 3, "the launcher's shader and each program's:\n{map}");
    assert!(map.contains("/own.mcache"));
    assert!(
        map.contains("/1/own.mcache") && map.contains("/2/own.mcache"),
        "{map}"
    );
    let (n, _, alone) = c.split(0);
    assert_eq!(n, 1);
    assert_ne!(with, alone, "the memo of the one is not the other's");
    // a program that changes: its finished jobs are not reused
    std::fs::write(
        c.program(1).join("romfs/own.mcache"),
        wrap_mcache(&[nvn1_shader(St::Ps, 0x77)]),
    )
    .unwrap();
    assert_ne!(c.split(2).2, with);
}

/// Super Mario Party Jamboree and Jamboree TV: a Switch 1 program 0 and a Switch 2 program 1 in one application. Each runs its own generation,
/// so the library keeps both, program 0's NVN2 shaders among them (Jamboree TV reads them from program 0's RomFS).
#[test]
fn a_switch2_program_beside_a_switch1_one_keeps_both_generations() {
    let c = Collection::new("collection-mixed", 1);
    std::fs::write(
        c.program(1).join("ExeFS/sdk"),
        minimal_nso(b"nnSdk spec: Ounce\0"),
    )
    .unwrap();
    std::fs::write(
        c.program(1).join("romfs/own.mcache"),
        wrap_mcache(&[nvn2_shader(St::Vs, 0x42)]),
    )
    .unwrap();
    std::fs::write(
        c.program(0).join("romfs/tv.mcache"),
        wrap_mcache(&[nvn2_shader(St::Ps, 0x43)]),
    )
    .unwrap();
    let (n, map, _) = c.split(1);
    assert_eq!(n, 3, "{map}");
    assert!(
        map.contains("/1/own.mcache") && map.contains("/tv.mcache"),
        "{map}"
    );
    // the launcher alone is a Switch 1 game, as before
    assert_eq!(c.split(0).0, 1);
}

#[test]
fn switch2_target_reads_the_programs_through_sibling_roms_only() {
    let c = Collection::new("collection-sw2", 1);
    std::fs::write(
        c.program(0).join("ExeFS/sdk"),
        minimal_nso(b"nnSdk spec: Ounce\0"),
    )
    .unwrap();
    // NVN1 files only: a Switch 2 target keeps none of them, through either list
    assert_eq!(c.split(1).0, 0);
}

/// A BNSH of one program (vertex and pixel), which only the byte-level search finds inside a container no reader knows.
fn unknown_container(tag_byte: u8) -> Vec<u8> {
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
        let (ctl, code) = nvn1_shader(st, tag_byte);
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
    let size = d.len() as u32;
    d[0x1c..0x20].copy_from_slice(&size.to_le_bytes());
    let mut wrapped = b"Q7Z\0not a format anyone knows".to_vec();
    wrapped.resize(0x100, 0x5a);
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
    enc.write_all(&d).unwrap();
    wrapped.extend_from_slice(&enc.finish().unwrap());
    wrapped
}

/// The byte-level search runs on a program whose files no reader opens, although readers found the launcher's shaders: a game alone would be searched.
#[test]
fn a_program_no_reader_reads_is_carved_beside_one_that_is_read() {
    let c = Collection::new("collection-carve", 1);
    std::fs::remove_file(c.program(1).join("romfs/own.mcache")).unwrap();
    std::fs::write(c.program(1).join("romfs/data.q7z"), unknown_container(0x55)).unwrap();
    let prof = setup_profile(c.td.path(), "0100TESTTEST0000");
    let (pkg, tables) = (c.td.path().join("pkg"), c.td.path().join("tables"));
    let (romfs, main) = (c.program(0).join("romfs"), c.program(0).join("ExeFS/main"));
    let (sib, sib_main) = (c.program(1).join("romfs"), c.program(1).join("ExeFS/main"));
    let mut o = SplitOptions::single(&romfs, &main, &pkg, &tables, &prof, "0100TESTTEST0000");
    o.programs = vec![(&sib, &sib_main)];
    o.carve = ibuilder_shadersplit::Carve::Fallback(ibuilder_shadersplit::CarveLimits::default());
    o.jobs = 1;
    let stats = split(&o, &Ruzstd, &NoGate, &|_| {}).unwrap();
    let map = std::fs::read_to_string(tables.join("shader_map.tsv")).unwrap();
    assert!(map.contains("carve:/1/data.q7z@0x"), "{map}");
    assert!(stats.shaders >= 2, "{map}");
}

/// The byte search of a file no reader knows keeps the target's generation only, as the readers do
#[test]
fn the_carve_keeps_the_targets_generation() {
    let td = TestDir::new("carve");
    let exefs = td.path().join("exefs");
    let primary = td.path().join("romfs");
    std::fs::create_dir_all(&exefs).unwrap();
    std::fs::create_dir_all(&primary).unwrap();
    let main_nso = exefs.join("main");
    std::fs::write(&main_nso, minimal_nso(b"main")).unwrap();
    // the two raw forms: an NVN1 code area right before its control section, an NVN2 pair behind its four range words
    let (ctl1, code1) = nvn1_shader(St::Vs, 0x33);
    let (ctl2, code2) = nvn2_shader(St::Ps, 0x11);
    let (cn, kn) = (ctl2.len() as u32, code2.len() as u32);
    let mut both = vec![0u8; 16];
    both.extend([code1, ctl1].concat());
    both.extend([16, cn, 16 + cn, kn].map(u32::to_le_bytes).concat());
    both.extend([ctl2, code2].concat());
    std::fs::write(primary.join("both.q7z"), both).unwrap();
    let prof = setup_profile(td.path(), "0100TESTTEST0000");
    for (sdk, stage) in [("nnSdk spec: Ounce\0", "ps"), ("nnSdk spec: NX\0", "vs")] {
        std::fs::write(exefs.join("sdk"), minimal_nso(sdk.as_bytes())).unwrap();
        let (pkg, tables) = (td.path().join("pkg"), td.path().join("tables"));
        let mut o = SplitOptions::single(
            &primary,
            &main_nso,
            &pkg,
            &tables,
            &prof,
            "0100TESTTEST0000",
        );
        o.carve = Carve::Fallback(CarveLimits::default());
        o.jobs = 1;
        split(&o, &Ruzstd, &NoGate, &|_| {}).unwrap();
        let map = std::fs::read_to_string(tables.join("shader_map.tsv")).unwrap();
        let rows: Vec<&str> = map
            .lines()
            .filter(|l| l.contains("carve:/both.q7z#"))
            .collect();
        assert_eq!(rows.len(), 1, "{sdk}:\n{map}");
        assert!(rows[0].starts_with(stage), "{sdk}:\n{map}");
    }
}
