//! Stage 4: write the framework with no linker (4a, `assemble.py`'s job, behind `Assembler`), then sign it in process (4b, behind `Signer`; zsign on the phone).

use crate::adapters::{AssembleRequest, SignOutcome};
use crate::ctx::Ctx;
use crate::error::{PipelineError, Result};
use crate::markers::write_framework_stamp;
use crate::memory::{mem_line, release_memory};
use crate::rewrite::patched_dir;
use crate::stage::write_stage;
use crate::util::{is_dir, is_file, list_names, rmtree};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// zsign hashes the framework's Info.plist into the signature and writes the resource seal, so the framework dir needs one.
pub const INFO_PLIST: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\"><dict><key>CFBundleExecutable</key><string>DmGameProbe</string><key>CFBundleIdentifier</key><string>dev.nxpocket.DmGameProbe</string><key>CFBundlePackageType</key><string>FMWK</string></dict></plist>\n";

/// `flat/`: `<name>.patched.bin` + `.fixups.tsv` per module, and the rewriter's other tables (`.gates.tsv` and the rest -- without them the host reports "gates 0" and aborts with "unknown gate").
/// Rebuilt fresh so no stale hard-link survives. Hard links, not copies: nothing writes these files in place (the boot reads them, a new chain removes flat/ first), and a copy kept a second full
/// set of the rewritten modules on the phone (a large main is over 100 MB). Returns the number of files linked.
pub fn make_flat(patched: &Path, flat: &Path, modules: &[String]) -> Result<usize> {
    rmtree(flat);
    fs::create_dir_all(flat)
        .map_err(|e| PipelineError::io(format!("create {}", flat.display()), e))?;
    let mut linked = 0;
    for m in modules {
        let d = patched.join(m);
        if !is_dir(&d) {
            return Err(PipelineError::missing(format!(
                "the rewrite wrote no {m} in {}",
                d.display()
            )));
        }
        for name in list_names(&d) {
            let to = flat.join(&name);
            if fs::hard_link(d.join(&name), &to).is_err() {
                fs::copy(d.join(&name), &to)
                    .map_err(|e| PipelineError::io(format!("copy {name} into flat/"), e))?;
            }
            linked += 1;
        }
    }
    let missing = flat_missing(flat, modules);
    if !missing.is_empty() {
        return Err(PipelineError::missing(format!(
            "flat/ is missing {missing:?}"
        )));
    }
    Ok(linked)
}

/// Whether `<module>.fixups.tsv` declares `# ARCH\t32` (arm32_xlate outputs).
fn fixups_is_arm32(path: &Path) -> bool {
    let Ok(text) = fs::read_to_string(path) else {
        return false;
    };
    text.lines().any(|line| {
        let Some(rest) = line.strip_prefix("# ") else {
            return false;
        };
        let mut parts = rest.split_whitespace();
        parts.next() == Some("ARCH") && parts.next() == Some("32")
    })
}

/// The files the host needs in `flat/` for `modules` (AArch64: `.patched.bin`, `.fixups.tsv`, `.gates.tsv`;
/// ARM32: `.bin`, `.tr.bin`, `.tr.idx`, `.fixups.tsv`) that are not there.
fn flat_missing(flat: &Path, modules: &[String]) -> Vec<String> {
    let mut missing = Vec::new();
    for m in modules {
        let exts: &[&str] = if fixups_is_arm32(&flat.join(format!("{m}.fixups.tsv"))) {
            &[".bin", ".tr.bin", ".tr.idx", ".fixups.tsv"]
        } else {
            &[".patched.bin", ".fixups.tsv", ".gates.tsv"]
        };
        for s in exts {
            let name = format!("{m}{s}");
            if !is_file(&flat.join(&name)) {
                missing.push(name);
            }
        }
    }
    missing
}

