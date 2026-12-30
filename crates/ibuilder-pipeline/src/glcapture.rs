//! NVN games that also draw through OpenGL (Naruto Storm 4: OpenGL ES for the UI; the profile registers it with `gl_capture.tsv`). Their GLSL is compiled at
//! run time, so no split finds it: `DM_GL_CAPTURE=Documents/glcapture/<id>` makes the host write every source the game compiles, and the next boot translates
//! them into `<pack>/gl/` (`gl/gl_shaders.tsv`, `gl/msl/`), beside the NVN library, where the host's GL layer looks. `gl/captured.txt` lists the captures the
//! library was made from (one that does not translate is not tried at every boot) and the layer version, as a later translator makes them again.
//!
//! The GLSL is also text in the game's main module: stage 3 keeps `main.nso` beside the captures ([`from_game`]; the phone removes the ExeFS after the build)
//! and makes `gl/` from it at once, so the first session already has its UI shaders. The capture stays as a safety net.
//!
//! An OpenGL game whose RomFS holds no GLSL file (Balatro's LÖVE, GameMaker) gets a layer library that says so, empty if need be
//! (`ibuilder_glvk::gl::build_for_game`): every boot captures ([`runtime_glsl`]) and the next one adds what was captured.

use crate::adapters::LayerRequest;
use crate::ctx::Ctx;
use crate::util::{is_file, read_text, rmtree};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

/// The list of captures the pack's `gl/` was made from
pub const CAPTURED: &str = "gl/captured.txt";

/// The first field of [`CAPTURED`]'s line that names the layer version (`ibuilder_glvk::layer_version`) its sources were translated with
const VERSION: &str = "layer\t";

/// The table line of an OpenGL library whose game may put its shaders together at run time (`ibuilder_glvk::gl::RUNTIME_GLSL`, the same text)
pub const RUNTIME_GLSL: &str =
    "# no GLSL file in the RomFS: the game may put its shaders together at run time";

/// The game's main module, kept in the capture folder: its GLSL strings are a source of `gl/` once the ExeFS is gone
pub const MAIN: &str = "main.nso";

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

/// Whether the pack is the GL layer library of a game whose RomFS holds no GLSL file: its captures may be the only source of its shaders. The line stays in the table
/// once captures were added ([`merge_into`] keeps the header).
pub fn runtime_glsl(pack: &Path) -> bool {
    crate::layers::layer_of(pack) == Some("gl")
        && read_text(&pack.join("gl/gl_shaders.tsv"))
            .unwrap_or_default()
            .lines()
            .take_while(|l| l.starts_with('#'))
            .any(|l| l == RUNTIME_GLSL)
}

/// Whether this boot captures: the profile asks for it ([`wanted`]), the game may have no other source of shaders ([`runtime_glsl`]), or `shader_gl_capture` is
/// on and the game's pack is an NVN or a GL layer library (what the split did not find is translated at the next boot). A Vulkan layer pack never: its game
/// compiles no GLSL.
pub fn enabled(ctx: &Ctx, tid: &str) -> bool {
    if wanted(ctx, tid) {
        return true;
    }
    let pack = ctx.shader_packs.join(tid);
    if runtime_glsl(&pack) {
        return true;
    }
    if !crate::shaderpack::gl_capture_wanted(ctx) {
        return false;
    }
    crate::tsv::map_has_rows(&pack.join("shader_map.tsv"))
        || crate::layers::layer_of(&pack) == Some("gl")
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

/// What `gl/` is made from: the captures, and `main.nso` named by its content (`main.nso <sha256[:16]>`), so a new version of the game makes `gl/` again
pub fn sources_of(dir: &Path) -> BTreeSet<String> {
    let mut have = captures(dir);
    if let Ok(b) = fs::read(dir.join(MAIN)) {
        let h: String = Sha256::digest(&b)
            .iter()
            .take(8)
            .map(|x| format!("{x:02x}"))
            .collect();
        have.insert(format!("{MAIN} {h}"));
    }
    have
}

/// What [`CAPTURED`] says: the layer version (`None`: written before it was recorded) and the sources. `None`: no such file, `gl/` was not made from captures.
fn captured(pack: &Path) -> Option<(Option<String>, BTreeSet<String>)> {
    let t = read_text(&pack.join(CAPTURED)).ok()?;
    let version = t.lines().find_map(|l| l.strip_prefix(VERSION));
    Some((
        version.map(str::to_string),
        t.lines()
            .filter(|l| !l.starts_with(VERSION))
            .map(str::to_string)
            .collect(),
    ))
}

/// The captures that `<pack>/gl/` was not made from and does not already hold: a capture whose key and stage are a row of `gl/gl_shaders.tsv` (a source
/// `main` gave too) makes nothing again. All of them when another layer version translated the last ones.
pub fn missing(pack: &Path, have: &BTreeSet<String>, version: &str) -> Vec<String> {
    let mut done = match captured(pack) {
        Some((v, _)) if v.as_deref() != Some(version) => return have.iter().cloned().collect(),
        Some((_, done)) => done,
        None => BTreeSet::new(),
    };
    for row in read_text(&pack.join("gl/gl_shaders.tsv"))
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.starts_with('#'))
    {
        let mut f = row.split('\t');
        if let (Some(key), Some(stage)) = (f.next(), f.next()) {
            done.insert(format!("{key}.{stage}"));
        }
    }
    have.iter()
        .filter(|n| !done.contains(*n))
        .cloned()
        .collect()
}

