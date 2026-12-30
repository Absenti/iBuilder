//! Stage 1 of the chain on the game's own container: a `.nsp` and a `.xci` read by `hc-vfs` into the `extract/` layout.
//!
//! * the real files (`#[ignore]`d, skipped when absent): each test writes the minimal `gameapp.config` the app would write, runs stage 1, and asserts the size
//!   of `RomFS.img`;
//!
//!   ```
//!   IBUILDER_NSP=/path/game.nsp IBUILDER_XCI=/path/game.xci IBUILDER_PROD_KEYS=/path/prod.keys \
//!     cargo test --release -p ibuilder-cli --test all nsp_stage1:: -- --ignored --nocapture
//!   ```
//!
//! * the refusals (always run, on synthetic containers): a compressed `.nsz` is named before any key is read, and a missing or incomplete `prod.keys` says what
//!   to give it.

use ibuilder_cli::adapters::real_adapters;
use ibuilder_pipeline::chain::{NspStage, load_config};
use ibuilder_pipeline::ctx::Ctx;
use ibuilder_pipeline::error::PipelineError;
use ibuilder_pipeline::log::MemLog;
use ibuilder_pipeline::stage::{Stage, StageOutcome};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The logical RomFS the real containers give (bytes): the two the mission measured with `hc-vfs`'s own `extract` binary (its raw `RomFS.img`); the chain's
/// `RomFS.img` is the DMROMFS1 image of it, this many bytes of data between the header and the index.
const GRIZZY_ROMFS: u64 = 2_498_038_284;
const MK8D_ROMFS: u64 = 7_213_046_656;

/// The data region of a `DMROMFS1` image (what lies between its 32-byte header and its index): the logical RomFS, the size `hc-vfs`'s raw `RomFS.img` had
fn romfs_data_len(image: &Path) -> u64 {
    use std::os::unix::fs::FileExt;
    let mut h = [0u8; 32];
    std::fs::File::open(image)
        .and_then(|f| f.read_exact_at(&mut h, 0))
        .expect("RomFS.img header");
    assert_eq!(
        &h[..8],
        b"DMROMFS1",
        "{}: the image every reader of the chain takes",
        image.display()
    );
    u64::from_le_bytes(h[8..16].try_into().unwrap()) - 32
}

/// A real-file input, named only by its environment variable (or `scripts/local.env`): there is no default path, so the test skips when it is unset or is not a file.
fn fixture(var: &str) -> Option<PathBuf> {
    ibuilder_testkit::local_env(var)
        .map(PathBuf::from)
        .filter(|p| p.is_file())
}

/// A folder that goes away with the process's test run (`/tmp` unless TMPDIR says otherwise).
fn scratch(name: &str) -> PathBuf {
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let p = ibuilder_testkit::temp_dir().join(format!(
        "ibuilder-nsp-stage1-{name}-{}-{}",
        std::process::id(),
        N.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    p
}

/// The minimal `gameapp.config` (the rows the app's `ConfigText` writes for a `.nsp`/`.xci` in Documents), and the context the chain reads it into.
fn ctx_for(container: &Path, keys: &Path, out: &Path) -> (Ctx, Arc<MemLog>) {
    std::fs::create_dir_all(out).unwrap();
    let cfg = format!(
        "extract_out={}\nnsp={}\nkeys={}\nkeep_exefs=1\n",
        out.display(),
        container.display(),
        keys.display()
    );
    let path = out.join("gameapp.config");
    std::fs::write(&path, cfg).unwrap();
    let log = MemLog::new();
    let mut ctx = Ctx::builder(out)
        .log(log.clone())
        .adapters(real_adapters("dev.ibuilder.test"))
        .build();
    load_config(&mut ctx, Some(&path));
    assert_eq!(
        ctx.cfg.get_nonempty("nup"),
        None,
        "the .nup path is not used"
    );
    (ctx, log)
}

/// Every file under `dir`, `<relative path>\t<bytes>`, sorted.
fn listing(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        for e in std::fs::read_dir(&d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                todo.push(p);
            } else {
                let rel = p.strip_prefix(dir).unwrap().display().to_string();
                out.push(format!("{rel}\t{}", e.metadata().unwrap().len()));
            }
        }
    }
    out.sort();
    out
}