/// The modules a `flat/` holds (a `<module>.patched.bin` or `<module>.tr.bin` each), for a game whose profile names none: those of `listed` first, in its order, then the others, `main` first and
/// the rest in name order (`chain::modules_of`'s order).
pub fn flat_modules(flat: &Path, listed: &[String]) -> Vec<String> {
    let mut found: Vec<String> = list_names(flat)
        .into_iter()
        .filter_map(|n| {
            n.strip_suffix(".patched.bin")
                .or_else(|| n.strip_suffix(".tr.bin"))
                .map(String::from)
        })
        .filter(|m| !m.is_empty())
        .collect();
    found.sort_by(|a, b| (a != "main", a).cmp(&(b != "main", b)));
    found.dedup();
    let mut out: Vec<String> = listed
        .iter()
        .filter(|m| found.contains(m))
        .cloned()
        .collect();
    out.extend(found.into_iter().filter(|m| !listed.contains(m)));
    out
}

/// What the signer's rc means. The shim's rc is the CAUSE, not zsign's verdict: 10 no embedded.mobileprovision, 11 unreadable, 12 no certificate in this app's Keychain, 13 the item carries no .p12,
/// 14 the .p12's passphrase does not fit the shim's buffer, 20 zsign itself refused (err then holds its message). Saying "zsign refused" for 12 named the wrong component for a whole device run.
pub fn sign_failure_reason(rc: i32, err: &str) -> String {
    match rc {
        10 => "this bundle has no embedded.mobileprovision (an unsigned build, or a simulator install)".into(),
        11 => "embedded.mobileprovision could not be read".into(),
        12 => "no signing certificate in THIS app's Keychain -- import your .p12 with \"Certificate (.p12)\" and run again".into(),
        13 => "the Keychain item holds no .p12".into(),
        14 => "the .p12's passphrase is longer than 511 bytes (UTF-8): the app cannot hand it to the signer whole -- re-import the certificate with a shorter passphrase".into(),
        _ => format!("zsign refused the framework: {}", if err.is_empty() { "(no message)" } else { err }),
    }
}

/// What the framework stamp says (`signature=`) of a framework signed AD HOC because this install had no signing identity: built for export only (Export as its own app; the
/// installer re-signs the IPA). The app shows such a build with Export IPA and no Play, and a boot refuses it (iOS would refuse to map it from Documents).
pub const EXPORT_ONLY_SIGNATURE: &str = "adhoc-export";

/// What the framework stamp says (`signature=`) of a framework signed AD HOC under a transient JIT session (`CS_DEBUGGED`): playable while JIT is active, re-checked at boot
/// so launching later without JIT gives a clear message instead of failing `dlopen` (C-8.1.1). `trollstore` and `mac` stay stably playable without this stamp.
pub const RELAXED_JIT_SIGNATURE: &str = "adhoc-relaxed:jit";

/// The signer's rc that means "no signing identity on this install", not "a broken one": 10 no embedded.mobileprovision, 12 no certificate in this app's Keychain, 13 the
/// item carries no .p12. Stage 4b then signs the framework ad hoc (`Signer::sign_adhoc`) instead of failing: the game can be exported (the installer re-signs every executable
/// of an IPA), and importing the .p12 later lets the app sign it again to play. 11 (unreadable), 14 (a passphrase that does not fit) and 20 (zsign refused) are a .p12 that is
/// there and could not be used: those still fail, so the player fixes the certificate instead of getting an export-only build without being told why.
pub fn adhoc_fallback(rc: i32) -> bool {
    matches!(rc, 10 | 12 | 13)
}

/// The log line of a sign outcome (`stage 4b sign rc=... mode=... identifier=...`), `what` is "sign" or "sign ad hoc".
fn outcome_line(what: &str, r: &SignOutcome) -> String {
    format!(
        "stage 4b {what} rc={} mode={} identifier={}{}",
        r.rc,
        r.mode,
        r.identifier,
        if r.err.is_empty() {
            String::new()
        } else {
            format!(": {}", r.err)
        }
    )
}

