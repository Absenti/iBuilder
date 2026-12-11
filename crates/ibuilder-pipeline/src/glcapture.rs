//! NVN games that also draw through OpenGL (Naruto Storm 4: NVN for the game, OpenGL ES for the UI; the profile registers it with `gl_capture.tsv`). Their GLSL is
//! compiled at run time, so no split finds it: the Mac packer boots the game to capture it (`build_ipa_from_nsp.py`, `nvn_gl`). On the phone the boot does the same:
//! `DM_GL_CAPTURE=Documents/glcapture/<id>` makes the host write every source the game compiles (`hle_gl.m sh_capture`, `<key>.vert` / `<key>.frag`), and the next
//! boot translates what was captured into `<pack>/gl/` (`gl/gl_shaders.tsv` and `gl/msl/`), beside the NVN library, where the host's GL layer looks (`<DM_MSL_DIR>/gl/`).
//! The first session draws the UI without those shaders (the host says which are missing); every later one has them. `gl/captured.txt` lists the captures the
//! library was made from, so only new captures make it again (a capture that does not translate is not tried at every boot).

use crate::adapters::LayerRequest;
use crate::ctx::Ctx;
use crate::util::{is_file, read_text, rmtree};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

/// The list of captures the pack's `gl/` was made from
pub const CAPTURED: &str = "gl/captured.txt";

/// `Documents/glcapture/<id>`: kept apart from the pack, so a rebuilt NVN library does not lose what the game compiled
pub fn capture_dir(ctx: &Ctx, tid: &str) -> PathBuf {
    ctx.docs.root().join("glcapture").join(tid)
}

/// Whether the game's profile says it compiles GLSL at run time beside NVN (`gl_capture.tsv` in one of its table folders: the derived one may hold only `game.tsv`)
pub fn wanted(ctx: &Ctx, tid: &str) -> bool {
    crate::profile::table_dir(ctx, tid).is_some()
        && crate::tsv::game_table_sources(&ctx.docs.profile_derived(), &ctx.bundle, tid)
            .iter()
            .any(|d| is_file(&d.join("gl_capture.tsv")))
}

/// The captured sources (`<key>.vert`, `<key>.frag`), sorted; the host's temporary files are not
pub fn captures(dir: &Path) -> BTreeSet<String> {
    let Ok(rd) = fs::read_dir(dir) else {
        return BTreeSet::new();
    };
    rd.flatten()
        .filter_map(|e| e.file_name().to_str().map(str::to_string))
        .filter(|n| {
            n.split_once('.').is_some_and(|(k, ext)| {
                !k.is_empty()
                    && k.bytes().all(|b| b.is_ascii_hexdigit())
                    && matches!(ext, "vert" | "frag")
            })
        })
        .collect()
}

/// The captures that `<pack>/gl/` was not made from
pub fn missing(pack: &Path, have: &BTreeSet<String>) -> Vec<String> {
    let done: BTreeSet<String> = read_text(&pack.join(CAPTURED))
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect();
    have.iter()
        .filter(|n| !done.contains(*n))
        .cloned()
        .collect()
}

/// Before a boot (after `set_shader_pack`): an NVN pack of a game that compiles GLSL gets `gl/` from the captures it lacks, and the boot captures again
/// (`DM_GL_CAPTURE`, unless the environment names a folder). Nothing for any other game. Returns how many shaders `gl/` was made with now.
pub fn prepare(ctx: &Ctx) -> Option<usize> {
    let tid = ctx.title_id()?;
    if !wanted(ctx, &tid) {
        return None;
    }
    let dir = capture_dir(ctx, &tid);
    let made = top_up(ctx, &tid, &dir);
    if !ctx.env.truthy("DM_GL_CAPTURE") {
        if let Err(e) = fs::create_dir_all(&dir) {
            ctx.log(&format!("gl capture: [RED] {}: {e}", dir.display()));
            return made;
        }
        ctx.env.set("DM_GL_CAPTURE", &dir.to_string_lossy());
        ctx.log(&format!(
            "gl capture: the game compiles OpenGL shaders at run time: Documents/glcapture/{tid} keeps them ({} so far), the next boot translates the new ones",
            captures(&dir).len()
        ));
    }
    made
}

