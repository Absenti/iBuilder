//! Stage 4: write the framework with no linker (4a, `assemble.py`'s job, behind `Assembler`), then sign it in process (4b, behind `Signer`; zsign on the phone).

use crate::adapters::{AssembleProgram, AssembleRequest, SignOutcome};
use crate::ctx::Ctx;
use crate::error::{PipelineError, Result};
use crate::markers::write_framework_stamp;
use crate::memory::{mem_line, release_memory};
use crate::rewrite::patched_dir;
use crate::stage::write_stage;
use crate::util::{is_dir, is_file, list_names, rmtree};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// Multi-program manifest file (`DM_PROGRAMS` for `hle_oe.c` on Mac, `PROGRAMS_TSV` for `build_ipa.sh` on iOS).
pub const PROGRAMS_TSV: &str = "programs.tsv";
/// Program index list file (`Gen/dm/programs.txt` in `build_ipa.sh`).
pub const PROGRAMS_TXT: &str = "programs.txt";
/// Environment variable naming `programs.tsv` for multi-program host runs (`hle_oe.c`).
pub const DM_PROGRAMS_ENV: &str = "DM_PROGRAMS";
/// Environment variable naming the embedded Mach-O section tag (`p<N>`) for multi-program iOS runs (`loader.c`, `hle_jit.c`).
pub const DM_EMBED_TAG_ENV: &str = "DM_EMBED_TAG";

/// Embedded section tag for program `index` (`gen_embed.py --tag p<N>`).
pub fn program_tag(index: u16) -> String {
    format!("p{index}")
}

/// Mach-O segment/section names for a module embedded with optional `--tag <tag>` (`gen_embed.py`).
/// Enforces Mach-O's 16-byte segment/section name limit.
pub fn tagged_section_names(tag: Option<&str>, module: &str, arm32: bool) -> Result<Vec<String>> {
    let t = tag.unwrap_or("");
    let sects = if arm32 {
        vec![
            format!("__TEXT,__dm{t}{module}tr"),
            format!("__DM{t}{module}W,__img"),
            format!("__DATA,__dm{t}{module}ix"),
        ]
    } else {
        vec![
            format!("__TEXT,__dm{t}{module}x0"),
            format!("__DM{t}{module}W,__img"),
            format!("__TEXT,__dm{t}{module}x1"),
            format!("__TEXT,__dm{t}{module}x2"),
        ]
    };
    for s in &sects {
        for part in s.split(',') {
            if part.len() > 16 {
                return Err(PipelineError::failed(format!(
                    "Mach-O section/segment name exceeds 16 bytes: {part} (from {s})"
                )));
            }
        }
    }
    Ok(sects)
}

/// One program row of a multi-program application (`build_ipa.sh PROGRAMS_TSV`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProgramEntry {
    pub index: u16,
    pub profile_id: String,
    pub patched: PathBuf,
    pub romfs: PathBuf,
    pub shaders: PathBuf,
    pub gfx_api: String,
    pub modules: Vec<String>,
}

/// One finalized Mac run entry used to emit `programs.tsv` for `DM_PROGRAMS` (`build_ipa_from_nsp.py write_mac_programs`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MacProgramRun {
    pub index: u16,
    pub host: PathBuf,
    pub arg: PathBuf,
    pub cwd: PathBuf,
    pub env: BTreeMap<String, String>,
}

/// Build `flat_root/p<index>/` for one program of a multi-program application.
pub fn make_flat_program(
    patched: &Path,
    flat_root: &Path,
    index: u16,
    modules: &[String],
) -> Result<(PathBuf, usize)> {
    let dst = flat_root.join(program_tag(index));
    let linked = make_flat(patched, &dst, modules)?;
    Ok((dst, linked))
}

/// Write `PROGRAMS_TSV` (`<index>\t<profile>\t<patched>\t<RomFS>\t<shaders>\t<gfx_api>`).
pub fn write_programs_tsv(path: &Path, entries: &[ProgramEntry]) -> Result<usize> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| PipelineError::io(format!("create {}", parent.display()), e))?;
    }
    let mut sorted: Vec<&ProgramEntry> = entries.iter().collect();
    sorted.sort_by_key(|e| e.index);
    let mut lines = vec![
        "# Multi-program table: index<TAB>profile<TAB>patched<TAB>romfs<TAB>shaders<TAB>gfx_api"
            .to_string(),
    ];
    for e in &sorted {
        lines.push(format!(
            "{}\t{}\t{}\t{}\t{}\t{}",
            e.index,
            e.profile_id,
            e.patched.display(),
            e.romfs.display(),
            e.shaders.display(),
            e.gfx_api
        ));
    }
    fs::write(path, lines.join("\n") + "\n")
        .map_err(|e| PipelineError::io(format!("write {}", path.display()), e))?;
    Ok(sorted.len())
}

