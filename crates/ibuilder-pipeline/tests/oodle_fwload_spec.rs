//! Stage 3's in-process Oodle decoder (`sys::oodle::InProcessOodleProvider`) and the record of the framework images this process loaded (`sys::fwload`): a framework whose
//! `dlopen` succeeded is in the process for good (dyld never unloads it), so it is recorded even when what follows the `dlopen` fails (a missing `dm_oodle_*` symbol, a refused
//! `dm_oodle_open`). Otherwise a framework rebuilt at the same path passed the check and a later `dlopen` ran the first image's code. The decoder of the rebuilt framework is then
//! loaded from a copy at a path of its own (the build goes on without reopening the app); the boot of that path stays refused. Own test binary: the record is process-wide.
//! Skipped when clang is not installed.

use ibuilder_pipeline::adapters::OodleProvider;
use ibuilder_pipeline::log::MemLog;
use ibuilder_pipeline::sys::fwload;
use ibuilder_pipeline::sys::oodle::InProcessOodleProvider;
use ibuilder_pipeline::testutil::{TempDir, write};
use std::process::Command;

/// A host built without engine-patches-next/0557: it loads, and has no `dm_oodle_open`.
const HOST_WITHOUT_OODLE_C: &str = "int dm_host_probe_boot(const char *a, const char *b, const char *c) { (void) a; (void) b; (void) c; return 0; }\n";

/// Another build, with the in-process decoder API (0557): its "decoder" copies the bytes, so the test sees this image's code ran, not the first one's.
const HOST_WITH_OODLE_C: &str = "#include <string.h>\n\
int dm_host_probe_boot(const char *a, const char *b, const char *c) { (void) a; (void) b; (void) c; return 1; }\n\
int dm_oodle_open(const char *flat, const char *mods, char *err, unsigned long cap) { (void) flat; (void) mods; (void) err; (void) cap; return 0; }\n\
long long dm_oodle_decode(const void *in, long long n, void *out, long long cap, int lzna) { (void) lzna; if (n > cap) return -1; memcpy(out, in, (size_t) n); return n; }\n\
void dm_oodle_close(void) {}\n";

/// A third build whose "decoder" XORs each byte with 1, proving a second distinct Oodle game in the same session runs its own code.
const HOST_WITH_OODLE_XOR_C: &str = "int dm_host_probe_boot(const char *a, const char *b, const char *c) { (void) a; (void) b; (void) c; return 2; }\n\
int dm_oodle_open(const char *flat, const char *mods, char *err, unsigned long cap) { (void) flat; (void) mods; (void) err; (void) cap; return 0; }\n\
long long dm_oodle_decode(const void *in, long long n, void *out, long long cap, int lzna) { (void) lzna; if (n > cap) return -1; const unsigned char *s = in; unsigned char *d = out; for (long long i = 0; i < n; i++) d[i] = (unsigned char)(s[i] ^ 1); return n; }\n\
void dm_oodle_close(void) {}\n";

fn build_dylib(src: &std::path::Path, out: &std::path::Path) {
    let cc = Command::new("clang")
        .args(["-dynamiclib", "-o"])
        .arg(out)
        .arg(src)
        .output()
        .unwrap();
    assert!(
        cc.status.success(),
        "{}",
        String::from_utf8_lossy(&cc.stderr)
    );
}

