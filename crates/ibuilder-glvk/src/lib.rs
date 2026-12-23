//! `ibuilder-glvk`: stage 3 for the Switch games that ship no NVN shader binary but compile their shaders at run time through the host's GL or Vulkan layer.
//!
//! | module | engine original (`dm/gfx/tools/`) | input | output |
//! |---|---|---|---|
//! | [`vk`] | `vk_shaders.py` | SPIR-V files (RomFS, capture folders), bgfx shaders in `main` and in RenderDragon `.material.bin` files | `vk/vk_shaders.tsv` + MSL |
//! | [`gl`] (+ [`mvgl`]) | `gl_shaders.py` (+ `mvgl.py`) | GLSL: `.vert` / `.frag` / `.glsl` / libGDX `.vs` + `.fs` files, MVGL archives, `#version` strings in `main` | `gl/gl_shaders.tsv` + MSL |
//! | [`idtech4`] | `idtech4_programs.py` | `main` + the RomFS's `base/*.resources` (DOOM 3 BFG) | the `DM_GL_RENDERPROGS` job file |
//!
//! The tables are byte-identical to the Python's. The Python ends with `xcrun metal` / `metallib` (a Mac step); here the translated MSL text of every Metal function is
//! the output instead ([`Layer::msl`], one file per function, named as the Python's temporary `.metal` file), as the NVN chain's library holds MSL text the host compiles on
//! the phone. The host's GL and Vulkan layers load a `.metallib` today: they need a source mode (an engine patch: `<DM_MSL_DIR>/<api>/msl/<name>.metal` compiled at first use, as the NVN layer does).
//!
//! The native tools stay native and are reached through [`tools::LayerTools`]: SPIRV-Cross (in the app: `gameapp_spirv_cross`) and, for GL only, glslang's
//! `glslangValidator` (in the app: `gameapp_glslang`, app/c/glslang_cli.cpp). No process is spawned by the library (`host-tools` adds the Mac's child-process tools).

#![forbid(unsafe_code)]

pub mod air;
pub mod game;
pub mod gl;
pub mod idtech4;
pub mod mvgl;
pub mod py;
pub mod smolv;
pub mod spv;
pub mod tools;
pub mod vk;
pub mod vk_gro;
pub mod walk;

pub use tools::{LayerTools, ToolRun};

use std::path::Path;

/// Which host layer a library is for: the folder name under the pack (`vk/`, `gl/`) and the table's file name (`vk_shaders.tsv`, `gl_shaders.tsv`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Api {
    Vk,
    Gl,
}

impl Api {
    pub fn dir(self) -> &'static str {
        match self {
            Api::Vk => "vk",
            Api::Gl => "gl",
        }
    }
    pub fn table_name(self) -> &'static str {
        match self {
            Api::Vk => "vk_shaders.tsv",
            Api::Gl => "gl_shaders.tsv",
        }
    }
}

/// What a run of [`vk::build`] or [`gl::build`] made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layer {
    pub api: Api,
    /// the table, as the Python writes it (`'\n'.join(tsv) + '\n'`)
    pub table: String,
    /// `(file name, MSL text)` of every Metal function the Python's library holds, in the order the Python passes them to the Metal compiler: `<key>.metal`,
    /// `<key>_d.metal`, `<key>_vp<n>.metal` (Vulkan), `<key>_v.metal` / `<key>_f.metal` (GL). The function in `<name>.metal` is `vk_<name>` / `gl_<name>`.
    pub msl: Vec<(String, String)>,
    /// Shaders eligible for AIR compilation ([`air`]: Vulkan compute/fragment/vertex and OpenGL vertex/fragment): `<api>_<job.name>` goes to
    /// `<out>/<api>/air/<job.name>.metallib` ([`Layer::write_air`]), which the host loads before `msl/<job.name>.metal`.
    pub air: Vec<air::AirJob>,
    /// the lines the Python prints on stdout (`[RED] ... does not translate`, the skipped stages, the summary)
    pub log: Vec<String>,
    /// shaders in the table
    pub shaders: usize,
}

/// Removes the staging copies (`msl.tmp.<pid>`, `air.tmp[.<pid>]`, `<table>.part.<pid>`) a killed earlier process left in `dir`: nothing reads
/// them and each holds a whole shader set. This process's own are left to [`Layer::write`] and [`Layer::write_air`].
fn sweep_stale_staging(dir: &Path, table: &str) {
    let pid = std::process::id().to_string();
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let table_part = format!("{table}.part.");
    for e in rd.flatten() {
        let n = e.file_name();
        let n = n.to_string_lossy();
        let rest = ["msl.tmp.", "air.tmp.", table_part.as_str()]
            .iter()
            .find_map(|p| n.strip_prefix(p));
        let stale = match rest {
            Some(r) => r != pid,
            None => n == "air.tmp",
        };
        if stale {
            let p = e.path();
            let _ = if p.is_dir() {
                std::fs::remove_dir_all(&p)
            } else {
                std::fs::remove_file(&p)
            };
        }
    }
}