/// Run stage 1 on a real container, print everything it left, and check the fields the rest of the chain reads.
fn run_stage1(container: &Path, keys: &Path, out: &Path, want_romfs: u64) {
    let (mut ctx, log) = ctx_for(container, keys, out);
    let r = NspStage.run(&mut ctx).expect("stage 1 reads the container");
    assert!(matches!(r, StageOutcome::Done), "{r:?}");
    let text = log.text();
    eprintln!(
        "--- pipeline.stages.log ---\n{text}\n--- files under {} ---",
        out.display()
    );
    for l in listing(out) {
        eprintln!("  {l}");
    }
    // the line the app's screen and the log show, in the same format as the other stages
    assert!(
        log.any(|l| l.starts_with("stage 1/5: reading the game package (")),
        "the stage line:\n{text}"
    );
    assert!(
        log.any(|l| l.starts_with("stage 1/5 nsp: ") && l.contains("RomFS.img ")),
        "the stage's summary line:\n{text}"
    );
    // the same config fields the `.nup` path leaves
    let exefs = out.join("ExeFS");
    assert_eq!(
        ctx.cfg.get("exe_dir"),
        Some(exefs.to_string_lossy().as_ref())
    );
    assert!(exefs.join("main").is_file() && exefs.join("main.npdm").is_file());
    let romfs = out.join("RomFS.img");
    assert_eq!(ctx.cfg.get("romfs"), Some(romfs.to_string_lossy().as_ref()));
    let size = std::fs::metadata(&romfs).expect("RomFS.img").len();
    assert_eq!(
        romfs_data_len(&romfs),
        want_romfs,
        "RomFS.img's data region"
    );
    assert_eq!(
        ctx.cfg.get("icon"),
        Some(out.join("icon.jpg").to_string_lossy().as_ref())
    );
    assert!(out.join("control.nacp").is_file());
    let modules = ctx.cfg.get_or("modules", "").to_string();
    let mods: Vec<&str> = modules.split_whitespace().collect();
    assert_eq!(mods.first(), Some(&"main"), "{modules}");
    assert!(
        !mods.contains(&"rtld") && !mods.contains(&"main.npdm"),
        "{modules}"
    );
    eprintln!(
        "stage 1/5 nsp: {} -> {} modules, RomFS.img {size} bytes, exe_dir {}",
        container.file_name().unwrap().to_string_lossy(),
        modules,
        exefs.display()
    );
}

/// Grizzy and the Lemmings (a `.nsp`, the reference game): its RomFS is LZ4 buckets (1.32 GB stored for 2.5 GB).
#[test]
#[ignore = "heavy: needs the real .nsp fixture and a prod.keys (IBUILDER_NSP / IBUILDER_PROD_KEYS), ~2.5 GB written"]
fn grizzy_nsp_stage1() {
    let (Some(nsp), Some(keys)) = (fixture("IBUILDER_NSP"), fixture("IBUILDER_PROD_KEYS")) else {
        ibuilder_testkit::skip("set IBUILDER_NSP (a .nsp) and IBUILDER_PROD_KEYS (a prod.keys)");
        return;
    };
    run_stage1(&nsp, &keys, Path::new("/tmp/p1"), GRIZZY_ROMFS);
}

/// Mario Kart 8 Deluxe, a merged "SuperXCI" (base + update + DLC in one HFS0): the base game's program NCA is the one read.
#[test]
#[ignore = "heavy: needs the real .xci fixture and a prod.keys (IBUILDER_XCI / IBUILDER_PROD_KEYS), ~7.2 GB written"]
fn mk8d_xci_stage1() {
    let (Some(xci), Some(keys)) = (fixture("IBUILDER_XCI"), fixture("IBUILDER_PROD_KEYS")) else {
        ibuilder_testkit::skip("set IBUILDER_XCI (a .xci) and IBUILDER_PROD_KEYS (a prod.keys)");
        return;
    };
    run_stage1(&xci, &keys, Path::new("/tmp/p2"), MK8D_ROMFS);
}