#[test]
fn a_framework_loaded_by_the_oodle_decoder_is_recorded_even_when_its_open_fails() {
    if Command::new("clang").arg("--version").output().is_err() {
        ibuilder_testkit::skip("clang is not installed");
        return;
    }
    let d = TempDir::new("oodle-fwload");
    let src = d.path().join("host.c");
    write(&src, HOST_WITHOUT_OODLE_C);
    let fw = d.path().join("DmGameProbe.framework/DmGameProbe");
    std::fs::create_dir_all(fw.parent().unwrap()).unwrap();
    build_dylib(&src, &fw);
    let flat = d.path().join("extract/flat");
    std::fs::create_dir_all(&flat).unwrap();

    let log = MemLog::new();
    let err = match InProcessOodleProvider.open(&fw, &flat, "main", &*log) {
        Ok(_) => panic!("a host without dm_oodle_open cannot give a decoder"),
        Err(e) => e.to_string(),
    };
    assert!(err.contains("lacks dm_oodle_open"), "{err}");

    // the next build writes another framework at the same path: dyld would still return the image loaded above
    let src2 = d.path().join("host2.c");
    write(&src2, HOST_WITH_OODLE_C);
    let fresh = d.path().join("fresh.dylib");
    build_dylib(&src2, &fresh);
    std::fs::remove_file(&fw).unwrap();
    std::fs::copy(&fresh, &fw).unwrap();
    let id = fwload::identify(&fw, None).unwrap();
    let refused =
        fwload::check(&id).expect_err("the boot must refuse: the loaded image is not this file");
    assert!(refused.contains("already loaded"), "{refused}");

    // the decoder of the rebuilt framework comes from a copy at a path of its own: this build's code runs, without reopening the app
    let session = match InProcessOodleProvider.open(&fw, &flat, "main", &*log) {
        Ok(s) => s,
        Err(e) => panic!("the rebuilt framework's decoder must load from a copy: {e}"),
    };
    let decoded = (session.decode_fn())(b"abc", 3, false).expect("this build's decoder ran");
    assert_eq!(decoded, b"abc");
    drop(session);
    let copy = d
        .path()
        .join(".oodle-load")
        .read_dir()
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
        .join("DmGameProbe.framework/DmGameProbe");
    assert!(copy.exists(), "{}", copy.display());
    assert!(
        log.text().contains("loaded from a copy"),
        "the log says where the decoder came from: {}",
        log.text()
    );
    // the boot of the framework's own path still needs a new process
    let id = fwload::identify(&fw, None).unwrap();
    assert!(fwload::check(&id).is_err());

    // opening the SAME rebuilt framework a second time in the same session reuses the live copy (same inode, never unlinked under dyld)
    use std::os::unix::fs::MetadataExt;
    let ino_copy2 = std::fs::metadata(&copy).unwrap().ino();
    let session2 = InProcessOodleProvider
        .open(&fw, &flat, "main", &*log)
        .expect("second open of the same rebuilt framework must succeed");
    assert_eq!(
        (session2.decode_fn())(b"xyz", 3, false).unwrap(),
        b"xyz"
    );
    drop(session2);
    assert_eq!(
        std::fs::metadata(&copy).unwrap().ino(),
        ino_copy2,
        "re-opening the same build must reuse its live copy without unlinking it"
    );

    // a third distinct framework in the same session gets its own copy, runs its own code, and leaves the live 2nd copy intact on disk
    let src3 = d.path().join("host3.c");
    write(&src3, HOST_WITH_OODLE_XOR_C);
    let fresh3 = d.path().join("fresh3.dylib");
    build_dylib(&src3, &fresh3);
    std::fs::remove_file(&fw).unwrap();
    std::fs::copy(&fresh3, &fw).unwrap();
    let session3 = InProcessOodleProvider
        .open(&fw, &flat, "main", &*log)
        .expect("a third distinct Oodle build must load from its own copy");
    assert_eq!(
        (session3.decode_fn())(b"abc", 3, false).unwrap(),
        vec![b'a' ^ 1, b'b' ^ 1, b'c' ^ 1],
        "the third build's own decoder must run"
    );
    drop(session3);
    assert!(
        copy.exists() && std::fs::metadata(&copy).unwrap().ino() == ino_copy2,
        "the previous live-mapped copy must stay intact while mapped in this session"
    );
    assert!(fwload::check(&fwload::identify(&fw, None).unwrap()).is_err());
}
