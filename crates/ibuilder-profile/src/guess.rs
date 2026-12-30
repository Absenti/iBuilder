//! `profile_guess.guess(F)`: the profile keys a game's own files decide, each with the reason written above it in
//! `game.tsv`. Every rule is the Python's; keys left out keep `game.py`'s defaults.
use crate::error::{Error, Result};
use crate::facts::{Facts, ModFacts, kind};
use crate::pyutil::{floordiv, hex};
use crate::syms::{HookSet, dynsyms};
use crate::{nso, search};
use std::collections::BTreeSet;
use std::io::Read;
use std::path::Path;

pub const APP_POOL: i128 = 0xCD50_0000; // the application memory pool of a 4 GB Switch (3285 MiB)
pub const OUNCE_POOL: i128 = 0x2_4000_0000; // a Switch 2 game's (9 GB of 12 GB, not measured)
pub const MIB: i128 = 1 << 20;
pub const HEAP_API: &str = "_ZN2nn2os17SetMemoryHeapSizeEm";
/// `shader_key_skip` of a Frostbite game (FC 25, 26 and 27's tables): see [`guess`].
pub const FROSTBITE_KEY_SKIP: &str = "0x7d0+0x18";
pub const FROSTBITE_KEY_SKIP_WHY: &str = "Frostbite hands a shader the control section of an earlier one: GLSLC's compile information there is left out of the shader keys";
pub const GPU_DRIVERS: [&str; 2] = ["NintendoSDK_OpenGL", "NintendoSDK_Vulkan"];

/// `{key: (value, reason)}` in profile order (a Python dict: insertion-ordered, `update` replaces in place).
#[derive(Clone, Debug, Default)]
pub struct Guess(pub Vec<(String, (String, String))>);

impl Guess {
    pub fn get(&self, key: &str) -> Option<&(String, String)> {
        self.0.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }
    pub fn set(&mut self, key: &str, v: (String, String)) {
        if let Some(s) = self.0.iter_mut().find(|(k, _)| k == key) {
            s.1 = v;
        } else {
            self.0.push((key.to_string(), v));
        }
    }
    pub fn iter(&self) -> impl Iterator<Item = &(String, (String, String))> {
        self.0.iter()
    }
}

/// `load_order(m)`: main, the subsdks by number, sdk.
pub fn load_order(m: &str) -> (bool, bool, u64) {
    let n = m
        .strip_prefix("subsdk")
        .filter(|r| !r.is_empty() && r.bytes().all(|b| b.is_ascii_digit()))
        .map_or(0, |r| r.parse::<u64>().unwrap_or(u64::MAX));
    (m != "main", m == "sdk", n)
}

/// `profile_guess.main_modules(exefs, modules)`: the modules a hand-written list leaves out that `main` imports from, in load order: a module's slot is not
/// fixed across a game's versions.  Never a GPU driver.  Reads nothing when the ExeFS holds no other module.
pub fn main_modules(exefs: &Path, listed: &[String], hooks: &HookSet) -> Result<Vec<String>> {
    // `nso_files`: the code modules of the folder, rtld apart, in name order
    let mut names: Vec<String> = std::fs::read_dir(exefs)?
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| {
            let mut magic = [0u8; 4];
            n != "rtld"
                && std::fs::File::open(exefs.join(n))
                    .and_then(|mut f| f.read_exact(&mut magic))
                    .is_ok()
                && &magic == b"NSO0"
        })
        .collect();
    names.sort();
    if names.iter().all(|n| listed.contains(n)) {
        return Ok(Vec::new());
    }
    // `modules_supplying`: what each exports, then what main wants that neither a listed module nor the host supplies
    let (mut want, mut have) = (BTreeSet::new(), BTreeSet::new());
    let mut others: Vec<(String, BTreeSet<String>, String)> = Vec::new();
    for name in names {
        let img = nso::load_file(&exefs.join(&name))?.image;
        let syms = dynsyms(&img)?;
        if name == "main" {
            want.extend(syms.iter().filter(|s| !s.defined).map(|s| s.name.clone()));
        }
        let exports: BTreeSet<String> = syms
            .iter()
            .filter(|s| s.defined && (s.bind == 1 || s.bind == 2))
            .map(|s| s.name.clone())
            .collect();
        if listed.contains(&name) {
            have.extend(exports);
        } else {
            let comps: BTreeSet<String> = search::nintendo_sdk_components(&img)
                .into_iter()
                .map(|c| String::from_utf8_lossy(&c).into_owned())
                .collect();
            let kind = kind(&comps, &exports);
            others.push((name, exports, kind));
        }
    }
    others.sort_by_key(|(n, _, _)| load_order(n)); // stable
    Ok(others
        .into_iter()
        .filter(|(_, exports, kind)| {
            !GPU_DRIVERS.contains(&kind.as_str())
                && exports
                    .iter()
                    .any(|s| want.contains(s) && !have.contains(s) && !hooks.contains(s))
        })
        .map(|(n, _, _)| n)
        .collect())
}