impl Layer {
    /// `<out>/<api>/<api>_shaders.tsv` and `<out>/<api>/msl/<name>.metal`. Files are staged and swapped atomically; an existing `air/` is removed only once the new `msl/` and table are ready.
    pub fn write(&self, out: &Path) -> std::io::Result<()> {
        let dir = out.join(self.api.dir());
        std::fs::create_dir_all(&dir)?;
        sweep_stale_staging(&dir, self.api.table_name());
        let msl = dir.join("msl");
        let msl_tmp = dir.join(format!("msl.tmp.{}", std::process::id()));
        if msl_tmp.exists() {
            let _ = std::fs::remove_dir_all(&msl_tmp);
        }
        let table_dst = dir.join(self.api.table_name());
        let table_tmp = dir.join(format!(
            "{}.part.{}",
            self.api.table_name(),
            std::process::id()
        ));
        let stage_res: std::io::Result<()> = (|| {
            std::fs::create_dir_all(&msl_tmp)?;
            for (name, text) in &self.msl {
                std::fs::write(msl_tmp.join(name), text.as_bytes())?;
            }
            std::fs::write(&table_tmp, self.table.as_bytes())?;
            Ok(())
        })();
        if let Err(e) = stage_res {
            let _ = std::fs::remove_dir_all(&msl_tmp);
            let _ = std::fs::remove_file(&table_tmp);
            return Err(e);
        }
        if msl.is_dir() {
            std::fs::remove_dir_all(&msl)?;
        }
        std::fs::rename(&msl_tmp, &msl)?;
        std::fs::rename(&table_tmp, &table_dst)?;
        // an `air/` of an earlier library would shadow the new Metal source ([`Layer::write_air`] makes the new one)
        if dir.join("air").is_dir() {
            std::fs::remove_dir_all(dir.join("air"))?;
        }
        Ok(())
    }

    /// `<out>/<api>/air/<name>.metallib` for every function of [`Layer::air`] the AIR compiler `translate` makes (`(&AirJob, function name)` -> the `.metallib`, or why
    /// not); an existing `air/` folder is replaced, and one is made only when a function is written. Returns how many were written and the refusals,
    /// `(name, why)`: those functions keep their Metal source.
    pub fn write_air(
        &self,
        out: &Path,
        translate: &air::TranslateFn,
    ) -> std::io::Result<(usize, Vec<(String, String)>)> {
        let dir = out.join(self.api.dir()).join("air");
        let made: Vec<(String, Result<Vec<u8>, String>)> = {
            use rayon::prelude::*;
            self.air
                .par_iter()
                .map(|job| {
                    let f = format!("{}_{}", self.api.dir(), job.name);
                    (job.name.clone(), translate(job, &f))
                })
                .collect()
        };
        let tmp_dir = out
            .join(self.api.dir())
            .join(format!("air.tmp.{}", std::process::id()));
        if tmp_dir.exists() {
            let _ = std::fs::remove_dir_all(&tmp_dir);
        }
        let (mut n, mut refused) = (0, Vec::new());
        let write_res: std::io::Result<()> = (|| {
            for (name, r) in made {
                match r {
                    Ok(lib) => {
                        if n == 0 {
                            std::fs::create_dir_all(&tmp_dir)?;
                        }
                        let tmp = tmp_dir.join(format!("{name}.metallib.part"));
                        std::fs::write(&tmp, &lib)?;
                        std::fs::rename(&tmp, tmp_dir.join(format!("{name}.metallib")))?;
                        n += 1;
                    }
                    Err(e) => refused.push((name, e)),
                }
            }
            if dir.is_dir() {
                std::fs::remove_dir_all(&dir)?;
            }
            if n > 0 {
                std::fs::rename(&tmp_dir, &dir)?;
            }
            Ok(())
        })();
        if let Err(e) = write_res {
            let _ = std::fs::remove_dir_all(&tmp_dir);
            return Err(e);
        }
        Ok((n, refused))
    }
}