/// The chain driver dispatches to stage 1 itself (`nsp=` in the config, `nup=` absent): the real container read runs, then the stand-in stages 2-4, and the run reports
/// `nup=ok` -- the status and timings row stage 1 uses, whichever container it read.
#[test]
#[ignore = "heavy: needs the real .nsp fixture (IBUILDER_NSP); ~2.5 GB written"]
fn grizzy_nsp_through_the_chain() {
    let (Some(nsp), Some(keys)) = (fixture("IBUILDER_NSP"), fixture("IBUILDER_PROD_KEYS")) else {
        ibuilder_testkit::skip("set IBUILDER_NSP and IBUILDER_PROD_KEYS");
        return;
    };
    let out = scratch("chain");
    let (mut ctx, log) = ctx_for(&nsp, &keys, &out);
    // the stand-in assembler still asks for the host and the framework path every build has to name
    let host = out.join("host-prebuilt.dylib");
    std::fs::write(&host, vec![0u8; 64]).unwrap();
    ctx.cfg.set("host_dylib", host.to_string_lossy());
    ctx.cfg.set(
        "framework_out",
        out.join("DmGameProbe.framework/DmGameProbe")
            .to_string_lossy(),
    );
    // stage 1 stays the real reader; the stages after it are the stand-ins (this test is about the dispatch, not about rewriting)
    let mut a = ibuilder_pipeline::mock::mock_adapters("0100DFA027504000");
    a.nsp = ctx.adapters.nsp.clone();
    ctx.adapters = a;
    let r = ibuilder_pipeline::run_chain(&mut ctx);
    eprintln!("{}", log.text());
    assert_eq!(
        r.status.get("nup").map(String::as_str),
        Some("ok"),
        "{:?}",
        r.status
    );
    assert_eq!(
        r.status.get("profile").map(String::as_str),
        Some("ok"),
        "{:?}",
        r.status
    );
    assert_eq!(r.rc, 0, "{:?}", r);
    assert_eq!(romfs_data_len(&out.join("RomFS.img")), GRIZZY_ROMFS);
    assert!(log.contains("stage 1/5 nsp: "), "{}", log.text());
    let _ = std::fs::remove_dir_all(&out);
}

// ---- the refusals: no fixture, no key, no disk --------------------------------------------------------------------------------------------------------