/// `engine(F)`: keys that follow from the engine rather than from a general signal.
fn engine(f: &Facts) -> Vec<(&'static str, (String, String))> {
    if f.romfs.root.contains("hagi.config") {
        // NERD's Hagi Wii layer: the pointer is the touch screen in handheld mode
        return vec![
            (
                "op_mode",
                (
                    "handheld".into(),
                    "Hagi (hagi.config): the Wii pointer is the touch screen in handheld mode"
                        .into(),
                ),
            ),
            (
                "pad_layout",
                (
                    "full".into(),
                    "Hagi: a 3D game pad (D-pad, right stick)".into(),
                ),
            ),
        ];
    }
    vec![]
}

fn module<'a>(f: &'a Facts, name: &str) -> &'a ModFacts {
    f.module(name).expect("module present")
}

pub fn guess(f: &Facts, hooks: &HookSet) -> Result<Guess> {
    let main = f
        .module("main")
        .ok_or_else(|| Error::Format("KeyError: 'main' (no main module in the ExeFS)".into()))?;
    let imp = &main.imports;
    let preset = engine(f);
    let mut g = Guess::default();
    if f.arm32 {
        g.set(
            "arch",
            (
                "32".into(),
                "EXPERIMENTAL: main.npdm says 32-bit ARM code, translated to AArch64 ahead of time; no one checked this game's translation".into(),
            ),
        );
        g.set("pad_layout", ("full".into(), String::new()));
    }

    // Code modules: a subsdk main takes nothing from (nothing the host does not supply itself) is not loaded
    let mut names: Vec<&str> = f
        .mods
        .iter()
        .map(|(n, _)| n.as_str())
        .filter(|n| *n != "rtld")
        .collect();
    names.sort_by_key(|n| load_order(n)); // stable
    let (mut keep, mut drop): (Vec<&str>, Vec<String>) = (vec![], vec![]);
    for name in names {
        let m = module(f, name);
        let takes = m
            .exports
            .iter()
            .any(|s| imp.contains(s) && !hooks.contains(s));
        if name == "main" || name == "sdk" || (takes && !GPU_DRIVERS.contains(&m.kind.as_str())) {
            keep.push(name);
        } else {
            drop.push(format!("{name} ({})", m.kind));
        }
    }
    g.set(
        "modules",
        (
            keep.join(" "),
            if drop.is_empty() {
                "every module main imports from".to_string()
            } else {
                format!(
                    "not loaded, main takes nothing from them the host does not supply: {}",
                    drop.join(", ")
                )
            },
        ),
    );

    // Memory: the guest block is 256 MB in front + heap region + stack region + alias region (hle_svc.c mem_init)
    let giant: i128 = f
        .mods
        .iter()
        .filter(|(n, m)| keep.contains(&n.as_str()) && m.far)
        .map(|(_, m)| m.bss as i128)
        .sum();
    let heap_api = imp.contains(HEAP_API);
    let pool = if f.ounce { OUNCE_POOL } else { APP_POOL };
    let sysres = f.sysres as i128;
    let mem: (i128, i128, i128, String) = if f.arm32 {
        // the host lays a 32-bit guest out itself in its 4 GB of addresses (hle_svc.c mem_init, g_is_arm32): the rows every `arch 32` table has
        (
            0x1_0000_0000,
            0x1000_0000,
            pool,
            "a 32-bit program: the 4 GB of addresses it can name, laid out by the host".into(),
        )
    } else if sysres != 0 {
        // virtual address memory: Engage's 5 GB block. With a heap, the heap check moves the alias / heap split once
        // it sees the heap the game asks for; without one the game maps everything in the alias region itself
        (
            0x1_4000_0000,
            0x1_1800_0000,
            pool,
            format!(
                "the NPDM declares {} MB of system resource (virtual address memory) and main ",
                sysres / MIB
            ) + if heap_api {
                "sets a heap: a 5 GB block with a large alias region; the heap check sizes the heap region from the heap the game asks for"
            } else {
                "never sets a heap: a 5 GB block with a 4.375 GB alias region, where the game maps its memory itself"
            },
        )
    } else {
        let heap: i128 = if heap_api {
            0x1000_0000.max(-floordiv(-(pool - 64 * MIB - giant), 0x1000_0000) * 0x1000_0000)
        } else {
            0x1000_0000
        };
        let why = if heap_api {
            format!(
                "main sets a heap of at most the pool \u{2212} 64 MB{}: a {} MB heap region",
                if giant != 0 {
                    format!(
                        " \u{2212} {} MB of bss (counted as used memory)",
                        giant / MIB
                    )
                } else {
                    String::new()
                },
                heap / MIB
            )
        } else {
            "main never sets a heap (its memory is its own bss): a 256 MB heap region".to_string()
        };
        (0x3000_0000 + heap, 0x1000_0000, pool, why)
    };
    g.set("mem_reserve", (hex(mem.0), mem.3.clone()));
    g.set("mem_alias", (hex(mem.1), String::new()));
    g.set("mem_stack", ("0x10000000".into(), String::new()));
    g.set(
        "app_pool",
        (
            format!("{:#X}", mem.2).replace("0X", "0x"),
            if f.ounce {
                "the sdk is built for the Switch 2 (spec: Ounce): its 9 GB pool".into()
            } else {
                String::new()
            },
        ),
    );
    g.set(
        "sys_resource",
        (
            hex(sysres),
            format!("the NPDM declares {} MB of system resource", sysres / MIB)
                + if sysres != 0 { "" } else { ": IsVirtualAddressMemoryEnabled is false, as on Horizon (Big Brain Academy: Brain vs. Brain sets a heap only then)" },
        ),
    );

    if f.main_markers.contains("Unreal")
        && f.romfs.exts.get(".pak") != 0
        && imp.contains("nvnBootstrapLoader")
    {
        g.set(
            "shader_groups",
            (
                "ShaderArchive-Global-=global ShaderArchive-=game".into(),
                "the decoded shader code archives: the engine's global shaders and the game's material shaders".into(),
            ),
        );
    }
    if f.main_markers.contains("RE Engine") && f.romfs.mags.get("RE Engine PAK") != 0 {
        g.set(
            "shader_groups",
            (
                "re_chunk=sdf".into(),
                "RE Engine: the shaders are SDF definitions inside the KPKA PAKs (shader_split.py kpka_jobs / sdf_shaders), as in Monster Hunter Rise's and PRAGMATA's profiles".into(),
            ),
        );
    }
    // Not for a Switch 2 game: an NVN2 key never reads the rule (`ctl::key_ctl`, the host's `keys_hash`)
    if f.romfs.frostbite && !f.ounce && !f.arm32 {
        g.set(
            "shader_key_skip",
            (FROSTBITE_KEY_SKIP.into(), FROSTBITE_KEY_SKIP_WHY.into()),
        );
    }
    // Unreal takes the layout above with no rule of its own (see profile_guess.py for why)
    for (k, v) in preset {
        g.set(k, v);
    }
    Ok(g)
}

