//! The bugs Gemini's cross-review of 16f4fa1 (« lancer un jeu avec le moteur qui l'a construit ») proved, written by Gemini as tests that failed on 16f4fa1.
//! Bug 1a (the config's global `shader_packs=` against the pack folder of the game's flags) is fixed in the app, which rewrites the config at « Jouer »
//! (`PlayConfigLogic`, ios-app/Tests); the boot reads the folder the config names.

mod common;

use common::*;
use ibuilder_pipeline::adapters::{BootHost, BootRequest, BootResult};
use ibuilder_pipeline::boot::{boot_after_build, boot_only};
use ibuilder_pipeline::ctx::View;
use ibuilder_pipeline::markers::write_framework_stamp;
use ibuilder_pipeline::previous_engine::{HYPER_ABI_VERSION, Verdict, verdict};
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

const TID: &str = "0100CCCC00000000";
const OLD: &str = "da51882ee408";
const NEW: &str = "e35f77e5041d";

fn stamp(extra: &str) -> String {
    format!("app_build=B1\nframework_id=F1\ngame=G.nsp\nbuilt=t\ncontent=\n{extra}")
}

fn make_shader_pack_tar(tar_path: &Path, tid: &str, entries: &[(&str, &[u8])]) {
    let f = fs::File::create(tar_path).unwrap();
    let mut b = tar::Builder::new(f);
    for (rel, data) in entries {
        let mut h = tar::Header::new_gnu();
        h.set_size(data.len() as u64);
        h.set_mode(0o644);
        h.set_cksum();
        b.append_data(&mut h, format!("{tid}/{rel}"), *data)
            .unwrap();
    }
    b.finish().unwrap();
}

struct MarkerCapturingBoot {
    saw_old_lib: AtomicBool,
    old_lib_path: std::path::PathBuf,
    write_marker: bool,
}

impl BootHost for MarkerCapturingBoot {
    fn boot(&self, _req: &BootRequest<'_>, v: &View<'_>) -> BootResult {
        self.saw_old_lib
            .store(self.old_lib_path.is_file(), Ordering::SeqCst);
        if self.write_marker {
            ibuilder_pipeline::sys::boot::host_marker_begin(v.docs.root());
        }
        BootResult { stage: 0, guest: 0 }
    }
}

/// BUG 1b (stale `gameapp.config` on active game after app/OTA update):
/// `ChainRunner.bootNow()` does not rewrite `app_build`/`framework_id`/`shader_chain`
/// in `gameapp.config` (only `StoredPaths.refreshConfig()` rebases container UUIDs).
/// When the active game was built by B1/F1, `gameapp.config` still says
/// `app_build=B1`, `framework_id=F1`. Even if `hyper_abi` is incompatible (99 != 1)
/// AND an OTA host is now active in `Documents/engine/active`, `boot_only` compares
/// `stamp` against stale `gameapp.config`, concludes `framework_matches == true`,
/// bypasses `previous_engine_of` completely, boots the incompatible framework, AND
/// writes the active OTA host SHA into `boot.marker` instead of `host=previous`!
#[test]
fn bug1b_stale_gameapp_config_bypasses_previous_engine_abi_guard_and_ota_marker() {
    let mut fx = Fx::new();
    fx.profile(&format!("title_id\t{TID}\n"));
    let fw = fx.p("DmGameProbe.framework/DmGameProbe");
    write(&fw, "fw");
    write(fx.p("extract/flat/main"), "flat");

    // Stamp has an INCOMPATIBLE hyper_abi=99, built by B1/F1.
    let st = stamp(&format!("shader_chain={OLD}\nhyper_abi=99\n"));
    write(fx.p("gameapp.framework"), &st);
    let pack = fx.p(&format!("shaders/{TID}"));
    write(pack.join("shader_map.tsv"), rows(3));
    write(pack.join(format!("b-{OLD}.img")), "OLD_LIB");

    // A new pending OTA host is now active in Documents/engine/active.
    let active_ota_sha = "ab".repeat(32);
    write(fx.p("engine/active"), format!("{active_ota_sha}\n"));

    // Stale gameapp.config left from Game A's build (B1/F1) — never updated by bootNow().
    for (k, v) in [
        ("framework_out", fw.to_string_lossy().to_string()),
        ("app_build", "B1".into()),
        ("framework_id", "F1".into()),
        ("shader_chain", OLD.into()),
        ("modules", "main".into()),
    ] {
        fx.set_cfg(k, &v);
    }
    write(fx.p("gameapp.boot-only"), "boot\n");
    let boot = Arc::new(MarkerCapturingBoot {
        saw_old_lib: AtomicBool::new(false),
        old_lib_path: pack.join(format!("b-{OLD}.img")),
        write_marker: true,
    });
    fx.ctx.adapters.boot = Some(boot);

    let rc = boot_only(&mut fx.ctx);
    // An incompatible hyper_abi=99 framework MUST be refused (rc == 3), never dlopen'd
    // nor blamed on the active OTA host in boot.marker!
    let marker = fs::read_to_string(fx.p("engine/boot.marker")).unwrap_or_default();
    assert_eq!(
        rc, 3,
        "stale gameapp.config bypassed hyper_abi=99 check (rc={rc}) and wrote boot.marker={marker:?}"
    );
}