/// The config's `framework_out` (`Documents/DmGameProbe.framework/DmGameProbe`).
fn framework_out(ctx: &Ctx) -> Result<PathBuf> {
    Ok(PathBuf::from(ctx.cfg.get("framework_out").ok_or_else(
        || PipelineError::missing("framework_out is not in the config"),
    )?))
}

/// `do_assemble`: stage 4a assembles, 4b signs, then stamps `Documents/gameapp.framework` (when stage 3 did not fail). Returns `(framework, flat)`.
pub fn do_assemble(ctx: &mut Ctx) -> Result<(PathBuf, PathBuf)> {
    let r = do_assemble_unstamped(ctx)?;
    stamp_framework(ctx);
    Ok(r)
}

/// Stage 4a + 4b without writing `Documents/gameapp.framework` yet: used by Oodle pre-assembly in stage 3 so a subsequent stage-3
/// failure, pause, cancel or Jetsam kill never leaves a stamped « Ready » framework without a shader library. Still releases memory after signing.
pub(crate) fn do_assemble_unstamped(ctx: &mut Ctx) -> Result<(PathBuf, PathBuf)> {
    let modules = ctx.cfg.modules();
    let patched = patched_dir(ctx);
    let host = crate::adapters::host_dylib(&ctx.cfg)?;
    let out = framework_out(ctx)?;
    // Reclaim any stale `.oodle-load` copies from earlier sessions (never touching copies mapped in this process)
    // before rewriting `DmGameProbe.framework` (which would otherwise make an earlier session's APFS clone diverge on disk).
    #[cfg(unix)]
    crate::sys::oodle::prune_unused_copies(&out);
    if let Some(p) = out.parent() {
        fs::create_dir_all(p)
            .map_err(|e| PipelineError::io(format!("create {}", p.display()), e))?;
    }
    ctx.log(&format!(
        "stage 4a assemble: host {} + {} -> {}",
        host.display(),
        patched.display(),
        out.display()
    ));
    write_stage(
        &ctx.docs,
        4,
        5,
        "assembling the framework (host + modules, no linker)",
        Some(&*ctx.log),
    );
    let flat = Path::new(ctx.cfg.get_or("extract_out", "")).join("flat");
    let linked = make_flat(&patched, &flat, &modules)?;
    ctx.log(&format!(
        "stage 4a flat/: {linked} files from {}",
        patched.display()
    ));
    assemble_and_sign(ctx, &host, &out, &flat, &modules)?;
    release_memory("after-sign", &*ctx.log, &*ctx.mem);
    Ok((out, flat))
}