/// Read `PROGRAMS_TSV` written by [`write_programs_tsv`].
pub fn read_programs_tsv(path: &Path) -> Result<Vec<ProgramEntry>> {
    let text = fs::read_to_string(path)
        .map_err(|e| PipelineError::io(format!("read {}", path.display()), e))?;
    let mut out = Vec::new();
    for (lineno, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() < 6 {
            return Err(PipelineError::failed(format!(
                "{}:{}: expected 6 tab-separated columns, got {}",
                path.display(),
                lineno + 1,
                cols.len()
            )));
        }
        let index: u16 = cols[0].trim().parse().map_err(|_| {
            PipelineError::failed(format!(
                "{}:{}: invalid program index '{}'",
                path.display(),
                lineno + 1,
                cols[0]
            ))
        })?;
        out.push(ProgramEntry {
            index,
            profile_id: cols[1].trim().to_string(),
            patched: PathBuf::from(cols[2].trim()),
            romfs: PathBuf::from(cols[3].trim()),
            shaders: PathBuf::from(cols[4].trim()),
            gfx_api: cols[5].trim().to_string(),
            modules: Vec::new(),
        });
    }
    out.sort_by_key(|e| e.index);
    Ok(out)
}

/// Stage every program's `flat/p<N>/`, `programs.txt`, and `programs.tsv` under `flat_root`.
pub fn assemble_multi_program_flats(
    flat_root: &Path,
    entries: &[ProgramEntry],
) -> Result<Vec<(u16, PathBuf, usize)>> {
    if entries.is_empty() {
        return Err(PipelineError::missing(
            "multi-program assembly needs at least one program entry",
        ));
    }
    fs::create_dir_all(flat_root)
        .map_err(|e| PipelineError::io(format!("create {}", flat_root.display()), e))?;
    let mut sorted: Vec<&ProgramEntry> = entries.iter().collect();
    sorted.sort_by_key(|e| e.index);
    let mut results = Vec::with_capacity(sorted.len());
    let mut index_lines = Vec::with_capacity(sorted.len());
    for e in &sorted {
        let (dir, linked) = make_flat_program(&e.patched, flat_root, e.index, &e.modules)?;
        results.push((e.index, dir, linked));
        index_lines.push(e.index.to_string());
    }
    fs::write(flat_root.join(PROGRAMS_TXT), index_lines.join("\n") + "\n")
        .map_err(|e| PipelineError::io(format!("write {}", PROGRAMS_TXT), e))?;
    write_programs_tsv(&flat_root.join(PROGRAMS_TSV), entries)?;
    Ok(results)
}

/// Write `programs.tsv` beside program 0's run folder for `DM_PROGRAMS` (`hle_oe.c`), matching
/// upstream `build_ipa_from_nsp.py write_mac_programs`. Returns `Ok(None)` for a single-program app.
pub fn write_mac_programs_tsv(
    first: &MacProgramRun,
    siblings: &[MacProgramRun],
) -> Result<Option<PathBuf>> {
    if siblings.is_empty() {
        return Ok(None);
    }
    let Some(parent) = first.cwd.parent() else {
        return Err(PipelineError::failed(format!(
            "program 0 cwd {} has no parent directory",
            first.cwd.display()
        )));
    };
    fs::create_dir_all(parent)
        .map_err(|e| PipelineError::io(format!("create {}", parent.display()), e))?;
    let tsv = parent.join(PROGRAMS_TSV);
    let mut rows = vec![
        "# The programs of this multi-program application (DM_PROGRAMS, hle_oe.c): index, exe, arg, cwd and environment"
            .to_string(),
    ];
    let mut all: Vec<&MacProgramRun> = Vec::with_capacity(1 + siblings.len());
    all.push(first);
    let mut sorted_sibs: Vec<&MacProgramRun> = siblings.iter().collect();
    sorted_sibs.sort_by_key(|r| r.index);
    all.extend(sorted_sibs);

    let shared_save = first.env.get("DM_SAVE").cloned();
    let shared_profile = first.env.get("DM_PROFILE").cloned();
    for r in all {
        let mut kv: BTreeMap<String, String> = r
            .env
            .iter()
            .filter(|(k, _)| !matches!(k.as_str(), "DM_WINDOW" | "DM_AUDIO"))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        if let Some(save) = &shared_save {
            kv.insert("DM_SAVE".into(), save.clone());
        }
        if let Some(prof) = &shared_profile {
            kv.entry("DM_PROFILE".into())
                .or_insert_with(|| prof.clone());
        }
        if r.index > 0 {
            kv.insert("DM_PROGRAM".into(), r.index.to_string());
        }
        let mut fields = vec![
            r.index.to_string(),
            format!("exe={}", first.host.display()),
            format!("arg={}", r.arg.display()),
            format!("cwd={}", r.cwd.display()),
        ];
        for (k, v) in kv {
            fields.push(format!("{k}={v}"));
        }
        rows.push(fields.join("\t"));
    }
    fs::write(&tsv, rows.join("\n") + "\n")
        .map_err(|e| PipelineError::io(format!("write {}", tsv.display()), e))?;
    Ok(Some(tsv))
}

/// One sibling program (`index > 0`) extracted under `<extract_out>/program/<idx>/`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtractedSibling {
    pub index: u16,
    pub title_id: String,
    pub dir: PathBuf,
    pub exe_dir: PathBuf,
    pub romfs: Option<PathBuf>,
    pub modules: Vec<String>,
}

/// Parse `<extract_out>/programs.txt` (`<index>\t<title_id>` rows, ignoring comments and blank lines).
pub fn read_extract_programs_manifest(extract_out: &Path) -> BTreeMap<u16, String> {
    let mut out = BTreeMap::new();
    let Ok(text) = fs::read_to_string(extract_out.join(PROGRAMS_TXT)) else {
        return out;
    };
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split('\t');
        let Some(idx_s) = parts.next() else { continue };
        let Ok(idx) = idx_s.trim().parse::<u16>() else {
            continue;
        };
        if let Some(tid) = parts.next().map(str::trim).filter(|s| !s.is_empty()) {
            out.insert(idx, tid.to_string());
        }
    }
    out
}