/// BUG 2 (GL / Vulkan layer games built AFTER 16f4fa1 are always refused):
/// After 16f4fa1, `markers::write_framework_stamp` writes `shader_chain=<app chain>`
/// into EVERY framework stamp (because `ChainRunner.writeConfig` always populates
/// `shader_chain=` from `HyperBuild.plist`, including for GL/Vulkan games).
/// In `previous_engine::verdict`, `crate::layers::layer_of(pack)` is only checked
/// inside `if chain.is_empty()`, so every GL/Vulkan layer game built after 16f4fa1
/// is refused as missing `b-<chain>.img`.
#[test]
fn bug2_gl_vulkan_layer_game_stamped_after_16f4fa1_is_refused() {
    let mut fx = Fx::new();
    fx.set_cfg("app_build", "B1");
    fx.set_cfg("framework_id", "F1");
    fx.set_cfg("game", "VkGame.nsp");
    fx.set_cfg("shader_chain", OLD);
    write_framework_stamp(&fx.ctx);

    let stamp_text = fs::read_to_string(fx.p("gameapp.framework")).unwrap();
    assert!(
        stamp_text.contains(&format!("shader_chain={OLD}")),
        "sanity: 16f4fa1 stamps shader_chain= on every build: {stamp_text}"
    );

    // Valid Vulkan layer pack (no shader_map.tsv, no b-<chain>.img).
    let pack = fx.p(&format!("shaders/classic_v1/{TID}"));
    write(pack.join("vk/vk_shaders.tsv"), "0\tmain\n");
    write(pack.join("pack.txt"), "layer vk 1\n");

    let v = verdict(Some(&stamp_text), &pack, HYPER_ABI_VERSION);
    assert_eq!(
        v,
        Verdict::Bootable {
            chain: String::new()
        },
        "GL/Vulkan layer game stamped by 16f4fa1 must be Bootable, got: {v:?}"
    );
}

/// BUG 4 (DESTRUCTIVE — `install_shader_packs` during previous-engine `boot_only`):
/// If a waiting `Documents/<TID>.shaders.tar` exists (e.g. a Mac/NAS pack for the NEW
/// shader chain imported before rebuilding), tapping Play on the previous-engine game
/// runs `previous_engine_of` FIRST (approving `OLD`), then `ensure_shaders_for_boot`
/// calls `install_shader_packs(ctx)` which atomically REPLACES the whole pack folder,
/// permanently DELETING `b-<OLD>.img`! Because `shader_build=0` then returns `Ok(None)`,
/// `boot_only` still boots the old engine against `b-<NEW>.img` (black screen + data loss).
#[test]
fn bug4_waiting_shader_tar_destroys_previous_engine_library_during_boot_only() {
    let mut fx = Fx::new();
    fx.profile(&format!("title_id\t{TID}\n"));
    let fw = fx.p("DmGameProbe.framework/DmGameProbe");
    write(&fw, "fw");
    write(fx.p("extract/flat/main"), "flat");
    let st = stamp(&format!(
        "shader_chain={OLD}\nhyper_abi={HYPER_ABI_VERSION}\n"
    ));
    write(fx.p("gameapp.framework"), &st);

    let pack = fx.p(&format!("shaders/{TID}"));
    write(pack.join("shader_map.tsv"), rows(3));
    let old_lib = pack.join(format!("b-{OLD}.img"));
    write(&old_lib, "OLD_ENGINE_LIBRARY");

    // A waiting .shaders.tar carrying the NEW app's chain sits in Documents/.
    make_shader_pack_tar(
        &fx.p(&format!("{TID}.shaders.tar")),
        TID,
        &[
            ("shader_map.tsv", rows(3).as_bytes()),
            (&format!("b-{NEW}.img"), b"NEW_ENGINE_LIBRARY"),
        ],
    );

    for (k, v) in [
        ("framework_out", fw.to_string_lossy().to_string()),
        ("app_build", "B2".into()),
        ("framework_id", "F2".into()),
        ("shader_chain", NEW.into()),
        ("modules", "main".into()),
    ] {
        fx.set_cfg(k, &v);
    }
    write(fx.p("gameapp.boot-only"), "boot\n");
    let boot = Arc::new(MarkerCapturingBoot {
        saw_old_lib: AtomicBool::new(false),
        old_lib_path: old_lib.clone(),
        write_marker: false,
    });
    fx.ctx.adapters.boot = Some(boot.clone());

    let rc = boot_only(&mut fx.ctx);
    assert!(
        old_lib.is_file() && boot.saw_old_lib.load(Ordering::SeqCst),
        "boot_only (rc={rc}) destroyed the previous engine's library {} (now on disk: {:?})!",
        old_lib.display(),
        fs::read_dir(&pack)
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect::<Vec<_>>()
    );
    assert_eq!(rc, 0, "{:?}", fx.log.lines());
    assert!(
        fx.p(&format!("{TID}.shaders.tar")).is_file(),
        "the waiting pack stays for the rebuild"
    );
    assert!(
        fx.log
            .contains("not installed by a boot with the game's own engine")
    );
}