/// A hot re-assembly (`chain::reassemble_only`, after the engine host changed): the framework again from the `flat/` already there, with `modules`, never from `extract/rewrite/`.
/// That folder belongs to the last game BUILT, while `flat/` (and `profile.tsv`) are the active game's -- a build slot restores them, not the rewrite: rebuilding `flat/` from it
/// grafted another game's modules onto this one (or, for a game whose modules the rewrite lacks, failed after `flat/` was already deleted). `flat/` is not touched; the framework
/// is assembled and signed in a folder aside and replaces the one in place only once it is signed, so a failure leaves the game as it was. Returns `(framework, flat)`.
pub fn reassemble_from_flat(
    ctx: &mut Ctx,
    flat: &Path,
    modules: &[String],
) -> Result<(PathBuf, PathBuf)> {
    let host = crate::adapters::host_dylib(&ctx.cfg)?;
    let out = framework_out(ctx)?;
    #[cfg(unix)]
    crate::sys::oodle::prune_unused_copies(&out);
    let missing = flat_missing(flat, modules);
    if modules.is_empty() || !missing.is_empty() {
        return Err(PipelineError::failed(format!(
            "réassemblage impossible : {} ne contient pas tous les modules du jeu ({}) -- reconstruis le jeu",
            flat.display(),
            if modules.is_empty() {
                "aucun module".to_string()
            } else {
                format!("manquent {missing:?}")
            }
        )));
    }
    let (Some(fw_dir), Some(fw_name), Some(exe)) = (
        out.parent(),
        out.parent().and_then(Path::file_name),
        out.file_name(),
    ) else {
        return Err(PipelineError::failed(format!(
            "framework_out {} is not <folder>/<executable>",
            out.display()
        )));
    };
    // the folder aside keeps the framework's own name (the signer seals the folder as it is)
    let staging_root = fw_dir.with_file_name(".reassembly");
    let prev_old = staging_root.join(format!("{}.old", fw_name.to_string_lossy()));
    if !fw_dir.exists() && prev_old.exists() {
        // Recover a framework moved aside if the process was killed between the two renames.
        let _ = fs::rename(&prev_old, fw_dir);
    }
    rmtree(&staging_root);
    let staged_dir = staging_root.join(fw_name);
    fs::create_dir_all(&staged_dir)
        .map_err(|e| PipelineError::io(format!("create {}", staged_dir.display()), e))?;
    let staged = staged_dir.join(exe);
    ctx.log(&format!(
        "stage 4a re-assembly: host {} + {} ({}) -> {} (the framework in place is replaced once this one is signed)",
        host.display(),
        flat.display(),
        modules.join(" "),
        staged.display()
    ));
    write_stage(
        &ctx.docs,
        4,
        5,
        "assembling the framework (host + modules, no linker)",
        Some(&*ctx.log),
    );
    if let Err(e) = assemble_and_sign(ctx, &host, &staged, flat, modules) {
        rmtree(&staging_root);
        return Err(e);
    }
    // the swap: the old folder aside, the new one in, the old one gone (put back when the new one cannot go in)
    let old = staging_root.join(format!("{}.old", fw_name.to_string_lossy()));
    let had_old = fw_dir.exists();
    if had_old && let Err(e) = fs::rename(fw_dir, &old) {
        rmtree(&staging_root);
        return Err(PipelineError::io(
            format!("move {} aside", fw_dir.display()),
            e,
        ));
    }
    if let Err(e) = fs::rename(&staged_dir, fw_dir) {
        let rollback_failed = had_old && fs::rename(&old, fw_dir).is_err();
        if rollback_failed {
            rmtree(&staged_dir);
            return Err(PipelineError::io(
                format!(
                    "move the re-assembled framework to {} (original preserved at {})",
                    fw_dir.display(),
                    old.display()
                ),
                e,
            ));
        }
        rmtree(&staging_root);
        return Err(PipelineError::io(
            format!("move the re-assembled framework to {}", fw_dir.display()),
            e,
        ));
    }
    rmtree(&staging_root);
    ctx.log(&format!(
        "stage 4a re-assembly: {} replaced",
        fw_dir.display()
    ));
    finish_framework(ctx);
    Ok((out, flat.to_path_buf()))
}