/// A PFS0 with the names given, each entry `size` bytes of zeros: what `container::detect` reads is only the table and the names.
fn pfs0(files: &[(&str, usize)]) -> Vec<u8> {
    let names: Vec<u8> = files
        .iter()
        .flat_map(|(n, _)| n.as_bytes().iter().copied().chain(std::iter::once(0)))
        .collect();
    let mut out = Vec::new();
    out.extend_from_slice(b"PFS0");
    out.extend_from_slice(&(files.len() as u32).to_le_bytes());
    out.extend_from_slice(&(names.len() as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    let mut data = 0u64;
    let mut name_at = 0u32;
    for (name, size) in files {
        out.extend_from_slice(&data.to_le_bytes());
        out.extend_from_slice(&(*size as u64).to_le_bytes());
        out.extend_from_slice(&name_at.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        data += *size as u64;
        name_at += name.len() as u32 + 1;
    }
    out.extend_from_slice(&names);
    out.resize(out.len() + data as usize, 0);
    out
}

fn stage1_error(container: &Path, keys: &Path) -> String {
    let out = scratch("refusal");
    let (mut ctx, _log) = ctx_for(container, keys, &out);
    match NspStage.run(&mut ctx) {
        Ok(r) => panic!("stage 1 should have refused, got {r:?}"),
        Err(PipelineError::Failed(m) | PipelineError::Missing(m)) => m,
        Err(e) => panic!("unexpected {e:?}"),
    }
}

/// A `.nsz` is a readable container now: the read goes through it and stops at the missing keys.
#[test]
fn a_compressed_container_is_read_rather_than_refused() {
    let out = scratch("nsz");
    let nsz = out.join("Game.nsz");
    std::fs::write(&nsz, pfs0(&[("a.ncz", 16), ("b.tik", 16)])).unwrap();
    // A `.nsz` is recognised as an NSZ now: the read goes on to the keys, and never says the
    // container itself cannot be decompressed.
    let msg = stage1_error(&nsz, &out.join("no-such-prod.keys"));
    assert!(
        !msg.contains("does not decompress") && !msg.contains("compressed .nsz/.xcz"),
        "an .nsz is no longer refused for being compressed: {msg}"
    );
    assert!(
        msg.contains("console keys") && msg.contains("no-such-prod.keys"),
        "the read now stops at the keys: {msg}"
    );
}

/// With no `keys=` and no `IBUILDER_PROD_KEYS`, the read stops and says how to give them.
#[test]
fn missing_prod_keys_are_refused_with_the_way_to_give_them() {
    let out = scratch("nokeys");
    let nsp = out.join("Game.nsp");
    std::fs::write(&nsp, pfs0(&[("a.nca", 16)])).unwrap();
    // `keys` points nowhere: the adapter's own message names the file and the way to set it
    let msg = stage1_error(&nsp, &out.join("no-such-prod.keys"));
    assert!(
        msg.contains("console keys") && msg.contains("no-such-prod.keys"),
        "{msg}"
    );
}

/// A `prod.keys` without `header_key` is not a key file: said plainly, before anything is written.
#[test]
fn a_keys_file_without_header_key_is_refused() {
    let out = scratch("badkeys");
    let nsp = out.join("Game.nsp");
    std::fs::write(&nsp, pfs0(&[("a.nca", 16)])).unwrap();
    let keys = out.join("prod.keys");
    std::fs::write(&keys, "master_key_00 = 00000000000000000000000000000000\n").unwrap();
    let msg = stage1_error(&nsp, &keys);
    assert!(msg.contains("header_key"), "{msg}");
}

/// A file that is neither: named as such, not half-read.
#[test]
fn a_file_that_is_not_a_container_is_refused() {
    let out = scratch("garbage");
    let p = out.join("Game.nsp");
    std::fs::write(&p, vec![0u8; 0x100]).unwrap();
    let msg = stage1_error(&p, &out.join("prod.keys"));
    assert!(msg.contains("not a .nsp / .xci container"), "{msg}");
}

/// A container of several applications (a collection's SuperNSP), read by stage 1: `nsp_title` (`--title`) builds that application, merged with its own update
/// found in the same file; without it, the largest application, the others logged.  Synthetic (test keys): two titles, the smaller one's update first in the file.
#[test]
fn a_collection_builds_the_title_asked_with_its_own_update() {
    use hc_vfs::testgen as g;
    const A: u64 = 0x0100_0000_000A_0000;
    const B: u64 = 0x0100_0000_000B_0000;
    let a = g::title_set(A, "a0", "Game A", 300_000, 0x50000, true);
    let b = g::title_set(B, "b0", "Game B", 1_000, 0x30000, false);
    let dir = scratch("collection");
    let mut entries = b.update_entries();
    entries.extend([b.base.clone(), b.control.clone(), b.base_meta.clone()]);
    entries.extend(a.entries());
    let nsp = dir.join("Collection.nsp");
    std::fs::write(&nsp, g::pfs0_owned(&entries)).unwrap();
    let keys = dir.join("prod.keys");
    std::fs::write(&keys, g::keys_text()).unwrap();
    for (title, set) in [(Some(B), &b), (None, &a), (Some(A), &a)] {
        let out = dir.join(format!("out-{title:?}"));
        let (mut ctx, log) = ctx_for(&nsp, &keys, &out);
        if let Some(t) = title {
            ctx.cfg.set("nsp_title", format!("{t:016X}"));
        }
        let r = NspStage
            .run(&mut ctx)
            .expect("stage 1 reads the collection");
        assert!(matches!(r, StageOutcome::Done), "{r:?}");
        let text = log.text();
        assert!(
            log.any(|l| l.starts_with(&format!(
                "nsp: title {:016X}, version {}.0.0",
                set.app,
                set.update_version >> 16
            ))),
            "{text}"
        );
        assert!(
            log.any(|l| l.contains("SuperXCI update auto-detected")),
            "{text}"
        );
        assert!(
            log.any(|l| l == "nsp: 2 applications in this container"
                || l.starts_with("nsp: 2 applications in this container (")),
            "{text}"
        );
        assert_eq!(
            std::fs::read(out.join("control.nacp")).unwrap(),
            g::nacp_named(&set.name)
        );
        assert_eq!(
            std::fs::read(out.join("ExeFS/main")).unwrap(),
            format!("MAIN-{}", set.name).into_bytes(),
            "the ExeFS of this title's own update"
        );
        let img = std::fs::read(out.join("RomFS.img")).unwrap();
        assert_eq!(&img[..8], b"DMROMFS1");
        assert_eq!(
            &img[32..32 + set.image.len()],
            &set.image[..],
            "{:016X}",
            set.app
        );
    }
    // a title the container does not hold is refused by name
    let out = dir.join("out-unknown");
    let (mut ctx, _log) = ctx_for(&nsp, &keys, &out);
    ctx.cfg.set("nsp_title", "01000000000C0000");
    let msg = match NspStage.run(&mut ctx) {
        Err(PipelineError::Failed(m)) => m,
        r => panic!("{r:?}"),
    };
    assert!(
        msg.contains("01000000000C0000") && msg.contains("01000000000A0000"),
        "{msg}"
    );
}

/// A program's offline pages are its own: stage 1 puts each sibling's in `program/<n>/html` (the launcher here has none). Pages that cannot be read (here sealed with a
/// ticket the container lacks) cost the pages, never the program. Synthetic (test keys).
#[test]
fn a_collection_s_programs_get_their_own_offline_pages() {
    use hc_vfs::testgen as g;
    const APP: u64 = 0x0100_0000_000A_0000;
    let pages = [("/html-document/pause.html", b"<html>pause</html>".to_vec())];
    for (tag, page, got) in [
        ("pages", g::data_nca(3, APP + 1, &pages), true),
        (
            "sealed",
            g::data_nca_ticketed(3, APP + 1, [0x5a; 16], &[0x21; 16], &pages),
            false,
        ),
    ] {
        let dir = scratch(tag);
        let mut entries = g::title_set(APP, "c0", "Collection", 1_000, 0x30000, true).entries();
        entries.push((format!("{:032x}.nca", 0xfeed_u32), page));
        let nsp = dir.join("Collection.nsp");
        std::fs::write(&nsp, g::pfs0_owned(&entries)).unwrap();
        let keys = dir.join("prod.keys");
        std::fs::write(&keys, g::keys_text()).unwrap();
        let out = dir.join("extract");
        let (mut ctx, log) = ctx_for(&nsp, &keys, &out);
        NspStage
            .run(&mut ctx)
            .unwrap_or_else(|e| panic!("{e:?} {}", log.text()));
        assert_eq!(
            std::fs::read(out.join("program/1/ExeFS/main")).unwrap(),
            b"SUB-PROGRAMME",
            "{}",
            log.text()
        );
        assert_eq!(
            out.join("program/1/html/html0/html-document/pause.html")
                .is_file(),
            got,
            "{}",
            log.text()
        );
        assert_eq!(
            log.any(|l| l.contains("read again without its offline pages")),
            !got,
            "{}",
            log.text()
        );
        assert!(!out.join("html").exists(), "{}", log.text());
    }
}

/// A sibling program never runs on the launcher's RomFS: one that has none gets an empty image, and one whose RomFS cannot be written (damaged here, a full phone the same) stops the
/// build with its name, as the launcher's own does. Synthetic (test keys).
#[test]
fn a_collection_s_program_never_goes_without_a_romfs() {
    use hc_vfs::testgen as g;
    const APP: u64 = 0x0100_0000_000A_0000;
    let (plain, hash) = g::hashed_exefs(b"SUB-PROGRAMME");
    let exefs = g::Section {
        fs_type: 1,
        encryption: 3,
        upper: 0,
        ivfc: Some(hash),
        patch_info: None,
        compression: None,
        plain,
    };
    let bare = g::nca_titled(0, APP + 1, None, &[exefs], 0xC00, &|_, start, b| {
        hc_vfs::ctr::Ctr::decrypt(&g::CONTENT_KEY, 0, start, b)
    });
    let mut damaged = g::title_set(APP, "c0", "Collection", 1_000, 0x30000, true)
        .sub
        .unwrap()
        .1;
    let tables = damaged.len() - 0x400;
    damaged[tables..].fill(0xA5);
    for (tag, program) in [("bare", bare), ("damaged", damaged)] {
        let dir = scratch(tag);
        let mut set = g::title_set(APP, "c0", "Collection", 1_000, 0x30000, true);
        set.sub.as_mut().unwrap().1 = program;
        let nsp = dir.join("Collection.nsp");
        std::fs::write(&nsp, g::pfs0_owned(&set.entries())).unwrap();
        let keys = dir.join("prod.keys");
        std::fs::write(&keys, g::keys_text()).unwrap();
        let out = dir.join("extract");
        let (mut ctx, log) = ctx_for(&nsp, &keys, &out);
        let r = NspStage.run(&mut ctx);
        if tag == "bare" {
            r.unwrap_or_else(|e| panic!("{e:?} {}", log.text()));
            assert_eq!(romfs_data_len(&out.join("program/1/RomFS.img")), 0);
        } else {
            let Err(PipelineError::Failed(why)) = r else {
                panic!("{r:?} {}", log.text());
            };
            assert!(
                why.contains("sibling program 1 (01000000000A0001): RomFS.img: "),
                "{why}"
            );
        }
    }
}

/// A program the update adds on its own (XCOM 2: War of the Chosen) is a CTR-Ex programme with no base: it is read as the update's merge reads it, with its
/// RomFS. Synthetic (test keys).
#[test]
fn a_program_the_update_adds_keeps_its_romfs() {
    use hc_vfs::testgen as g;
    const APP: u64 = 0x0100_0000_000A_0000;
    let image = g::romfs(&[("wotc.bin", b"STANDALONE-UPDATE-PROGRAM".to_vec())], &[]);
    let (plain, hash) = g::hashed_exefs(b"SUB-PROGRAMME");
    let exefs = g::Section {
        fs_type: 1,
        encryption: 3,
        upper: 0,
        ivfc: Some(hash),
        patch_info: None,
        compression: None,
        plain,
    };
    let dir = scratch("standalone");
    let mut set = g::title_set(APP, "c0", "Collection", 1_000, 0x30000, true);
    set.sub.as_mut().unwrap().1 = g::retitled(g::standalone_patch_nca(exefs, &image), APP + 1);
    let nsp = dir.join("Collection.nsp");
    std::fs::write(&nsp, g::pfs0_owned(&set.entries())).unwrap();
    let keys = dir.join("prod.keys");
    std::fs::write(&keys, g::keys_text()).unwrap();
    let out = dir.join("extract");
    let (mut ctx, log) = ctx_for(&nsp, &keys, &out);
    NspStage
        .run(&mut ctx)
        .unwrap_or_else(|e| panic!("{e:?} {}", log.text()));
    assert_eq!(
        std::fs::read(out.join("program/1/ExeFS/main")).unwrap(),
        b"SUB-PROGRAMME",
        "{}",
        log.text()
    );
    assert!(
        romfs_data_len(&out.join("program/1/RomFS.img")) > 0,
        "{}",
        log.text()
    );
}