/// Discover extracted sibling programs (`index > 0`) under `<extract_out>/program/<idx>/`.
/// Returns entries sorted by `index`, or empty for a single-program game.
pub fn discover_extracted_siblings(
    extract_out: &Path,
    primary_tid: Option<&str>,
) -> Vec<ExtractedSibling> {
    let program_root = extract_out.join("program");
    let Ok(rd) = fs::read_dir(&program_root) else {
        return Vec::new();
    };
    let manifest = read_extract_programs_manifest(extract_out);
    if let (Some(pt), Some(m0)) = (primary_tid, manifest.get(&0))
        && !m0.eq_ignore_ascii_case(pt.trim())
    {
        return Vec::new();
    }
    let parse_tid = |t: &str| {
        u64::from_str_radix(
            t.trim().trim_start_matches("0x").trim_start_matches("0X"),
            16,
        )
        .ok()
    };
    let primary_base = primary_tid.and_then(parse_tid).map(|id| id & !0xFFF);
    const APP_MASK: u64 = 0x00FF_FFFF_FFFF_F000;

    let mut out = Vec::new();
    for entry in rd.flatten() {
        let sub = entry.path();
        if !is_dir(&sub) {
            continue;
        }
        let Some(name) = sub.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Ok(index) = name.parse::<u16>() else {
            continue;
        };
        if index == 0 {
            continue;
        }
        let exe_dir = sub.join("ExeFS");
        let modules = crate::chain::modules_of(&exe_dir);
        if modules.is_empty() {
            continue;
        }
        let romfs = Some(sub.join("RomFS.img"))
            .filter(|p| is_file(p))
            .or_else(|| Some(sub.join("romfs")).filter(|p| is_dir(p)));
        let title_id = manifest
            .get(&index)
            .cloned()
            .or_else(|| crate::chain::extract_title(&sub).map(|t| format!("{t:016X}")))
            .or_else(|| primary_base.map(|b| format!("{:016X}", b + index as u64)))
            .unwrap_or_else(|| program_tag(index));
        if let (Some(pbase), Some(stid)) = (primary_base, parse_tid(&title_id))
            && (stid & APP_MASK) != (pbase & APP_MASK)
        {
            continue;
        }
        out.push(ExtractedSibling {
            index,
            title_id,
            dir: sub,
            exe_dir,
            romfs,
            modules,
        });
    }
    out.sort_by_key(|s| s.index);
    out
}