/// `gl_capture.tsv`: the table whose presence in a game's table folder turns the OpenGL capture on (`ibuilder_pipeline::glcapture::wanted`).
pub const GL_CAPTURE_TSV: &str = "gl_capture.tsv";

/// What the game's `main` says about OpenGL beside NVN: the evidence [`GlEvidence::gl_capture`] decides on. From the facts of a full
/// derivation ([`GlEvidence::of_facts`]), or from `main` alone ([`GlEvidence::of_main`]: a provisional table derived before this rule existed).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GlEvidence {
    /// main imports `nvnBootstrapLoader`: the game draws with NVN
    pub nvn: bool,
    /// main imports an EGL function
    pub egl: bool,
    /// main imports the OpenGL shader calls themselves (`glShaderSource`, `glCompileShader`, ...)
    pub gl_calls: bool,
    /// `glShaderSource` named in main ([`Facts::gl_names`])
    pub gl_names: usize,
    /// `\0#version <n>` GLSL strings in main ([`Facts::gl_src`])
    pub gl_src: usize,
    /// GLSL sources with an entry point in main ([`Facts::glsl_src`])
    pub glsl_src: usize,
    /// main imports `glslcCompile`: it compiles its GLSL to NVN itself
    pub glslc: bool,
}

const GL_SHADER_CALLS: [&str; 4] = [
    "glShaderSource",
    "glCompileShader",
    "glCreateShader",
    "glCreateProgram",
];

