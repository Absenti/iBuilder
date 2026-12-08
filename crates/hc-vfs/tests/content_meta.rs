//! What a container says it is, from its content metas (`extract::content_metas`): a base game, an update or a DLC, its own title id, version and application.  Synthetic
//! containers (`hc_vfs::testgen`: test keys, never Nintendo's), named without any `[0100…]` id: the metas are the only source.

use hc_keys::Keys;
use hc_vfs::extract::{self, ContentMeta, MetaKind, Opened, Options};
use hc_vfs::testgen as g;
use std::path::{Path, PathBuf};

const APP: u64 = 0x0100_0000_0000_4000;
const PATCH: u64 = APP | 0x800;
/// An add-on content whose id does not follow `application + 0x1000 + n` (a NACP `AddOnContentBaseId` of its own): only the meta knows its application.
const ODD_DLC: u64 = 0x0100_0000_0009_7001;

fn tmp(tag: &str) -> PathBuf {
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let d = std::env::temp_dir().join(format!("hc-vfs-meta-{}-{tag}-{n}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn write(dir: &Path, name: &str, bytes: Vec<u8>) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, bytes).unwrap();
    p
}

fn metas(p: &Path, keys: &Keys) -> Vec<ContentMeta> {
    let quiet = Options::default();
    let c = Opened::open(p, keys, &quiet).expect("open");
    extract::content_metas(&c, keys, &quiet)
}

fn program() -> Vec<u8> {
    let (files, empty) = g::sample_files();
    g::program_nca(g::exefs(b"MAIN"), &g::romfs(&files, &empty))
}

fn base_nsp(dir: &Path) -> PathBuf {
    let nsp = g::pfs0(&[
        ("prog.nca", program()),
        (
            "cc000000000000000000000000000001.cnmt.nca",
            g::meta_nca(0x80, APP, 0, None, &[]),
        ),
    ]);
    write(dir, "Some Game.nsp", nsp)
}

fn patch_nsp(dir: &Path, application: Option<u64>) -> PathBuf {
    let nsp = g::pfs0(&[(
        "cc000000000000000000000000000002.cnmt.nca",
        g::meta_nca(0x81, PATCH, 0x30000, application, &[]),
    )]);
    write(dir, "Some Game Update.nsp", nsp)
}

fn dlc_nsp(dir: &Path) -> PathBuf {
    let nsp = g::pfs0(&[
        (
            "dd000000000000000000000000000001.nca",
            g::data_nca(4, ODD_DLC, &[("x.bin", vec![1u8; 100])]),
        ),
        (
            "cc000000000000000000000000000003.cnmt.nca",
            g::meta_nca(
                0x82,
                ODD_DLC,
                0x20000,
                Some(APP),
                &[g::content_id_of("dd000000000000000000000000000001")],
            ),
        ),
    ]);
    write(dir, "Some Game DLC.nsp", nsp)
}

#[test]
fn a_base_game_is_an_application_of_its_own_id() {
    let d = tmp("base");
    let got = metas(&base_nsp(&d), &g::keys());
    assert_eq!(
        got,
        vec![ContentMeta {
            title_id: APP,
            kind: MetaKind::Application,
            version: 0,
            application: APP,
            application_from_meta: false,
        }]
    );
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn an_update_is_a_patch_of_its_application_with_its_version() {
    let d = tmp("patch");
    let got = metas(&patch_nsp(&d, Some(APP)), &g::keys());
    assert_eq!(
        got,
        vec![ContentMeta {
            title_id: PATCH,
            kind: MetaKind::Patch,
            version: 0x30000,
            application: APP,
            application_from_meta: true,
        }]
    );
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn an_update_whose_meta_names_no_application_falls_back_to_the_convention() {
    let d = tmp("patch-noext");
    let got = metas(&patch_nsp(&d, None), &g::keys());
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].kind, MetaKind::Patch);
    assert_eq!(got[0].application, APP, "patch id & !0xFFF");
    assert!(!got[0].application_from_meta);
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn a_dlc_belongs_to_the_application_its_meta_names_not_to_the_arithmetic() {
    let d = tmp("dlc");
    let got = metas(&dlc_nsp(&d), &g::keys());
    assert_eq!(
        got,
        vec![ContentMeta {
            title_id: ODD_DLC,
            kind: MetaKind::AddOnContent,
            version: 0x20000,
            application: APP,
            application_from_meta: true,
        }]
    );
    assert_ne!(
        extract::conventional_application(MetaKind::AddOnContent, ODD_DLC),
        APP,
        "the fixture's id must not follow the convention, or the test proves nothing"
    );
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn a_superxci_lists_its_application_patch_and_dlc_metas() {
    let d = tmp("xci");
    let secure = g::hfs0(&[
        ("prog.nca", program()),
        (
            "cc000000000000000000000000000001.cnmt.nca",
            g::meta_nca(0x80, APP, 0, None, &[]),
        ),
        (
            "cc000000000000000000000000000002.cnmt.nca",
            g::meta_nca(0x81, PATCH, 0x10000, Some(APP), &[]),
        ),
        (
            "cc000000000000000000000000000003.cnmt.nca",
            g::meta_nca(0x82, APP + 0x1001, 0x10000, Some(APP), &[]),
        ),
    ]);
    let mut img = vec![0u8; 0x1000];
    img[0x100..0x104].copy_from_slice(b"HEAD");
    g::put64(&mut img, 0x130, 0x1000);
    img.extend_from_slice(&g::hfs0(&[("secure", secure)]));
    let p = write(&d, "Some Game.xci", img);
    let got = metas(&p, &g::keys());
    let kinds: Vec<(u64, MetaKind, u64)> = got
        .iter()
        .map(|m| (m.title_id, m.kind, m.application))
        .collect();
    assert_eq!(
        kinds,
        vec![
            (APP, MetaKind::Application, APP),
            (PATCH, MetaKind::Patch, APP),
            (APP + 0x1001, MetaKind::AddOnContent, APP),
        ]
    );
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn an_nsz_reads_its_plain_meta_beside_the_compressed_programme() {
    let d = tmp("nsz");
    let (files, empty) = g::sample_files();
    let body = g::program_nca_for_ncz(g::exefs(b"MAIN"), &g::romfs(&files, &empty));
    let nsz = g::pfs0(&[
        ("prog.ncz", g::ncz(&body, Some(14))),
        (
            "cc000000000000000000000000000001.cnmt.nca",
            g::meta_nca(0x80, APP, 0, None, &[]),
        ),
    ]);
    let p = write(&d, "Some Game.nsz", nsz);
    let quiet = Options::default();
    let c = Opened::open(&p, &g::keys(), &quiet).expect("open");
    assert_eq!(c.kind(), "NSZ");
    let got = extract::content_metas(&c, &g::keys(), &quiet);
    assert_eq!(got.len(), 1);
    assert_eq!((got[0].title_id, got[0].kind), (APP, MetaKind::Application));
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn a_meta_whose_key_is_missing_is_left_out_and_no_header_key_is_an_error() {
    let d = tmp("nokey");
    let p = patch_nsp(&d, Some(APP));
    // the header key alone: the NCA headers open, the meta section's key area cannot
    let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
    let header_only =
        Keys::parse(&format!("{} = {}\n", "header_key", hex(&g::HEADER_KEY))).unwrap();
    assert!(metas(&p, &header_only).is_empty());
    // nothing at all: the container cannot even be opened, and says so
    let none = Keys::parse("").unwrap();
    assert!(Opened::open(&p, &none, &Options::default()).is_err());
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn the_convention_matches_the_switch_numbering() {
    assert_eq!(
        extract::conventional_application(MetaKind::Patch, 0x0100_ABCD_0000_0800),
        0x0100_ABCD_0000_0000
    );
    assert_eq!(
        extract::conventional_application(MetaKind::AddOnContent, 0x0100_ABCD_0000_1003),
        0x0100_ABCD_0000_0000
    );
    assert_eq!(
        extract::conventional_application(MetaKind::Application, 0x0100_ABCD_0000_0000),
        0x0100_ABCD_0000_0000
    );
    assert_eq!(MetaKind::from_byte(0x83), MetaKind::Other(0x83));
}