/// The version of what this crate writes, for a pack's `layer` line: a digest of the sources that decide the bytes (a change of any of them makes every layer
/// pack built before it out of date, as `split_version` does for the NVN split)
pub fn layer_version() -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    for s in [
        include_str!("vk.rs"),
        include_str!("vk_gro.rs"),
        include_str!("smolv.rs"),
        include_str!("gl.rs"),
        include_str!("mvgl.rs"),
        include_str!("walk.rs"),
        include_str!("py.rs"),
        include_str!("spv.rs"),
        include_str!("air.rs"),
        include_str!("tools.rs"),
        include_str!("game.rs"),
    ] {
        h.update(s.as_bytes());
        h.update([0u8]);
    }
    h.finalize()
        .iter()
        .take(6)
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A failure that stops the whole run, as the Python's `red()` (`sys.exit('[RED] ...')`) or an exception it does not catch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fatal(pub String);

impl std::fmt::Display for Fatal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Fatal {}

/// `red(msg)`: the text `sys.exit` prints
pub fn red<T>(msg: impl AsRef<str>) -> Result<T, Fatal> {
    Err(Fatal(format!("[RED] {}", msg.as_ref())))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layer(air: &[(&str, &[u8])]) -> Layer {
        Layer {
            api: Api::Vk,
            table: "a\tcomp:1,1,1\t\tmsl/a.metal\n".into(),
            msl: vec![
                ("a.metal".into(), "// a".into()),
                ("b.metal".into(), "// b".into()),
            ],
            air: air
                .iter()
                .map(|(n, w)| air::AirJob {
                    name: n.to_string(),
                    spv: w.to_vec(),
                    argument_buffer: false,
                    expected_argbuf0_slots: None,
                    argbuf0_layout: None,
                    flip_vert_y: false,
                    fixup_clipspace: false,
                    use_opname_for_user_attr: false,
                })
                .collect(),
            log: vec![],
            shaders: 2,
        }
    }

    #[test]
    fn write_air_writes_what_translates_and_replaces_an_old_folder() {
        let out = std::env::temp_dir().join(format!("glvk-air-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&out);
        let l = layer(&[("a", b"ok"), ("b", b"no")]);
        l.write(&out).unwrap();
        std::fs::create_dir_all(out.join("vk/air")).unwrap();
        std::fs::write(out.join("vk/air/old.metallib"), b"x").unwrap();
        let tr = |job: &air::AirJob, f: &str| -> Result<Vec<u8>, String> {
            if job.spv == b"ok" {
                Ok(format!("lib {f}").into_bytes())
            } else {
                Err(format!("refused {f}"))
            }
        };
        let (n, refused) = l.write_air(&out, &tr).unwrap();
        assert_eq!(n, 1);
        assert_eq!(refused, vec![("b".to_string(), "refused vk_b".to_string())]);
        assert_eq!(
            std::fs::read(out.join("vk/air/a.metallib")).unwrap(),
            b"lib vk_a"
        );
        let mut names: Vec<_> = std::fs::read_dir(out.join("vk/air"))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        names.sort();
        assert_eq!(names, vec![std::ffi::OsString::from("a.metallib")]);
        // nothing translates: no folder; and a rewrite of the layer drops the AIR of the library before it
        assert_eq!(layer(&[("b", b"no")]).write_air(&out, &tr).unwrap().0, 0);
        assert!(!out.join("vk/air").exists());
        l.write_air(&out, &tr).unwrap();
        l.write(&out).unwrap();
        assert!(!out.join("vk/air").exists());
        assert!(out.join("vk/msl/b.metal").is_file());
        std::fs::remove_dir_all(&out).unwrap();
    }
}

#[cfg(test)]
mod stale_staging_tests {
    use super::sweep_stale_staging;

    #[test]
    fn sweep_keeps_live_files_and_own_staging() {
        let dir = std::env::temp_dir().join(format!("glvk-sweep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let pid = std::process::id();
        for d in [
            "msl",
            "air",
            "msl.tmp.1",
            "air.tmp",
            &format!("msl.tmp.{pid}"),
        ] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        for f in [
            "vk_shaders.tsv",
            "vk_shaders.tsv.part.1",
            &format!("vk_shaders.tsv.part.{pid}"),
        ] {
            std::fs::write(dir.join(f), b"x").unwrap();
        }
        sweep_stale_staging(&dir, "vk_shaders.tsv");
        for gone in ["msl.tmp.1", "air.tmp", "vk_shaders.tsv.part.1"] {
            assert!(!dir.join(gone).exists(), "{gone}");
        }
        for kept in [
            "msl",
            "air",
            "vk_shaders.tsv",
            &format!("msl.tmp.{pid}"),
            &format!("vk_shaders.tsv.part.{pid}"),
        ] {
            assert!(dir.join(kept).exists(), "{kept}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