/// 4a's assembly of `flat/` with `modules` into `out`, then 4b's signature of its folder.
fn assemble_and_sign(
    ctx: &mut Ctx,
    host: &Path,
    out: &Path,
    flat: &Path,
    modules: &[String],
) -> Result<()> {
    mem_line("before-assemble", &*ctx.log, &*ctx.mem);
    let t0 = Instant::now();
    let asm = ctx.adapters.assembler.clone();
    let info = asm.assemble(
        &AssembleRequest {
            host,
            out,
            flat,
            modules,
        },
        &ctx.view(),
    )?;
    let size = fs::metadata(out).map(|m| m.len()).unwrap_or(0);
    ctx.log(&format!(
        "stage 4a assemble ok: {size} bytes, {} load commands ({:.1}s)",
        info.ncmds
            .map(|n| n.to_string())
            .unwrap_or_else(|| "?".into()),
        t0.elapsed().as_secs_f64()
    ));
    mem_line("after-assemble", &*ctx.log, &*ctx.mem);

    // 4b: sign, IN-PROCESS. zsign hashes the framework's Info.plist into the signature and writes the resource seal, so the framework dir needs one.
    let framework_dir = out.parent().unwrap_or(Path::new("")).to_path_buf();
    let exe = out
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let plist = framework_dir.join("Info.plist");
    if !is_file(&plist) {
        fs::write(&plist, INFO_PLIST)
            .map_err(|e| PipelineError::io(format!("write {}", plist.display()), e))?;
        ctx.log(&format!(
            "stage 4b framework Info.plist written ({} bytes)",
            INFO_PLIST.len()
        ));
    }
    // 4b, not 5: the boot is step 5. Both read 5/5 once, which parked the UI's progress bar at the boot's mark through the signing.
    write_stage(
        &ctx.docs,
        4,
        5,
        "signing the framework in-process (zsign, no codesign)",
        Some(&*ctx.log),
    );
    ctx.log(&format!(
        "stage 4b sign (in-process zsign): {}/{exe}",
        framework_dir.display()
    ));
    let t0 = Instant::now();
    let signer = ctx.adapters.signer.clone();
    let mut r = signer.sign(&framework_dir, &exe, &ctx.view());
    ctx.log(&outcome_line("sign", &r));
    // No identity on this install (no .p12 imported): the framework is signed ad hoc instead of failing the build, and stamped "export only" (the app offers Export IPA, whose
    // installer re-signs it; importing the .p12 later offers "Sign again to play"). A signer with no ad hoc mode keeps the failure below. With an identity nothing here runs.
    if r.rc != 0
        && adhoc_fallback(r.rc)
        && let Some(a) = signer.sign_adhoc(&framework_dir, &exe, &ctx.view())
    {
        ctx.log(&format!(
            "stage 4b no signing identity here (rc={}: {}): the framework is signed AD HOC instead -- built for export only: Export as its own app works now (the installer re-signs the IPA); to play inside iBuilder, import your .p12 and sign it again",
            r.rc,
            sign_failure_reason(r.rc, &r.err)
        ));
        ctx.log(&outcome_line("sign ad hoc", &a));
        if a.rc == 0 {
            ctx.export_only = true;
            r = a;
        } else {
            let why = format!(
                "{}; the ad hoc signature (export only) failed too: {}",
                sign_failure_reason(r.rc, &r.err),
                sign_failure_reason(20, &a.err)
            );
            ctx.log(&format!("stage 4b sign FAILED (rc={}): {why}", r.rc));
            return Err(PipelineError::failed(format!(
                "stage 4b sign failed (rc={}): {why}",
                r.rc
            )));
        }
    }
    if r.rc == 0
        && cfg!(all(target_os = "ios", not(target_abi = "sim")))
        && adhoc_mode_is_export_only(&r.mode)
    {
        ctx.export_only = true;
    }
    if r.rc == 0 && adhoc_mode_is_relaxed_jit(&r.mode) {
        ctx.relaxed_jit = true;
    }
    if r.rc == 0 {
        #[cfg(test)]
        let _guard = crate::sys::boot::SIGNING_CERT_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        crate::sys::boot::set_has_signing_cert(Some(
            !ctx.export_only && !r.mode.to_ascii_lowercase().contains("adhoc"),
        ));
    }
    let dt = t0.elapsed().as_secs_f64();
    let size = fs::metadata(out).map(|m| m.len()).unwrap_or(0);
    if r.rc != 0 {
        let why = sign_failure_reason(r.rc, &r.err);
        ctx.log(&format!("stage 4b sign FAILED (rc={}): {why}", r.rc));
        return Err(PipelineError::failed(format!(
            "stage 4b sign failed (rc={}): {why}",
            r.rc
        )));
    }
    ctx.log(&format!(
        "stage 4b signed {} in {dt:.1}s ({:.1} MB) -> {size} bytes",
        r.mode,
        size as f64 / 1048576.0
    ));
    Ok(())
}