impl GlEvidence {
    fn of_imports<'a>(imports: impl IntoIterator<Item = &'a String>) -> GlEvidence {
        let mut e = GlEvidence::default();
        for s in imports {
            e.nvn |= s == "nvnBootstrapLoader";
            e.egl |= s.starts_with("egl");
            e.gl_calls |= GL_SHADER_CALLS.contains(&s.as_str());
            e.glslc |= s == "glslcCompile";
        }
        e
    }

    pub fn of_facts(f: &Facts) -> Option<GlEvidence> {
        let main = f.module("main")?;
        Some(GlEvidence {
            gl_names: f.gl_names,
            gl_src: f.gl_src,
            glsl_src: f.glsl_src,
            ..GlEvidence::of_imports(&main.imports)
        })
    }

    /// The same evidence read from the `main` NSO alone (its imports and three byte counts; no other module, no RomFS).
    pub fn of_main(main_nso: &std::path::Path) -> Result<GlEvidence> {
        let m = crate::nso::load_file(main_nso)?;
        let img = &m.image;
        let syms = crate::syms::dynsyms(img)?;
        let imports: Vec<String> = syms
            .into_iter()
            .filter(|s| !s.defined)
            .map(|s| s.name)
            .collect();
        Ok(GlEvidence {
            gl_names: crate::search::count(img, b"glShaderSource"),
            gl_src: crate::search::count_gl_src(img),
            glsl_src: crate::search::glsl_sources(img),
            ..GlEvidence::of_imports(&imports)
        })
    }

    /// Why the guessed profile turns the OpenGL capture on (`ibuilder_pipeline::glcapture`), or `None`: an NVN game that ALSO draws
    /// through OpenGL (Naruto Shippuden: Ultimate Ninja Storm 4's menus) compiles its GLSL at run time, so no shader split finds it. So:
    /// main draws with NVN, and calls the OpenGL shader functions (imported, or named beside an EGL import). Not when main compiles its
    /// own GLSL with GLSLC (Rayman 30th Anniversary Edition names glShaderSource and never uses it).
    pub fn gl_capture(&self) -> Option<String> {
        if !self.nvn || (self.glslc && self.glsl_src > 0) {
            return None;
        }
        let why = if self.gl_calls {
            "main imports nvnBootstrapLoader and the OpenGL shader calls"
        } else if self.egl && self.gl_names > 0 {
            "main imports nvnBootstrapLoader and EGL, and names glShaderSource"
        } else {
            return None;
        };
        Some(format!(
            "{why}{}: an NVN game that also draws through OpenGL (Naruto Shippuden: Ultimate Ninja Storm 4's menus), whose GLSL is compiled at run time",
            if self.gl_src > 0 {
                format!(" ({} GLSL strings in main)", self.gl_src)
            } else {
                String::new()
            }
        ))
    }
}

/// The text of the `gl_capture.tsv` a guessed profile writes: comments only (the pipeline reads the file's presence; the key list is the Mac
/// packer's, which this app does not run).
pub fn gl_capture_table(why: &str) -> String {
    format!(
        "# OpenGL capture turned on by the guessed (provisional) profile, never by a registered or upstream one: {why}.\n\
         # ibuilder_pipeline::glcapture: the boot captures every GLSL source the game compiles (DM_GL_CAPTURE) and the next one translates them; stage 3 also\n\
         # translates the GLSL main holds. No key is listed: all are captured. Delete this file to turn the capture off for this game.\n"
    )
}

/// The text `profile_guess.py <ExeFS> <manifest>` prints: one line per module, the SDK line, then the guessed keys.
pub fn report(f: &Facts, g: &Guess) -> String {
    let mut s = String::new();
    for (n, m) in &f.mods {
        s.push_str(&format!(
            "{n}: {}, build {}, bss {:.1} MB{}, {} imports, {} exports\n",
            m.kind,
            m.bid,
            m.bss as f64 / MIB as f64,
            if m.far { " (far)" } else { "" },
            m.imports.len(),
            m.exports.len()
        ));
    }
    s.push_str(&format!(
        "SDK {}, system resource {} MB, GLSLC outputs in main {}, GLSL sources {}, SPIR-V files {}\n",
        f.sdk,
        f.sysres as i128 / MIB,
        f.glslc,
        f.glsl_src,
        f.romfs.mags.get("SPIR-V")
    ));
    for (k, (v, why)) in g.iter() {
        s.push_str(&format!("{k}\t{v}"));
        if !why.is_empty() {
            s.push_str(&format!("\t# {why}"));
        }
        s.push('\n');
    }
    s
}
