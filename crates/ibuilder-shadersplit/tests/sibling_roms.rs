use flate2::Compression;
use flate2::write::ZlibEncoder;
use ibuilder_shadersplit::ctl::{CTL_MAGIC, GFX_MAGIC, St};
use ibuilder_shadersplit::snowdrop::SNOWDROP_NVN2;
use ibuilder_shadersplit::{NoGate, Ruzstd, SplitOptions, split};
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