/// Writes `Documents/gameapp.framework` unless stage 3 failed to build the shader library (review r4 §4.1).
pub(crate) fn stamp_framework(ctx: &mut Ctx) {
    // only now: a framework that was not signed is not one to boot again; nor one whose game has no shader library (review r4 §4.1: the app reads a stamped framework as "Ready")
    if let Some(why) = crate::chain::shader_library_failure(&ctx.status) {
        ctx.log(&format!("framework stamp: NOT written: stage 3 could not build the shader library ({why}), so this build is not one to play (the app shows the game as not built; a rebuild tries again)"));
    } else {
        write_framework_stamp(ctx);
    }
}

/// True when a signer mode string represents an ad hoc build that cannot be loaded in-process on a
/// stock iOS device (`export_only`). Relaxed environments (`relaxed: jit`, `relaxed: trollstore`,
/// `relaxed: mac`) sign ad hoc with rc 0 and stay playable (`export_only = false`).
pub(crate) fn adhoc_mode_is_export_only(mode: &str) -> bool {
    let lower = mode.to_ascii_lowercase();
    lower.contains("adhoc") && !lower.contains("relaxed:")
}

/// True when a signer mode string represents an ad hoc build signed under transient JIT (`relaxed: jit`).
/// `trollstore` and `mac` are stable environments and return false here.
pub(crate) fn adhoc_mode_is_relaxed_jit(mode: &str) -> bool {
    let lower = mode.to_ascii_lowercase();
    lower.contains("adhoc") && lower.contains("relaxed: jit")
}

/// A framework assembled and signed: stamped (unless its game has no shader library), and the memory given back.
fn finish_framework(ctx: &mut Ctx) {
    stamp_framework(ctx);
    release_memory("after-sign", &*ctx.log, &*ctx.mem);
}

#[cfg(test)]
mod tests {
    use super::{adhoc_mode_is_export_only, adhoc_mode_is_relaxed_jit};

    #[test]
    fn adhoc_mode_is_export_only_exempts_relaxed_environments() {
        assert!(adhoc_mode_is_export_only("adhoc(zsign, no certificate)"));
        assert!(adhoc_mode_is_export_only(
            "adhoc(zsign, no certificate: export only)"
        ));
        assert!(!adhoc_mode_is_export_only(
            "adhoc(zsign, no certificate, relaxed: jit)"
        ));
        assert!(!adhoc_mode_is_export_only(
            "adhoc(zsign, no certificate, relaxed: trollstore)"
        ));
        assert!(!adhoc_mode_is_export_only(
            "adhoc(zsign, no certificate, relaxed: mac)"
        ));
        assert!(!adhoc_mode_is_export_only("device(zsign, in-memory .p12)"));
    }

    #[test]
    fn adhoc_mode_is_relaxed_jit_matches_only_jit() {
        assert!(adhoc_mode_is_relaxed_jit(
            "adhoc(zsign, no certificate, relaxed: jit)"
        ));
        assert!(!adhoc_mode_is_relaxed_jit(
            "adhoc(zsign, no certificate, relaxed: trollstore)"
        ));
        assert!(!adhoc_mode_is_relaxed_jit(
            "adhoc(zsign, no certificate, relaxed: mac)"
        ));
        assert!(!adhoc_mode_is_relaxed_jit("adhoc(zsign, no certificate)"));
        assert!(!adhoc_mode_is_relaxed_jit("device(zsign, in-memory .p12)"));
    }

    #[test]
    fn jit_boot_refusal_blocks_only_when_jit_required_and_absent() {
        assert!(crate::sys::boot::jit_boot_refusal(false, false).is_none());
        assert!(crate::sys::boot::jit_boot_refusal(false, true).is_none());
        assert!(crate::sys::boot::jit_boot_refusal(true, true).is_none());
        let msg = crate::sys::boot::jit_boot_refusal(true, false).unwrap();
        assert!(msg.contains("JIT") && msg.contains(".p12"), "{msg}");
    }
}