/// Stage multi-program flat directories (`<extract_out>/flat_multi/p<N>/`), `<extract_out>/flat_multi/programs.tsv`,
/// and `<extract_out>/programs.tsv` (`DM_PROGRAMS` for `hle_oe.c` / `hle_fs.c`) when sibling programs exist under
/// `<extract_out>/program/<idx>/`. Returns `Ok(None)` and removes stale multi-program artifacts for single-program games.
pub fn stage_multi_program_flat(
    ctx: &Ctx,
    host: &Path,
    flat: &Path,
    patched: &Path,
    modules: &[String],
) -> Result<Option<PathBuf>> {
    let extract_out = ctx
        .cfg
        .get_nonempty("extract_out")
        .map(PathBuf::from)
        .unwrap_or_else(|| ctx.docs.extract());
    let primary_tid = ctx.title_id();
    let siblings = discover_extracted_siblings(&extract_out, primary_tid.as_deref());
    let flat_multi = extract_out.join("flat_multi");
    let mac_tsv = extract_out.join(PROGRAMS_TSV);
    if siblings.is_empty() {
        if flat_multi.exists() {
            rmtree(&flat_multi);
        }
        if mac_tsv.exists() {
            let _ = fs::remove_file(&mac_tsv);
        }
        return Ok(None);
    }

    let romfs0 = ctx
        .cfg
        .get_nonempty("romfs")
        .map(PathBuf::from)
        .unwrap_or_else(|| extract_out.join("RomFS.img"));
    let shaders0 = primary_tid
        .as_deref()
        .map(|t| ctx.shader_packs.join(t))
        .unwrap_or_default();
    let gfx0 = crate::settings::game_gfxapi(&patched.join("main").join("main.patched.bin"));

    let mut entries = Vec::with_capacity(1 + siblings.len());
    entries.push(ProgramEntry {
        index: 0,
        profile_id: primary_tid.clone().unwrap_or_else(|| program_tag(0)),
        patched: patched.to_path_buf(),
        romfs: romfs0.clone(),
        shaders: shaders0.clone(),
        gfx_api: gfx0.to_string(),
        modules: modules.to_vec(),
    });
    let sib_profile = |tid: &str| {
        crate::profile::table_dir(ctx, tid)
            .map(|d| d.join("game.tsv"))
            .unwrap_or_else(|| ctx.bundle.join("dm/games").join(tid).join("game.tsv"))
    };
    for sib in &siblings {
        let sib_patched = patched.join("program").join(sib.index.to_string());
        let sib_gfx =
            crate::settings::game_gfxapi(&sib_patched.join("main").join("main.patched.bin"));
        let listed = profile_listed_modules(&sib_profile(&sib.title_id));
        let mods = keep_listed_modules(sib.modules.clone(), listed.as_deref());
        if mods != sib.modules {
            ctx.log(&format!(
                "stage 4a multi-program: program {} loads its profile's modules {} (not {})",
                sib.index,
                mods.join(" "),
                sib.modules.join(" ")
            ));
        }
        entries.push(ProgramEntry {
            index: sib.index,
            profile_id: sib.title_id.clone(),
            patched: sib_patched,
            romfs: sib.romfs.clone().unwrap_or_default(),
            shaders: shaders0.clone(),
            gfx_api: sib_gfx.to_string(),
            modules: mods,
        });
    }

    let staged = assemble_multi_program_flats(&flat_multi, &entries)?;

    let mut env0 = BTreeMap::new();
    if !romfs0.as_os_str().is_empty() {
        env0.insert("DM_ROMFS".into(), romfs0.to_string_lossy().into_owned());
    }
    if let Some(tid) = &primary_tid {
        env0.insert(
            "DM_SAVE".into(),
            ctx.docs
                .game_dir(tid)
                .join("save")
                .to_string_lossy()
                .into_owned(),
        );
    }
    if let Some(prof) = ctx.cfg.get_nonempty("profile") {
        env0.insert("DM_PROFILE".into(), prof.to_string());
    }
    if let Some(tid) = &primary_tid {
        let prof0 = env0.get("DM_PROFILE").map(PathBuf::from);
        add_program_capture_and_pso_env(ctx, tid, prof0.as_deref(), &mut env0);
    }
    env0.insert(DM_EMBED_TAG_ENV.into(), program_tag(0));
    // program 0's nn::jit image, staged in flat/jit/ by do_assemble_unstamped (a row's key leaves the other programs' environment: each row names its own)
    let jit0 = flat.join(crate::jit::JIT_DIR);
    if is_file(&jit0.join("jit.tsv")) {
        env0.insert(
            crate::jit::SERVE_ENV.into(),
            jit0.to_string_lossy().into_owned(),
        );
    }
    let first = MacProgramRun {
        index: 0,
        host: host.to_path_buf(),
        arg: flat_multi.join(program_tag(0)),
        cwd: flat.to_path_buf(),
        env: env0,
    };

    let mut sib_runs = Vec::with_capacity(siblings.len());
    for sib in &siblings {
        let tag = program_tag(sib.index);
        let sib_flat = flat_multi.join(&tag);
        let mut env = BTreeMap::new();
        if let Some(rf) = &sib.romfs {
            env.insert("DM_ROMFS".into(), rf.to_string_lossy().into_owned());
        }
        let sib_prof = sib_profile(&sib.title_id);
        if is_file(&sib_prof) {
            env.insert("DM_PROFILE".into(), sib_prof.to_string_lossy().into_owned());
            // the host would read the table's hexadecimal id as octal (`boot::set_active_profile_env`, for the phone)
            if let Some(id) = crate::tsv::Game::load(sib_prof.parent().unwrap_or(Path::new("")))
                .ok()
                .and_then(|g| crate::boot::host_program_id(&g.get("program_id").ok()?))
            {
                env.insert(crate::boot::PROGRAM_ID_ENV.into(), id);
            }
        }
        add_program_capture_and_pso_env(
            ctx,
            &sib.title_id,
            is_file(&sib_prof).then_some(sib_prof.as_path()),
            &mut env,
        );
        env.insert(DM_EMBED_TAG_ENV.into(), tag.clone());
        // its nn::jit image (Super Mario 64 of Super Mario 3D All-Stars is program 1): from Documents/games/<its id>/jit/ into flat_multi/p<N>/jit/, embedded as
        // __TEXT,__dm<tag>_jit; with its setting jit_capture on a host that runs the plugin (the Mac), a capture folder of its own instead
        let jit_src = crate::jit::game_jit_dir(ctx, &sib.title_id);
        if !cfg!(target_os = "ios") && crate::jit::capture_setting(ctx, &sib.title_id) {
            match crate::jit::new_capture_run(&jit_src) {
                Ok(run) => {
                    ctx.log(&format!(
                        "stage 4a multi-program: program {} captures its nn::jit requests in {} (the setting jit_capture)",
                        sib.index,
                        run.display()
                    ));
                    env.insert(
                        crate::jit::CAPTURE_ENV.into(),
                        run.to_string_lossy().into_owned(),
                    );
                }
                Err(e) => ctx.log(&format!(
                    "stage 4a multi-program: [RED] no nn::jit capture folder in {} ({e})",
                    jit_src.display()
                )),
            }
        }
        if let Some(dir) = crate::jit::stage_image(
            ctx,
            &sib.title_id,
            &sib_flat,
            &format!("program {} ({})", sib.index, sib.title_id),
        ) && !env.contains_key(crate::jit::CAPTURE_ENV)
        {
            env.insert(
                crate::jit::SERVE_ENV.into(),
                dir.to_string_lossy().into_owned(),
            );
        }
        sib_runs.push(MacProgramRun {
            index: sib.index,
            host: host.to_path_buf(),
            arg: sib_flat.clone(),
            cwd: sib_flat,
            env,
        });
    }

    let tsv = write_mac_programs_tsv(&first, &sib_runs)?;
    ctx.log(&format!(
        "stage 4a multi-program: staged {} program(s) under {}{}",
        staged.len(),
        flat_multi.display(),
        tsv.as_ref()
            .map(|p| format!(" ({DM_PROGRAMS_ENV}={})", p.display()))
            .unwrap_or_default()
    ));
    Ok(tsv)
}