/// BUG 5 (`MARKER_HOST` state leak from `boot_only` into `boot_after_build`):
/// `boot_only` sets `MARKER_HOST = Some("previous")` inside `use_previous_engine`
/// and never clears it after returning. `boot_after_build` never calls
/// `set_marker_host(None)`, so a subsequent in-process `boot_after_build` writes
/// `host=previous` into `Documents/engine/boot.marker` instead of the active OTA host!
#[test]
fn bug5_boot_after_build_inherits_stale_previous_marker_host() {
    let mut fx = Fx::new();
    fx.profile(&format!("title_id\t{TID}\n"));
    let fw = fx.p("DmGameProbe.framework/DmGameProbe");
    let flat = fx.p("extract/flat");
    write(&fw, "fw");
    write(flat.join("main"), "flat");

    let active_ota_sha = "cd".repeat(32);
    write(fx.p("engine/active"), format!("{active_ota_sha}\n"));

    // Step 1: a previous-engine boot_only runs and returns (leaves MARKER_HOST = Some("previous")).
    let st = stamp(&format!(
        "shader_chain={OLD}\nhyper_abi={HYPER_ABI_VERSION}\n"
    ));
    write(fx.p("gameapp.framework"), &st);
    let pack = fx.p(&format!("shaders/{TID}"));
    write(pack.join("shader_map.tsv"), rows(3));
    write(pack.join(format!("b-{OLD}.img")), "OLD_LIB");
    for (k, v) in [
        ("framework_out", fw.to_string_lossy().to_string()),
        ("app_build", "B2".into()),
        ("framework_id", "F2".into()),
        ("shader_chain", NEW.into()),
        ("modules", "main".into()),
    ] {
        fx.set_cfg(k, &v);
    }
    write(fx.p("gameapp.boot-only"), "boot\n");
    fx.ctx.adapters.boot = Some(Arc::new(MarkerCapturingBoot {
        saw_old_lib: AtomicBool::new(false),
        old_lib_path: pack.join(format!("b-{OLD}.img")),
        write_marker: false,
    }));
    assert_eq!(boot_only(&mut fx.ctx), 0);

    // Step 2: a fresh build now calls boot_after_build (boot_after_build=1) on the active OTA host.
    fx.set_cfg("boot_after_build", "1");
    fx.ctx.adapters.boot = Some(Arc::new(MarkerCapturingBoot {
        saw_old_lib: AtomicBool::new(false),
        old_lib_path: pack.join(format!("b-{OLD}.img")),
        write_marker: true,
    }));
    boot_after_build(&mut fx.ctx, &fw, &flat);

    let marker = fs::read_to_string(fx.p("engine/boot.marker")).unwrap();
    assert!(
        marker.starts_with(&format!("host={active_ota_sha}\n")),
        "boot_after_build wrote wrong host in boot.marker (leaked MARKER_HOST=Some(\"previous\")): {marker:?}"
    );
}