/// Before a boot (after `set_shader_pack`): an NVN pack of a game that compiles GLSL gets `gl/` from the captures it lacks, and the boot captures again
/// (`DM_GL_CAPTURE`, unless the environment names a folder). Nothing for any other game. Returns how many shaders `gl/` was made with now.
pub fn prepare(ctx: &Ctx) -> Option<usize> {
    let tid = ctx.title_id()?;
    recover(ctx, &tid); // before anything looks for gl/, whether this boot captures or not
    if !enabled(ctx, &tid) {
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

/// Stage 3, once the NVN library is in place: a game whose profile asks for the OpenGL capture keeps its main module beside the captures (a hard link to the
/// ExeFS's, a copy across volumes) and gets `gl/` from it now, before its first boot. Returns how many shaders `gl/` was made with now.
pub fn from_game(ctx: &Ctx, tid: &str, main_nso: &Path) -> Option<usize> {
    if !wanted(ctx, tid) || !is_file(main_nso) {
        return None;
    }
    recover(ctx, tid);
    let dir = capture_dir(ctx, tid);
    let kept = dir.join(MAIN);
    let tmp = dir.join(format!("{MAIN}.part"));
    let same = |a: &Path, b: &Path| match (fs::metadata(a), fs::metadata(b)) {
        (Ok(x), Ok(y)) => x.len() == y.len() && x.modified().ok() == y.modified().ok(),
        _ => false,
    };
    let r = if same(main_nso, &kept) {
        Ok(()) // kept at an earlier build (a boot that still has the ExeFS: the Mac)
    } else {
        fs::create_dir_all(&dir).and_then(|_| {
            let _ = fs::remove_file(&tmp);
            fs::hard_link(main_nso, &tmp)
                .or_else(|_| fs::copy(main_nso, &tmp).map(|_| ()))
                .and_then(|_| fs::rename(&tmp, &kept))
        })
    };
    if let Err(e) = r {
        let _ = fs::remove_file(&tmp);
        ctx.log(&format!(
            "gl capture: [RED] the game's main module could not be kept in Documents/glcapture/{tid}: {e} (the first boot captures the OpenGL shaders instead)"
        ));
        return None;
    }
    top_up(ctx, tid, &dir)
}

/// A kill between the two renames of the install of `gl/` ([`crate::shaders::install_pack`]) leaves the library as `gl.old` and no `gl/`: it is put back.
fn recover(ctx: &Ctx, tid: &str) {
    if let Some(what) = crate::shaders::recover_pack(&ctx.shader_packs.join(tid).join("gl")) {
        ctx.log(&format!("gl capture: {what}"));
    }
}

fn top_up(ctx: &Ctx, tid: &str, dir: &Path) -> Option<usize> {
    // the framework's own, older engine boots: its host may refuse the table this app's translator writes (ABI 2 only until 2026-12), so gl/ stays as that engine's build left it
    if ctx
        .cfg
        .get_or(crate::previous_engine::PREVIOUS_ENGINE_CFG, "0")
        == "1"
    {
        return None;
    }
    let pack = ctx.shader_packs.join(tid);
    // the NVN library's pack: gl/ is made from the captures alone. A GL layer pack (crate::layers, the split's, from the game's files): the captures' shaders are
    // added to its gl/ ([`merge_into`]), never in place of it (an empty one included: [`runtime_glsl`]). A Vulkan layer pack: nothing.
    let layer = if crate::tsv::map_has_rows(&pack.join("shader_map.tsv")) {
        false
    } else if crate::layers::layer_of(&pack) == Some("gl") {
        true
    } else {
        return None;
    };
    let have = if layer {
        captures(dir)
    } else {
        sources_of(dir)
    };
    let (Some(backend), Some(tools)) = (ctx.adapters.shaders.clone(), ctx.adapters.tools.clone())
    else {
        return None;
    };
    let version = backend.layer_version();
    let new = missing(&pack, &have, &version);
    if new.is_empty() {
        return None;
    }
    let (made_with, made_from) = captured(&pack).unwrap_or_default();
    let again = !made_from.is_empty() && made_with.as_deref() != Some(&*version);
    // captures gl/ was made from that are no longer in the folder (removed to free space): their shaders are only in gl/, so it is added to, not replaced
    let lost: Vec<&String> = made_from
        .iter()
        .filter(|n| !n.starts_with(MAIN) && !have.contains(*n))
        .collect();
    // nor does it replace the library of a collection's OpenGL programs, which was made with the NVN one (`layers::add_programs`, the pack's `layers` row)
    // when there is one: the row is also there for programs that all draw with Vulkan
    let with_programs = is_file(&pack.join("gl/gl_shaders.tsv"))
        && crate::util::read_text(&pack.join("pack.txt"))
            .is_ok_and(|t| crate::shaders::pack_rows(&t).contains_key("layers"));
    let merge = layer || with_programs || !lost.is_empty();
    let work = ctx.shader_packs.join(format!("{tid}.glwork"));
    rmtree(&work);
    let out = work.join("out");
    let jobs = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2)
        .min(4);
    let mut roots = vec![dir.to_path_buf()];
    if !layer && is_file(&dir.join(MAIN)) {
        roots.push(dir.join(MAIN));
    }
    let empty: [PathBuf; 0] = [];
    let req = LayerRequest {
        named: Some("gl"),
        romfs: dir,
        main_nso: dir,
        dlc: &empty,
        vk_capture: None,
        out_dir: &out,
        work: &work.join("tmp"),
        jobs,
        tools: &tools,
        // the GL layer has no AIR path (`ibuilder_glvk::air`: Vulkan only)
        air: false,
    };
    ctx.log(&format!(
        "gl capture: {} {} for {tid}: translating them into Documents/shaders/{tid}/gl",
        new.len(),
        if again {
            "OpenGL shader source(s) an earlier version of this app translated"
        } else {
            "new OpenGL shader source(s)"
        }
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
    let mut list = format!("{VERSION}{version}\n");
    for n in have
        .iter()
        .chain(lost.iter().copied())
        .collect::<BTreeSet<_>>()
    {
        list.push_str(&format!("{n}\n"));
    }
    if merge {
        let added = merge_into(&pack.join("gl"), &out.join("gl"), again).and_then(|n| {
            crate::util::write_atomic(&pack.join(CAPTURED), list.as_bytes()).map(|_| n)
        });
        rmtree(&work);
        return match added {
            Ok(n) => {
                ctx.log(&format!(
                    "gl capture: {n} OpenGL shader(s) captured in earlier sessions added to Documents/shaders/{tid}/gl ({} source(s) kept in Documents/glcapture/{tid})",
                    have.len()
                ));
                Some(n)
            }
            Err(e) => {
                ctx.log(&format!(
                    "gl capture: [RED] the captured OpenGL shaders could not be added to Documents/shaders/{tid}/gl: {e}"
                ));
                None
            }
        };
    }
    // the old gl/ is moved aside, not removed, until the new one is in its place: a failure or a kill never costs the game the library it had ([`recover`])
    let installed = fs::write(out.join(CAPTURED), list)
        .and_then(|_| crate::shaders::install_pack(&out.join("gl"), &pack.join("gl")));
    rmtree(&work);
    if let Err(e) = installed {
        ctx.log(&format!(
            "gl capture: [RED] Documents/shaders/{tid}/gl could not be installed: {e}"
        ));
        return None;
    }
    ctx.log(&format!(
        "gl capture: Documents/shaders/{tid}/gl holds {} OpenGL shader(s) from {} source(s): the host's GL layer reads it beside the NVN library",
        made.shaders,
        have.len()
    ));
    Some(made.shaders)
}

/// The first line of a `gl_shaders.tsv`, before its number (`ibuilder_glvk::gl::TABLE_ABI`)
const ABI_LINE: &str = "# GL shader ABI ";

/// Adds the rows of `new`'s `gl_shaders.tsv` whose key and stage `gl`'s table lacks, and their `msl/<key>_<v|f>.metal`, to the GL layer library `gl`. The table
/// keeps its header (the ABI line first) and its order (key, stage), and is replaced whole after the MSL files it names. `again`: another translator made
/// `new`, whose rows and MSL replace those of the same key and stage. Returns how many rows were added or replaced.
pub fn merge_into(gl: &Path, new: &Path, again: bool) -> std::io::Result<usize> {
    let old = read_text(&gl.join("gl_shaders.tsv"))?;
    let add = read_text(&new.join("gl_shaders.tsv"))?;
    let key_of = |row: &str| -> Option<(String, String)> {
        let mut f = row.split('\t');
        Some((f.next()?.to_string(), f.next()?.to_string()))
    };
    let mut header = Vec::new();
    let mut rows: std::collections::BTreeMap<(String, String), String> = Default::default();
    // the newer of the two tables' ABI lines (C-5.11): a host reads the rows of every ABI up to the one named, not those of a later one
    let abi = |t: &str| {
        t.lines()
            .next()
            .and_then(|l| l.strip_prefix(ABI_LINE)?.trim().parse::<u32>().ok())
    };
    let newer = abi(&add).filter(|n| abi(&old).is_none_or(|o| *n > o));
    if let (Some(n), None) = (newer, abi(&old)) {
        header.push(format!("{ABI_LINE}{n}")); // a table without the line: its first line is kept
    }
    for (i, l) in old.lines().enumerate() {
        if let (0, Some(n), true) = (i, newer, l.starts_with(ABI_LINE)) {
            header.push(format!("{ABI_LINE}{n}"));
        } else if l.starts_with('#') {
            header.push(l.to_string());
        } else if let Some(k) = key_of(l) {
            rows.insert(k, l.to_string());
        }
    }
    let mut added = 0;
    let msl = gl.join("msl");
    for l in add.lines().filter(|l| !l.starts_with('#')) {
        let Some(k) = key_of(l) else { continue };
        if !again && rows.contains_key(&k) {
            continue;
        }
        let stem = format!("{}_{}", k.0, &k.1[..1.min(k.1.len())]);
        let name = format!("{stem}.metal");
        let from = new.join("msl").join(&name);
        if is_file(&from) {
            fs::create_dir_all(&msl)?;
            let dst = msl.join(&name);
            let tmp = msl.join(format!("{name}.part"));
            fs::copy(&from, &tmp)?;
            if let Err(e) = fs::rename(&tmp, &dst) {
                let _ = fs::remove_file(&tmp);
                return Err(e);
            }
            // the host would load the old shader's AIR library before the new source
            let _ = fs::remove_file(gl.join("air").join(format!("{stem}.metallib")));
        }
        rows.insert(k, l.to_string());
        added += 1;
    }
    if added > 0 {
        let mut text: String = header.iter().map(|h| format!("{h}\n")).collect();
        for r in rows.values() {
            text.push_str(r);
            text.push('\n');
        }
        let tmp = gl.join("gl_shaders.tsv.part");
        fs::write(&tmp, text)?;
        fs::rename(&tmp, gl.join("gl_shaders.tsv"))?;
    }
    Ok(added)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captured_shaders_are_added_to_a_gl_layer_library_never_in_place_of_it() {
        let root = tmp("merge");
        let gl = root.join("pack/gl");
        let new = root.join("out/gl");
        fs::create_dir_all(gl.join("msl")).unwrap();
        fs::create_dir_all(new.join("msl")).unwrap();
        fs::write(
            gl.join("gl_shaders.tsv"),
            "# GL shader ABI 2\n# c\nbb\tfrag\to:0\tromfs/a.frag\nbb\tvert\ta:0\tromfs/a.vert\n",
        )
        .unwrap();
        fs::write(gl.join("msl/bb_f.metal"), "old").unwrap();
        fs::write(
            new.join("gl_shaders.tsv"),
            "# GL shader ABI 5\n# c\naa\tfrag\to:0\tcap/aa.frag\nbb\tfrag\to:1\tcap/bb.frag\n",
        )
        .unwrap();
        fs::write(new.join("msl/aa_f.metal"), "aa").unwrap();
        fs::write(new.join("msl/bb_f.metal"), "new").unwrap();
        assert_eq!(merge_into(&gl, &new, false).unwrap(), 1);
        assert_eq!(
            read_text(&gl.join("gl_shaders.tsv")).unwrap(),
            "# GL shader ABI 5\n# c\naa\tfrag\to:0\tcap/aa.frag\nbb\tfrag\to:0\tromfs/a.frag\nbb\tvert\ta:0\tromfs/a.vert\n"
        );
        assert_eq!(read_text(&gl.join("msl/aa_f.metal")).unwrap(), "aa");
        assert_eq!(
            read_text(&gl.join("msl/bb_f.metal")).unwrap(),
            "old",
            "the split's shader stays"
        );
        assert_eq!(merge_into(&gl, &new, false).unwrap(), 0, "nothing new");
        // another translator's shaders take the place of the old ones, and of their AIR
        fs::create_dir_all(gl.join("air")).unwrap();
        fs::write(gl.join("air/bb_f.metallib"), "old").unwrap();
        fs::write(gl.join("air/bb_v.metallib"), "kept").unwrap();
        assert_eq!(merge_into(&gl, &new, true).unwrap(), 2);
        assert_eq!(read_text(&gl.join("msl/bb_f.metal")).unwrap(), "new");
        assert!(!gl.join("air/bb_f.metallib").exists());
        assert!(gl.join("air/bb_v.metallib").exists());
        assert!(
            read_text(&gl.join("gl_shaders.tsv"))
                .unwrap()
                .contains("bb\tfrag\to:1\tcap/bb.frag\nbb\tvert\ta:0\tromfs/a.vert\n")
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn the_setting_captures_for_an_opengl_game_and_keeps_its_layer_library() {
        let (root, ctx) = ctx_for("setting", false);
        let tid = "01006CF00CF60000";
        let pack = ctx.shader_packs.join(tid);
        fs::create_dir_all(pack.join("gl/msl")).unwrap();
        fs::write(
            pack.join("gl/gl_shaders.tsv"),
            "# GL shader ABI 2\ncc\tvert\ta:0\tromfs/c.vert\n",
        )
        .unwrap();
        // off by default: nothing
        assert_eq!(prepare(&ctx), None);
        assert_eq!(ctx.env.get("DM_GL_CAPTURE"), None);
        fs::create_dir_all(ctx.docs.app_settings().parent().unwrap()).unwrap();
        fs::write(ctx.docs.app_settings(), "shader_gl_capture\t1\n").unwrap();
        assert_eq!(prepare(&ctx), None, "first session: nothing captured yet");
        let dir = capture_dir(&ctx, tid);
        assert_eq!(
            ctx.env.get("DM_GL_CAPTURE").as_deref(),
            Some(&*dir.to_string_lossy())
        );
        // a capture the split already translated: nothing to add
        fs::write(dir.join("cc.vert"), "v").unwrap();
        assert_eq!(prepare(&ctx), None);
        // a Vulkan layer pack: never
        rmtree(&pack);
        fs::create_dir_all(pack.join("vk")).unwrap();
        fs::write(pack.join("vk/vk_shaders.tsv"), "x\n").unwrap();
        assert!(!enabled(&ctx, tid));
        let _ = fs::remove_dir_all(&root);
    }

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
        assert_eq!(
            missing(&pack, &have, "v1").len(),
            2,
            "no gl/ yet: every capture"
        );
        fs::create_dir_all(pack.join("gl")).unwrap();
        fs::write(pack.join(CAPTURED), "layer\tv1\naa.frag\naa.vert\n").unwrap();
        assert!(
            missing(&pack, &have, "v1").is_empty(),
            "made from all of them"
        );
        assert_eq!(missing(&pack, &have, "v2").len(), 2, "another translator");
        let more: BTreeSet<String> = ["aa.vert", "aa.frag", "bb.frag"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(missing(&pack, &more, "v1"), ["bb.frag"]);
        fs::write(pack.join(CAPTURED), "aa.frag\naa.vert\n").unwrap();
        assert_eq!(
            missing(&pack, &have, "v1").len(),
            2,
            "made before the version was recorded"
        );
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
    fn an_install_that_fails_or_is_killed_keeps_the_gl_library() {
        use std::os::unix::fs::PermissionsExt;
        let (root, ctx) = ctx_for("install", true);
        let tid = "01006CF00CF60000";
        let pack = ctx.shader_packs.join(tid);
        fs::create_dir_all(&pack).unwrap();
        fs::write(pack.join("shader_map.tsv"), "package\tindex\nmain\t0\n").unwrap();
        let dir = capture_dir(&ctx, tid);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("00112233aabbccdd.vert"), "v").unwrap();
        assert_eq!(prepare(&ctx), Some(1));
        let table = read_text(&pack.join("gl/gl_shaders.tsv")).unwrap();

        // the renames fail (the pack's folder takes no change): the library stays whole
        fs::write(dir.join("44556677aabbccdd.frag"), "f").unwrap();
        let mode = |m| fs::set_permissions(&pack, fs::Permissions::from_mode(m)).unwrap();
        mode(0o555);
        let made = prepare(&ctx);
        mode(0o755);
        assert_eq!(made, None);
        assert_eq!(read_text(&pack.join("gl/gl_shaders.tsv")).unwrap(), table);
        assert_eq!(prepare(&ctx), Some(2), "made once the folder takes it");
        assert!(!pack.join("gl.old").exists());

        // a kill between the two renames left only gl.old: put back at the next run
        let table = read_text(&pack.join("gl/gl_shaders.tsv")).unwrap();
        fs::rename(pack.join("gl"), pack.join("gl.old")).unwrap();
        assert_eq!(prepare(&ctx), None, "nothing new to translate");
        assert_eq!(read_text(&pack.join("gl/gl_shaders.tsv")).unwrap(), table);
        assert!(!pack.join("gl.old").exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_capture_the_library_already_holds_makes_nothing_again() {
        let pack = tmp("rows");
        fs::create_dir_all(pack.join("gl")).unwrap();
        fs::write(
            pack.join("gl/gl_shaders.tsv"),
            "# GL shader ABI 2\n# comment\naa\tvert\tr:0:1\tmain#3\n",
        )
        .unwrap();
        let have: BTreeSet<String> = ["aa.vert", "aa.frag"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(
            missing(&pack, &have, "v1"),
            ["aa.frag"],
            "the key with its stage; no captured.txt (a library made on a Mac): no version to compare"
        );
        let _ = fs::remove_dir_all(&pack);
    }

    #[test]
    fn stage_3_makes_the_gl_library_from_main_before_the_first_boot() {
        let (root, ctx) = ctx_for("main", true);
        let tid = "01006CF00CF60000";
        let pack = ctx.shader_packs.join(tid);
        fs::create_dir_all(&pack).unwrap();
        fs::write(pack.join("shader_map.tsv"), "package\tindex\nmain\t0\n").unwrap();
        let exe = root.join("exefs");
        fs::create_dir_all(&exe).unwrap();
        fs::write(exe.join("main"), "NSO0 one").unwrap();
        assert_eq!(from_game(&ctx, tid, &exe.join("main")), Some(1));
        assert!(is_file(&pack.join("gl/gl_shaders.tsv")));
        let dir = capture_dir(&ctx, tid);
        assert!(
            is_file(&dir.join(MAIN)),
            "kept for the boots after the ExeFS is gone"
        );
        assert!(
            read_text(&pack.join(CAPTURED))
                .unwrap()
                .starts_with("layer\t-\nmain.nso ")
        );
        assert_eq!(
            from_game(&ctx, tid, &exe.join("main")),
            None,
            "same main: not made again"
        );
        // the ExeFS is removed (the phone); the first boot has its library and still captures
        fs::remove_dir_all(&exe).unwrap();
        assert_eq!(prepare(&ctx), None);
        assert!(ctx.env.get("DM_GL_CAPTURE").is_some());
        // a source main did not hold: gl/ made again from main.nso and the capture together
        fs::write(dir.join("44556677aabbccdd.frag"), "f").unwrap();
        assert_eq!(prepare(&ctx), Some(2));
        assert_eq!(prepare(&ctx), None);
        // a new version of the game: made again
        fs::create_dir_all(&exe).unwrap();
        fs::write(exe.join("main"), "NSO0 two, longer").unwrap();
        assert_eq!(from_game(&ctx, tid, &exe.join("main")), Some(2));
        // no main given (an exported game): nothing
        assert_eq!(from_game(&ctx, tid, &root.join("absent/main")), None);
        let _ = fs::remove_dir_all(&root);
    }

    /// A translator that writes one row and one MSL file per capture, its version in both
    struct Translator(&'static str);
    impl crate::adapters::ShaderBackend for Translator {
        fn split_version(&self) -> String {
            "1".into()
        }
        fn split(
            &self,
            _: &crate::adapters::SplitRequest<'_>,
            _: &dyn crate::log::Log,
        ) -> crate::error::Result<crate::adapters::SplitResult> {
            unreachable!()
        }
        fn build(
            &self,
            _: &crate::adapters::BuildRequest<'_>,
            _: &mut dyn FnMut(&str),
        ) -> crate::error::Result<PathBuf> {
            unreachable!()
        }
        fn live_translate(
            &self,
            _: &crate::adapters::LiveRequest<'_>,
            _: &dyn crate::log::Log,
        ) -> crate::error::Result<crate::adapters::LiveResult> {
            unreachable!()
        }
        fn layer_version(&self) -> String {
            self.0.into()
        }
        fn build_gl(
            &self,
            req: &LayerRequest<'_>,
            roots: &[PathBuf],
            _: &dyn crate::log::Log,
        ) -> crate::error::Result<Option<crate::adapters::LayerResult>> {
            let gl = req.out_dir.join("gl");
            fs::create_dir_all(gl.join("msl"))?;
            let mut table = "# GL shader ABI 5\n".to_string();
            let names = captures(&roots[0]);
            for n in &names {
                let (key, stage) = n.split_once('.').unwrap();
                table.push_str(&format!("{key}\t{stage}\tr:-1:0 {}\t/{n}\n", self.0));
                fs::write(
                    gl.join("msl").join(format!("{key}_{}.metal", &stage[..1])),
                    self.0,
                )?;
            }
            fs::write(gl.join("gl_shaders.tsv"), table)?;
            Ok(Some(crate::adapters::LayerResult {
                api: "gl".into(),
                shaders: names.len(),
                lines: vec![],
                air: 0,
            }))
        }
    }

    #[test]
    fn a_game_with_no_glsl_file_gets_its_library_from_its_captures() {
        let (root, mut ctx) = ctx_for("runtime", false);
        ctx.adapters.shaders = Some(std::sync::Arc::new(Translator("v1")));
        let tid = "01006CF00CF60000";
        let pack = ctx.shader_packs.join(tid);
        // what stage 3 installs for it (ibuilder_glvk::gl::build_for_game)
        fs::create_dir_all(pack.join("gl/msl")).unwrap();
        fs::write(
            pack.join("gl/gl_shaders.tsv"),
            format!("# GL shader ABI 5\n# c\n{RUNTIME_GLSL}\n"),
        )
        .unwrap();
        // no gl_capture.tsv, the setting off: it captures all the same
        assert_eq!(prepare(&ctx), None);
        let dir = capture_dir(&ctx, tid);
        assert_eq!(
            ctx.env.get("DM_GL_CAPTURE").as_deref(),
            Some(&*dir.to_string_lossy())
        );
        fs::write(dir.join("00112233aabbccdd.vert"), "v").unwrap();
        fs::write(dir.join("00112233aabbccdd.frag"), "f").unwrap();
        assert_eq!(prepare(&ctx), Some(2));
        let table = read_text(&pack.join("gl/gl_shaders.tsv")).unwrap();
        assert_eq!(table.lines().filter(|l| !l.starts_with('#')).count(), 2);
        assert!(is_file(&pack.join("gl/msl/00112233aabbccdd_f.metal")));
        assert_eq!(prepare(&ctx), None, "nothing new");
        // the later sessions go on capturing: the game may compile others
        assert!(enabled(&ctx, tid));
        fs::write(dir.join("44556677aabbccdd.frag"), "f").unwrap();
        assert_eq!(prepare(&ctx), Some(1));
        let _ = fs::remove_dir_all(&root);
    }

    /// `pack.txt` has a `layers` row for a collection whose other programs draw with Vulkan too: with no OpenGL library to add to, the captures make it
    #[test]
    fn captures_make_the_library_of_a_collection_that_has_only_vulkan_beside_nvn() {
        let (root, mut ctx) = ctx_for("nvn-vk", true);
        ctx.adapters.shaders = Some(std::sync::Arc::new(Translator("v1")));
        let tid = "01006CF00CF60000";
        let pack = ctx.shader_packs.join(tid);
        fs::create_dir_all(pack.join("vk")).unwrap();
        fs::write(pack.join("shader_map.tsv"), "package\tindex\nmain\t0\n").unwrap();
        fs::write(pack.join("pack.txt"), "layers\tv1\n").unwrap();
        let dir = capture_dir(&ctx, tid);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("00112233aabbccdd.vert"), "v").unwrap();
        assert_eq!(prepare(&ctx), Some(1));
        assert!(is_file(&pack.join("gl/gl_shaders.tsv")));
        assert_eq!(prepare(&ctx), None, "made once");
        // from then on there is one, and it is added to
        fs::write(dir.join("44556677aabbccdd.frag"), "f").unwrap();
        assert!(prepare(&ctx).is_some());
        assert!(is_file(&pack.join("gl/msl/00112233aabbccdd_v.metal")));
        assert!(is_file(&pack.join("gl/msl/44556677aabbccdd_f.metal")));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_later_translator_makes_the_captured_shaders_again() {
        let (root, mut ctx) = ctx_for("version", true);
        let tid = "01006CF00CF60000";
        let pack = ctx.shader_packs.join(tid);
        fs::create_dir_all(&pack).unwrap();
        fs::write(pack.join("shader_map.tsv"), "package\tindex\nmain\t0\n").unwrap();
        let dir = capture_dir(&ctx, tid);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("00112233aabbccdd.vert"), "v").unwrap();
        fs::write(dir.join("44556677aabbccdd.frag"), "f").unwrap();
        let msl = |n: &str| read_text(&pack.join("gl/msl").join(n)).unwrap();
        for (v, n) in [("v1", Some(2)), ("v1", None), ("v2", Some(2)), ("v2", None)] {
            ctx.adapters.shaders = Some(std::sync::Arc::new(Translator(v)));
            assert_eq!(prepare(&ctx), n, "{v}");
            assert_eq!(msl("00112233aabbccdd_v.metal"), v);
        }
        // the player freed the capture folder but for one source: the shaders of the others stay
        fs::remove_file(dir.join("44556677aabbccdd.frag")).unwrap();
        ctx.adapters.shaders = Some(std::sync::Arc::new(Translator("v3")));
        assert_eq!(prepare(&ctx), Some(1));
        assert_eq!(msl("00112233aabbccdd_v.metal"), "v3");
        assert_eq!(msl("44556677aabbccdd_f.metal"), "v2");
        assert_eq!(prepare(&ctx), None);
        assert!(
            read_text(&pack.join("gl/gl_shaders.tsv"))
                .unwrap()
                .contains("44556677aabbccdd\tfrag")
        );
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