/// Populate per-program `DM_VK_CAPTURE` and `DM_PSO_BUNDLE` in a `programs.tsv` row so sibling
/// programs (e.g. Super Mario Sunshine in 3D All-Stars) get their own Vulkan capture / Metal 4
/// pipeline bundle instead of inheriting program 0's `set_game_env` decision.
fn add_program_capture_and_pso_env(
    ctx: &Ctx,
    tid: &str,
    profile_path: Option<&Path>,
    env: &mut BTreeMap<String, String>,
) {
    let base = ctx.docs.game_dir(tid);
    let vk_cap_dir = base.join("vk_capture");
    if is_dir(&vk_cap_dir) || crate::profile::has_vk_capture(ctx, Some(tid), profile_path) {
        env.insert(
            "DM_VK_CAPTURE".into(),
            vk_cap_dir.to_string_lossy().into_owned(),
        );
    }
    let pso_dir = base.join("pso");
    let has_pso = is_dir(&pso_dir)
        && (is_file(&pso_dir.join("prebuilt.tsv"))
            || crate::util::list_names(&pso_dir)
                .iter()
                .any(|n| n.ends_with(".mtl4a")));
    if has_pso {
        env.insert(
            "DM_PSO_BUNDLE".into(),
            pso_dir.to_string_lossy().into_owned(),
        );
    }
}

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
    let nros = crate::nro::nro_names(patched);
    if !nros.is_empty() {
        let src_tsv = patched.join(crate::nro::NRO_TSV);
        let dst_tsv = flat.join(crate::nro::NRO_TSV);
        if fs::hard_link(&src_tsv, &dst_tsv).is_err() {
            fs::copy(&src_tsv, &dst_tsv)
                .map_err(|e| PipelineError::io("copy nro.tsv into flat/", e))?;
        }
        linked += 1;
        for n in &nros {
            let d = patched.join(n);
            if !is_dir(&d) {
                return Err(PipelineError::missing(format!(
                    "the rewrite wrote no NRO {n} in {}",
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
    }
    let mut missing = flat_missing(flat, modules);
    if !nros.is_empty() {
        missing.extend(flat_missing(flat, &nros));
    }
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

/// The `modules` row of a profile table (`game.tsv`), or None when the file or the row is missing.
pub fn profile_listed_modules(profile: &Path) -> Option<Vec<String>> {
    let text = fs::read_to_string(profile).ok()?;
    let row = text.lines().find_map(|l| {
        let (k, v) = l.split_once('\t')?;
        (k.trim() == "modules").then_some(v)
    })?;
    let v: Vec<String> = row.split_whitespace().map(String::from).collect();
    (!v.is_empty()).then_some(v)
}

/// The modules of `found` that a sibling program's profile lists, in the row's order. Super Mario 64 (program 1 of Super Mario 3D All-Stars) lists `main sdk`: its
/// subsdk0 is Nintendo's Vulkan driver, which the host replaces, and loading it crashes on `/dev/nvhost-ctrl-gpu`. `found` unchanged without a row, or when the row's
/// modules leave out `main`.
pub fn keep_listed_modules(found: Vec<String>, listed: Option<&[String]>) -> Vec<String> {
    let Some(listed) = listed else {
        return found;
    };
    let kept: Vec<String> = listed
        .iter()
        .filter(|m| found.contains(m))
        .cloned()
        .collect();
    if kept.iter().any(|m| m == "main") {
        kept
    } else {
        found
    }
}

/// The modules a `flat/` holds (a `<module>.patched.bin` or `<module>.tr.bin` each, excluding NROs listed in `nro.tsv`), for a game whose profile names none: those of `listed` first, in its order, then the others, `main` first and
/// the rest in name order (`chain::modules_of`'s order).
pub fn flat_modules(flat: &Path, listed: &[String]) -> Vec<String> {
    let nros = crate::nro::nro_names(flat);
    let mut found: Vec<String> = list_names(flat)
        .into_iter()
        .filter_map(|n| {
            n.strip_suffix(".patched.bin")
                .or_else(|| n.strip_suffix(".tr.bin"))
                .map(String::from)
        })
        .filter(|m| !m.is_empty() && !nros.contains(m))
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
        15 => "the phone was locked and the certificate could not be read -- unlock it and run again".into(),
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
/// of an IPA), and importing the .p12 later lets the app sign it again to play. 11 (unreadable), 14 (a passphrase that does not fit), 15 (the phone is locked) and 20 (zsign refused) are a .p12 that is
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

/// Stage 4a + 4b without writing `Documents/gameapp.framework` yet: used by the chain, which looks for a cancel first, and by Oodle pre-assembly in stage 3 so a subsequent stage-3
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
    // the game's nn::jit image (Documents/games/<id>/jit/, or built there from its captures) into flat/jit/: embedded as __TEXT,__dm<tag>_jit, served at the boot
    if let Some(tid) = ctx.title_id() {
        crate::jit::stage_image(ctx, &tid, &flat, "the game");
    }
    stage_multi_program_flat(ctx, &host, &flat, &patched, &modules)?;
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
    let mut missing = flat_missing(flat, modules);
    let nros = crate::nro::nro_names(flat);
    if !nros.is_empty() {
        missing.extend(flat_missing(flat, &nros));
    }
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
        // Recover a framework moved aside if the process was killed between the two renames. Not put back: stop, `rmtree` below would erase
        // the only one left.
        fs::rename(&prev_old, fw_dir)
            .map_err(|e| PipelineError::io(format!("restore {}", fw_dir.display()), e))?;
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
    // the code a game made at run time, when its last runs left some for an image: the one thing in flat/ that is newer than the build
    crate::jit::restage_waiting(ctx, flat);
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

/// Discover staged sibling program flat directories (`<extract_out>/flat_multi/p<N>/`) for
/// multi-program Mach-O assembly (`R9-H8`). Returns empty for single-program games.
fn staged_sibling_programs(ctx: &Ctx) -> Vec<AssembleProgram> {
    let extract_out = ctx
        .cfg
        .get_nonempty("extract_out")
        .map(PathBuf::from)
        .unwrap_or_else(|| ctx.docs.extract());
    let flat_multi = extract_out.join("flat_multi");
    let tsv = flat_multi.join(PROGRAMS_TSV);
    let Ok(entries) = read_programs_tsv(&tsv) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for e in entries {
        if e.index == 0 {
            continue;
        }
        let tag = program_tag(e.index);
        let dir = flat_multi.join(&tag);
        let mods = flat_modules(&dir, &[]);
        if !mods.is_empty() {
            out.push(AssembleProgram {
                tag,
                flat: dir,
                modules: mods,
            });
        }
    }
    out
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
    let extra_programs = staged_sibling_programs(ctx);
    let tag = if extra_programs.is_empty() { "" } else { "p0" };
    let asm = ctx.adapters.assembler.clone();
    let info = asm.assemble(
        &AssembleRequest {
            host,
            out,
            flat,
            modules,
            tag,
            extra_programs: &extra_programs,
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
        crate::mods::mark_applied(ctx);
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

    #[test]
    fn make_flat_links_nro_tsv_and_rewritten_nros_and_flat_modules_excludes_them() {
        let d = crate::testutil::TempDir::new("flat-nro");
        let patched = d.join("rewrite");
        let flat = d.join("flat");
        for (sub, name) in [("main", "main"), ("nro0", "nro0")] {
            let dir = patched.join(sub);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join(format!("{name}.patched.bin")), b"BIN").unwrap();
            std::fs::write(
                dir.join(format!("{name}.fixups.tsv")),
                "# TEXT_END\t0x4000\n",
            )
            .unwrap();
            std::fs::write(dir.join(format!("{name}.gates.tsv")), "").unwrap();
        }
        std::fs::write(
            patched.join(crate::nro::NRO_TSV),
            format!(
                "{}\nnro0\t00\t16384\ta.nrr\tloose a.nro\n",
                crate::nro::NRO_TSV_HEADER
            ),
        )
        .unwrap();

        let linked = super::make_flat(&patched, &flat, &["main".to_string()]).unwrap();
        assert_eq!(linked, 7); // 3 for main + nro.tsv + 3 for nro0
        assert!(flat.join(crate::nro::NRO_TSV).is_file());
        assert!(flat.join("nro0.patched.bin").is_file());
        assert_eq!(
            super::flat_modules(&flat, &[]),
            vec!["main".to_string()],
            "flat_modules must not list NROs as ExeFS modules"
        );
    }

    #[test]
    fn tagged_section_names_follow_gen_embed_and_enforce_16_byte_limit() {
        let s0 = super::tagged_section_names(Some(&super::program_tag(0)), "main", false).unwrap();
        assert_eq!(
            s0,
            vec![
                "__TEXT,__dmp0mainx0",
                "__DMp0mainW,__img",
                "__TEXT,__dmp0mainx1",
                "__TEXT,__dmp0mainx2",
            ]
        );
        let s32 = super::tagged_section_names(Some("p1"), "main", true).unwrap();
        assert_eq!(
            s32,
            vec![
                "__TEXT,__dmp1maintr",
                "__DMp1mainW,__img",
                "__DATA,__dmp1mainix",
            ]
        );
        // Module name too long for Mach-O 16-byte section name
        assert!(super::tagged_section_names(Some("p12"), "verylongmodname", false).is_err());
    }

    #[test]
    fn multi_program_flats_and_programs_tsv_roundtrip() {
        let d = crate::testutil::TempDir::new("multi-prog-flat");
        let p0_patched = d.join("patched_p0");
        let p1_patched = d.join("patched_p1");
        for root in [&p0_patched, &p1_patched] {
            let main_dir = root.join("main");
            std::fs::create_dir_all(&main_dir).unwrap();
            std::fs::write(main_dir.join("main.patched.bin"), b"BIN").unwrap();
            std::fs::write(main_dir.join("main.fixups.tsv"), "# TEXT_END\t0x4000\n").unwrap();
            std::fs::write(main_dir.join("main.gates.tsv"), "").unwrap();
        }
        let entries = vec![
            super::ProgramEntry {
                index: 1,
                profile_id: "010049900F546001".into(),
                patched: p1_patched.clone(),
                romfs: d.join("p1/RomFS.img"),
                shaders: d.join("p1/msl"),
                gfx_api: "nvn".into(),
                modules: vec!["main".into()],
            },
            super::ProgramEntry {
                index: 0,
                profile_id: "010049900F546000".into(),
                patched: p0_patched.clone(),
                romfs: d.join("p0/RomFS.img"),
                shaders: d.join("p0/msl"),
                gfx_api: "nvn".into(),
                modules: vec!["main".into()],
            },
        ];
        let flat_root = d.join("flat_multi");
        let staged = super::assemble_multi_program_flats(&flat_root, &entries).unwrap();
        assert_eq!(staged.len(), 2);
        assert_eq!(staged[0].0, 0);
        assert_eq!(staged[0].1, flat_root.join("p0"));
        assert_eq!(staged[1].0, 1);
        assert_eq!(staged[1].1, flat_root.join("p1"));
        assert!(flat_root.join("p0/main.patched.bin").is_file());
        assert!(flat_root.join("p1/main.patched.bin").is_file());
        assert_eq!(
            std::fs::read_to_string(flat_root.join(super::PROGRAMS_TXT)).unwrap(),
            "0\n1\n"
        );
        let parsed = super::read_programs_tsv(&flat_root.join(super::PROGRAMS_TSV)).unwrap();
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].index, 0);
        assert_eq!(parsed[0].profile_id, "010049900F546000");
        assert_eq!(parsed[1].index, 1);
        assert_eq!(parsed[1].profile_id, "010049900F546001");
    }

    #[test]
    fn write_mac_programs_tsv_shares_save_and_filters_window_audio() {
        let d = crate::testutil::TempDir::new("mac-progs-tsv");
        let mut env0 = std::collections::BTreeMap::new();
        env0.insert("DM_SAVE".into(), "/saves/shared".into());
        env0.insert("DM_PROFILE".into(), "/profiles/0100/game.tsv".into());
        env0.insert("DM_WINDOW".into(), "1".into());
        env0.insert("DM_AUDIO".into(), "1".into());
        let first = super::MacProgramRun {
            index: 0,
            host: d.join("dm_host"),
            arg: d.join("p0/patched"),
            cwd: d.join("run/p0"),
            env: env0,
        };
        assert!(
            super::write_mac_programs_tsv(&first, &[])
                .unwrap()
                .is_none()
        );

        let mut env1 = std::collections::BTreeMap::new();
        env1.insert("DM_SAVE".into(), "/saves/other".into());
        env1.insert("DM_ROMFS".into(), "/p1/RomFS.img".into());
        let sib = super::MacProgramRun {
            index: 1,
            host: d.join("ignored_host"),
            arg: d.join("p1/patched"),
            cwd: d.join("run/p1"),
            env: env1,
        };
        let tsv = super::write_mac_programs_tsv(&first, &[sib])
            .unwrap()
            .expect("programs.tsv written");
        assert_eq!(tsv, d.join("run/programs.tsv"));
        let text = std::fs::read_to_string(&tsv).unwrap();
        let data_lines: Vec<&str> = text.lines().filter(|l| !l.starts_with('#')).collect();
        assert_eq!(data_lines.len(), 2);
        assert!(data_lines[0].starts_with("0\texe="));
        assert!(!data_lines[0].contains("DM_WINDOW"));
        assert!(!data_lines[0].contains("DM_AUDIO"));
        assert!(data_lines[0].contains("DM_SAVE=/saves/shared"));
        assert!(data_lines[0].contains("DM_PROFILE=/profiles/0100/game.tsv"));
        assert!(!data_lines[0].contains("DM_PROGRAM="));
        assert!(data_lines[1].starts_with("1\texe="));
        assert!(data_lines[1].contains("DM_SAVE=/saves/shared"));
        assert!(data_lines[1].contains("DM_PROFILE=/profiles/0100/game.tsv"));
        assert!(data_lines[1].contains("DM_PROGRAM=1"));
        assert!(data_lines[1].contains("DM_ROMFS=/p1/RomFS.img"));
    }

    #[test]
    fn discover_extracted_siblings_and_stage_multi_program_flat_and_boot_env() {
        let d = crate::testutil::TempDir::new("multi-prog-e2e");
        let docs = d.join("docs");
        let extract = docs.join("extract");
        let patched = extract.join("rewrite");
        let flat = extract.join("flat");
        let prof = docs.join("profile.tsv");
        let host = d.join("dm_host");
        std::fs::create_dir_all(&extract).unwrap();
        std::fs::write(&host, b"HOST").unwrap();
        std::fs::write(&prof, "title_id\t010049900F546000\n").unwrap();
        std::fs::write(extract.join("RomFS.img"), b"ROM0").unwrap();

        // Program 0 rewritten outputs
        let p0_main = patched.join("main");
        std::fs::create_dir_all(&p0_main).unwrap();
        std::fs::write(p0_main.join("main.patched.bin"), b"BIN0").unwrap();
        std::fs::write(p0_main.join("main.fixups.tsv"), "# TEXT_END\t0x4000\n").unwrap();
        std::fs::write(p0_main.join("main.gates.tsv"), "").unwrap();

        // Sibling program 1 extracted layout + rewritten outputs
        let sib1_exe = extract.join("program/1/ExeFS");
        std::fs::create_dir_all(&sib1_exe).unwrap();
        std::fs::write(sib1_exe.join("main"), b"NSO0sib1").unwrap();
        std::fs::write(extract.join("program/1/RomFS.img"), b"ROM1").unwrap();
        std::fs::write(
            extract.join(super::PROGRAMS_TXT),
            "# index\ttitle_id\n0\t010049900F546000\n1\t010049900F546001\n",
        )
        .unwrap();

        let p1_main = patched.join("program/1/main");
        std::fs::create_dir_all(&p1_main).unwrap();
        std::fs::write(p1_main.join("main.patched.bin"), b"BIN1").unwrap();
        std::fs::write(p1_main.join("main.fixups.tsv"), "# TEXT_END\t0x4000\n").unwrap();
        std::fs::write(p1_main.join("main.gates.tsv"), "").unwrap();

        let siblings = super::discover_extracted_siblings(&extract, Some("010049900F546000"));
        assert_eq!(siblings.len(), 1);
        assert_eq!(siblings[0].index, 1);
        assert_eq!(siblings[0].title_id, "010049900F546001");
        assert_eq!(siblings[0].modules, vec!["main".to_string()]);
        assert_eq!(siblings[0].romfs, Some(extract.join("program/1/RomFS.img")));

        let mut ctx = crate::ctx::Ctx::builder(&docs).build();
        ctx.cfg = crate::config::Config::parse(&format!(
            "extract_out={}\nprofile={}\nromfs={}\n",
            extract.display(),
            prof.display(),
            extract.join("RomFS.img").display()
        ));

        let tsv =
            super::stage_multi_program_flat(&ctx, &host, &flat, &patched, &["main".to_string()])
                .unwrap()
                .expect("programs.tsv written");
        assert_eq!(tsv, extract.join(super::PROGRAMS_TSV));
        assert!(extract.join("flat_multi/p0/main.patched.bin").is_file());
        assert!(extract.join("flat_multi/p1/main.patched.bin").is_file());
        assert!(extract.join("flat_multi/programs.tsv").is_file());

        // boot::set_programs_env exports DM_PROGRAMS pointing to programs.tsv
        let exported = crate::boot::set_programs_env(&ctx);
        assert_eq!(exported, Some(tsv.clone()));
        assert_eq!(
            ctx.env.get(super::DM_PROGRAMS_ENV).as_deref(),
            Some(tsv.to_string_lossy().as_ref())
        );

        // Single-program game: removing program/ clears stale artifacts and leaves DM_PROGRAMS unset
        std::fs::remove_dir_all(extract.join("program")).unwrap();
        let none =
            super::stage_multi_program_flat(&ctx, &host, &flat, &patched, &["main".to_string()])
                .unwrap();
        assert!(none.is_none());
        assert!(!tsv.exists());
        assert!(!extract.join("flat_multi").exists());
        let ctx2 = crate::ctx::Ctx::builder(&docs).build();
        assert!(crate::boot::set_programs_env(&ctx2).is_none());
        assert!(ctx2.env.get(super::DM_PROGRAMS_ENV).is_none());
    }

    #[test]
    fn r10_1_r10_2_invalidate_and_sibling_ownership_guard() {
        let d = crate::testutil::TempDir::new("r10-1-2-cross-game");
        let docs = d.join("docs");
        let extract = docs.join("extract");
        std::fs::create_dir_all(extract.join("program/1/ExeFS")).unwrap();
        std::fs::write(extract.join("program/1/ExeFS/main"), b"NSO0sib").unwrap();
        std::fs::write(
            extract.join(super::PROGRAMS_TXT),
            "# index\ttitle_id\n0\t0100AAAA00000000\n1\t0100AAAA00000001\n",
        )
        .unwrap();
        std::fs::create_dir_all(extract.join("romfs_programs")).unwrap();
        std::fs::write(extract.join("romfs_programs/1.img"), b"ROM").unwrap();
        std::fs::create_dir_all(extract.join("flat_multi/p1")).unwrap();
        std::fs::write(extract.join(super::PROGRAMS_TSV), "p0\n").unwrap();

        // Ownership guard rejects stale siblings when primary_tid belongs to another game.
        assert!(super::discover_extracted_siblings(&extract, Some("0100BBBB00000000")).is_empty());
        // Same game (and Ounce 0x0400 variant of same base) is accepted when manifest[0] matches or absent.
        assert_eq!(
            super::discover_extracted_siblings(&extract, Some("0100AAAA00000000")).len(),
            1
        );

        // invalidate_previous_build_keeping_stage1 keeps stage-1 sibling dirs but sweeps flat_multi/programs.tsv.
        let mut ctx = crate::ctx::Ctx::builder(&docs).build();
        ctx.cfg = crate::config::Config::parse(&format!("extract_out={}\n", extract.display()));
        crate::profile::invalidate_previous_build_keeping_stage1(&ctx);
        assert!(extract.join("program/1/ExeFS/main").is_file());
        assert!(extract.join("romfs_programs/1.img").is_file());
        assert!(!extract.join("flat_multi").exists());
        assert!(!extract.join(super::PROGRAMS_TSV).exists());

        // Full invalidate_previous_build sweeps all cross-game sibling artifacts (R10-1 & R10-2).
        crate::profile::invalidate_previous_build(&ctx);
        assert!(!extract.join("program").exists());
        assert!(!extract.join(super::PROGRAMS_TXT).exists());
        assert!(!extract.join("romfs_programs").exists());
    }
}