fn top_up(ctx: &Ctx, tid: &str, dir: &Path) -> Option<usize> {
    let pack = ctx.shader_packs.join(tid);
    // the NVN library's pack only: a GL / Vulkan layer pack (crate::layers) is the split's, made from the game's files
    if !crate::tsv::map_has_rows(&pack.join("shader_map.tsv")) {
        return None;
    }
    let have = captures(dir);
    let new = missing(&pack, &have);
    if new.is_empty() {
        return None;
    }
    let (Some(backend), Some(tools)) = (ctx.adapters.shaders.clone(), ctx.adapters.tools.clone())
    else {
        return None;
    };
    let work = ctx.shader_packs.join(format!("{tid}.glwork"));
    rmtree(&work);
    let out = work.join("out");
    let jobs = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2)
        .min(4);
    let roots = [dir.to_path_buf()];
    let empty: [PathBuf; 0] = [];
    let req = LayerRequest {
        romfs: dir,
        main_nso: dir,
        dlc: &empty,
        out_dir: &out,
        work: &work.join("tmp"),
        jobs,
        tools: &tools,
    };
    ctx.log(&format!(
        "gl capture: {} new OpenGL shader(s) captured for {tid}: translating them into Documents/shaders/{tid}/gl",
        new.len()
    ));
    let r = backend.build_gl(&req, &roots, &*ctx.log);
    let made = match r {
        Ok(Some(r)) => r,
        Ok(None) => {
            rmtree(&work);
            return None;
        }
        Err(e) => {
            ctx.log(&format!(
                "gl capture: [RED] the OpenGL library could not be made: {e} (the UI draws without it)"
            ));
            rmtree(&work);
            return None;
        }
    };
    for l in &made.lines {
        ctx.log(&format!("gl capture: {l}"));
    }
    let list: String = have.iter().map(|n| format!("{n}\n")).collect();
    let installed = fs::write(out.join(CAPTURED), list).and_then(|_| {
        let gl = pack.join("gl");
        rmtree(&gl);
        fs::rename(out.join("gl"), &gl)
    });
    rmtree(&work);
    if let Err(e) = installed {
        ctx.log(&format!(
            "gl capture: [RED] Documents/shaders/{tid}/gl could not be installed: {e}"
        ));
        return None;
    }
    ctx.log(&format!(
        "gl capture: Documents/shaders/{tid}/gl holds {} OpenGL shader(s) from {} capture(s): the host's GL layer reads it beside the NVN library",
        made.shaders,
        have.len()
    ));
    Some(made.shaders)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("glcapture-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn only_finished_captures_count() {
        let d = tmp("names");
        for n in [
            "0123abcd0123abcd.vert",
            "0123abcd0123abcd.frag",
            "0123abcd0123abcd.vert.77.tmp",
            "notes.txt",
            "zz.vert",
        ] {
            fs::write(d.join(n), "x").unwrap();
        }
        let got: Vec<String> = captures(&d).into_iter().collect();
        assert_eq!(got, ["0123abcd0123abcd.frag", "0123abcd0123abcd.vert"]);
        assert!(captures(&d.join("absent")).is_empty());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_library_is_made_again_only_for_new_captures() {
        let pack = tmp("pack");
        let have: BTreeSet<String> = ["aa.vert", "aa.frag"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(missing(&pack, &have).len(), 2, "no gl/ yet: every capture");
        fs::create_dir_all(pack.join("gl")).unwrap();
        fs::write(pack.join(CAPTURED), "aa.frag\naa.vert\n").unwrap();
        assert!(missing(&pack, &have).is_empty(), "made from all of them");
        let more: BTreeSet<String> = ["aa.vert", "aa.frag", "bb.frag"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(missing(&pack, &more), ["bb.frag"]);
        let _ = fs::remove_dir_all(&pack);
    }

    fn ctx_for(name: &str, gl: bool) -> (PathBuf, Ctx) {
        let root = tmp(name);
        let bundle = root.join("bundle");
        let g = bundle.join("dm/games/01006CF00CF60000");
        fs::create_dir_all(&g).unwrap();
        fs::write(g.join("game.tsv"), "title_id\t01006CF00CF60000\n").unwrap();
        if gl {
            fs::write(g.join("gl_capture.tsv"), "key\n").unwrap();
        }
        let mut cfg = crate::config::Config::new();
        cfg.set("profile", g.join("game.tsv").to_string_lossy().to_string());
        let ctx = Ctx::builder(root.join("docs"))
            .bundle(&bundle)
            .config(cfg)
            .adapters(crate::mock::mock_adapters("01006CF00CF60000"))
            .build();
        (root, ctx)
    }

    #[test]
    fn a_game_with_gl_capture_captures_then_gets_its_gl_library() {
        let (root, ctx) = ctx_for("prepare", true);
        let pack = ctx.shader_packs.join("01006CF00CF60000");
        fs::create_dir_all(&pack).unwrap();
        fs::write(pack.join("shader_map.tsv"), "package\tindex\nmain\t0\n").unwrap();
        // first boot: nothing captured yet, the boot captures
        assert_eq!(prepare(&ctx), None);
        let dir = capture_dir(&ctx, "01006CF00CF60000");
        assert_eq!(
            ctx.env.get("DM_GL_CAPTURE").as_deref(),
            Some(&*dir.to_string_lossy())
        );
        assert!(dir.is_dir());
        // the game compiled two shaders: the next boot makes gl/ beside the NVN library
        fs::write(dir.join("00112233aabbccdd.vert"), "v").unwrap();
        fs::write(dir.join("00112233aabbccdd.frag"), "f").unwrap();
        assert_eq!(prepare(&ctx), Some(2));
        assert!(is_file(&pack.join("gl/gl_shaders.tsv")));
        assert!(
            is_file(&pack.join("shader_map.tsv")),
            "the NVN library stays"
        );
        assert_eq!(
            crate::layers::layer_of(&pack),
            None,
            "still the NVN library's pack, not a layer pack"
        );
        // nothing new: not made again
        assert_eq!(prepare(&ctx), None);
        fs::write(dir.join("44556677aabbccdd.frag"), "f").unwrap();
        assert_eq!(prepare(&ctx), Some(3));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_game_without_gl_capture_is_left_alone() {
        let (root, ctx) = ctx_for("none", false);
        assert_eq!(prepare(&ctx), None);
        assert_eq!(ctx.env.get("DM_GL_CAPTURE"), None);
        assert!(!capture_dir(&ctx, "01006CF00CF60000").exists());
        let _ = fs::remove_dir_all(&root);
    }
}
