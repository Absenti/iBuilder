//! RomFS native defaults patchers, ports of upstream `dm/tools/*_defaults.py`:
//!
//! * [`basil`]: reviewed, unit-relative 32-bit word edits in a Basil XBIN script archive.
//! * [`feral`]: unconditional integer defaults in Feral's `resources/specifications.xml`.
//! * [`gro`]: Serious Engine `.cfg` integer settings staged into a later-loading `.gro` ZIP overlay.
//! * [`ini`]: guarded integer defaults in a loose INI/CFG file.
//! * [`kt`]: KT Engine `Engine.Device.Switch.VSyncMode` in `COMMON/SETTINGS/SETTINGS.CFG`.
//! * [`ue3`]: cooked Unreal Engine 3 `Coalesced_*.bin` FString config archives.
//!
//! Staged during stage 2 into `extract/romfs-defaults/` ([`stage_for_ctx`]; `extract/program/<n>/romfs-defaults/` for
//! another program of a collection) and appended to `DM_ROMFS_OVERLAY` at boot ([`apply_overlay`]) after any user mod
//! overlays, so user mods and `env.txt` still take precedence.

use crate::adapters::RomfsFile;
use crate::ctx::Ctx;
use crate::tsv::game_table_sources;
use crate::util::{is_dir, is_file, rmtree};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// Which `*_defaults.tsv` rule file a game profile provides (checked in upstream priority order).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Feral,
    Kt,
    Ini,
    Basil,
    Ue3,
    Gro,
}

impl Kind {
    pub const ALL: [Kind; 6] = [
        Kind::Feral,
        Kind::Kt,
        Kind::Ini,
        Kind::Basil,
        Kind::Ue3,
        Kind::Gro,
    ];

    pub fn filename(self) -> &'static str {
        match self {
            Kind::Feral => "feral_defaults.tsv",
            Kind::Kt => "kt_defaults.tsv",
            Kind::Ini => "ini_defaults.tsv",
            Kind::Basil => "basil_defaults.tsv",
            Kind::Ue3 => "ue3_defaults.tsv",
            Kind::Gro => "gro_defaults.tsv",
        }
    }
}

/// Parse a `*_defaults.tsv` file: skip blank lines and `#` comments, split each row on `\t`.
pub fn parse_tsv(text: &str) -> Vec<Vec<String>> {
    text.lines()
        .filter(|line| !line.trim().is_empty() && !line.starts_with('#'))
        .map(|line| line.split('\t').map(str::to_string).collect())
        .collect()
}

/// The folder of the staged files, in both places.
pub const OVERLAY: &str = "romfs-defaults";

/// Where stage 2 writes the staged RomFS defaults: in `extract/`, with the build they belong to. A build that stopped after this stage left the files of the game's new version to the
/// build before it, which still boots, as long as they lay in the game's own folder ([`booted_overlay_dir`]).
pub fn defaults_overlay_dir(ctx: &Ctx) -> PathBuf {
    extract_out(ctx).join(OVERLAY)
}

/// [`defaults_overlay_dir`] of another program of a collection (`index > 0`), beside its RomFS.
pub fn program_overlay_dir(ctx: &Ctx, index: u16) -> PathBuf {
    extract_out(ctx)
        .join("program")
        .join(index.to_string())
        .join(OVERLAY)
}

fn extract_out(ctx: &Ctx) -> PathBuf {
    ctx.cfg
        .get_nonempty("extract_out")
        .map(PathBuf::from)
        .unwrap_or_else(|| ctx.docs.extract())
}

/// The staged files of the build that boots: its own folder, which stage 2 makes even when it stages nothing; a build without it is from before, with its files in `Documents/games/<tid>/`.
fn booted_overlay_dir(ctx: &Ctx, tid: &str) -> PathBuf {
    Some(defaults_overlay_dir(ctx))
        .filter(|d| is_dir(d))
        .unwrap_or_else(|| ctx.docs.game_dir(tid).join(OVERLAY))
}

/// Result of staging RomFS defaults into an overlay directory.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct StageResult {
    pub kind: Option<Kind>,
    pub staged_files: Vec<String>,
}

/// Stage RomFS defaults for a profile directory and RomFS file listing into `out_dir`.
///
/// Mirrors `scripts/build_ipa_from_nsp.py:packed_romfs`:
/// 1. Picks the first matching `*_defaults.tsv` in `Kind::ALL` order, if any.
/// 2. Applies the corresponding patcher to produce changed/added relative paths + bytes.
/// 3. Adds any static files under `profile_dir/romfs_defaults/` that do not already exist in `romfs_files`.
/// 4. Writes the resulting overlay tree to `out_dir` (or removes `out_dir` if nothing changed).
pub fn stage_from_files(
    profile_dir: &Path,
    romfs_files: &[RomfsFile],
    out_dir: &Path,
) -> Result<StageResult, String> {
    let matched = Kind::ALL.into_iter().find_map(|k| {
        let p = profile_dir.join(k.filename());
        is_file(&p).then_some((k, p))
    });

    let static_root = profile_dir.join("romfs_defaults");
    let static_files = if is_dir(&static_root) {
        collect_relative_files(&static_root)?
    } else {
        Vec::new()
    };

    if matched.is_none() && static_files.is_empty() {
        rmtree(out_dir);
        return Ok(StageResult::default());
    }

    let by_path: BTreeMap<&str, &RomfsFile> =
        romfs_files.iter().map(|f| (f.path.as_str(), f)).collect();
    let mut staged: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut kind_out = None;

    if let Some((kind, rules_path)) = matched {
        kind_out = Some(kind);
        let text = fs::read_to_string(&rules_path)
            .map_err(|e| format!("read {}: {e}", rules_path.display()))?;
        let settings = parse_tsv(&text);
        match kind {
            Kind::Gro => {
                let (rel, bytes) = gro::build_overlay_from_romfs(romfs_files, &settings)?;
                if !bytes.is_empty() {
                    if let Some(existing) = by_path.get(rel.as_str()) {
                        let cur = read_romfs_file(existing)?;
                        if cur != bytes {
                            return Err(format!("{rel} already exists with different contents"));
                        }
                    } else {
                        staged.insert(rel, bytes);
                    }
                }
            }
            Kind::Ue3 => {
                let all_paths: Vec<&str> = romfs_files.iter().map(|f| f.path.as_str()).collect();
                let paths = ue3::archive_paths(&all_paths, &settings)?;
                for path in paths {
                    let rf = by_path
                        .get(path.as_str())
                        .ok_or_else(|| format!("missing RomFS file {path}"))?;
                    let data = read_romfs_file(rf)?;
                    let updated = ue3::apply(&data, &settings)?;
                    if updated != data {
                        staged.insert(path, updated);
                    }
                }
            }
            Kind::Feral | Kind::Kt | Kind::Ini | Kind::Basil => {
                let path = match kind {
                    Kind::Feral => feral::PATH.to_string(),
                    Kind::Kt => kt::PATH.to_string(),
                    Kind::Ini => ini::config_path(&settings)?,
                    Kind::Basil => basil::archive_path(&settings)?,
                    _ => unreachable!(),
                };
                let rf = by_path
                    .get(path.as_str())
                    .ok_or_else(|| format!("missing RomFS file {path}"))?;
                let data = read_romfs_file(rf)?;
                let updated = match kind {
                    Kind::Feral => feral::apply(&data, &settings)?,
                    Kind::Kt => kt::apply(&data, &settings)?,
                    Kind::Ini => ini::apply(&data, &settings)?,
                    Kind::Basil => basil::apply(&data, &settings)?,
                    _ => unreachable!(),
                };
                if updated != data {
                    staged.insert(path, updated);
                }
            }
        }
    }

    for (rel, full) in static_files {
        if !by_path.contains_key(rel.as_str()) && !staged.contains_key(rel.as_str()) {
            let bytes = fs::read(&full).map_err(|e| format!("read {}: {e}", full.display()))?;
            staged.insert(rel, bytes);
        }
    }

    if staged.is_empty() {
        rmtree(out_dir);
        return Ok(StageResult {
            kind: kind_out,
            staged_files: Vec::new(),
        });
    }

    rmtree(out_dir);
    for (rel, bytes) in &staged {
        let dst = out_dir.join(rel);
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
        }
        fs::write(&dst, bytes).map_err(|e| format!("write {}: {e}", dst.display()))?;
    }

    Ok(StageResult {
        kind: kind_out,
        staged_files: staged.into_keys().collect(),
    })
}

/// Whether `dir` holds RomFS defaults: a `*_defaults.tsv` rule file or a static `romfs_defaults/` tree.
pub fn has_defaults(dir: &Path) -> bool {
    Kind::ALL.iter().any(|k| is_file(&dir.join(k.filename())))
        || is_dir(&dir.join("romfs_defaults"))
}

/// The folder a game's RomFS defaults come from: the first of the game's table folders (derived, bundle, upstream cache) that has any.
///
/// Upstream reads them from `dm/games/<tid>/` whether or not that folder has a `game.tsv` (`build_ipa_from_nsp.py packed_romfs`), and most
/// of the games that have them run on a derived profile, so the folder is not the profile's ([`crate::profile::table_dir`] needs a `game.tsv`).
pub fn defaults_dir(derived_root: &Path, bundle: &Path, tid: &str) -> Option<PathBuf> {
    if tid.is_empty() {
        return None;
    }
    game_table_sources(derived_root, bundle, tid)
        .into_iter()
        .find(|d| has_defaults(d))
}

/// Stage RomFS defaults for the current build context (called at the end of stage 2 rewrite).
///
/// Failures are logged and leave the original RomFS untouched, matching upstream `packed_romfs`.
pub fn stage_for_ctx(ctx: &Ctx, romfs_files: &[RomfsFile]) {
    let Some(tid) = ctx.title_id() else {
        return;
    };
    stage_for_title(ctx, &tid, romfs_files, &defaults_overlay_dir(ctx));
}

/// [`stage_for_ctx`] of one title into `out_dir`: the game's own, or another program of its collection ([`program_overlay_dir`]).
pub fn stage_for_title(ctx: &Ctx, tid: &str, romfs_files: &[RomfsFile], out_dir: &Path) {
    rmtree(out_dir);
    if let Some(profile_dir) = defaults_dir(&ctx.docs.profile_derived(), &ctx.bundle, tid) {
        stage_logged(ctx, tid, &profile_dir, romfs_files, out_dir);
    }
    match stage_commandline(romfs_files, out_dir) {
        Ok(true) => ctx.log(&format!(
            "stage 2 romfs-defaults: added bin/commandline.txt (REDengine's options, at the root of this copy) into {}",
            out_dir.display()
        )),
        Ok(false) => {}
        Err(e) => ctx.log(&format!(
            "stage 2 romfs-defaults: [RED] cannot add bin/commandline.txt ({e})"
        )),
    }
    // even empty: this build has no other files (`booted_overlay_dir`)
    if let Err(e) = fs::create_dir_all(out_dir) {
        ctx.log(&format!(
            "stage 2 romfs-defaults: [RED] cannot create {}: {e}",
            out_dir.display()
        ));
    }
}

/// `packed_romfs`: REDengine 3's Switch 2 startup reads `bin/commandline.txt` and waits for ever before its first frame without it, and some
/// copies keep the options at the RomFS root (The Witcher 3): they are added where the game asks. A file already staged there takes precedence.
fn stage_commandline(romfs_files: &[RomfsFile], out_dir: &Path) -> Result<bool, String> {
    let find = |path: &str| romfs_files.iter().find(|f| f.path == path);
    let target = out_dir.join("bin").join("commandline.txt");
    let (Some(options), None, Some(_), Some(_)) = (
        find("commandline.txt"),
        find("bin/commandline.txt"),
        find("bin/gameconf.cfg"),
        find("content/content0/shaderswitch2.cache"),
    ) else {
        return Ok(false);
    };
    if target.exists() {
        return Ok(false);
    }
    let bytes = read_romfs_file(options)?;
    fs::create_dir_all(out_dir.join("bin"))
        .and_then(|()| fs::write(&target, bytes))
        .map_err(|e| format!("write {}: {e}", target.display()))?;
    Ok(true)
}

fn stage_logged(
    ctx: &Ctx,
    tid: &str,
    profile_dir: &Path,
    romfs_files: &[RomfsFile],
    out_dir: &Path,
) {
    match stage_from_files(profile_dir, romfs_files, out_dir) {
        Ok(res) if !res.staged_files.is_empty() => {
            ctx.log(&format!(
                "stage 2 romfs-defaults: staged {} file(s) ({}) into {}",
                res.staged_files.len(),
                res.staged_files.join(", "),
                out_dir.display()
            ));
        }
        Ok(_) => {}
        Err(err) => {
            rmtree(out_dir);
            ctx.log(&format!(
                "stage 2 romfs-defaults: cannot set native defaults for {tid} ({err}) -- using the original game image"
            ));
        }
    }
}

/// Attach staged RomFS defaults to `DM_ROMFS_OVERLAY` during `prepare_boot` (after `apply_mods`).
///
/// Appends after any existing `DM_ROMFS_OVERLAY` entries so user mods and `env.txt` take priority.
pub fn apply_overlay(ctx: &Ctx) -> bool {
    let Some(tid) = ctx.title_id() else {
        return false;
    };
    // the program that starts (`boot::set_programs_env`, which names `DM_PROGRAMS` for a collection only): the launcher's files are not another program's
    let program = ctx
        .env
        .get("DM_PROGRAM")
        .filter(|_| {
            ctx.env
                .get(crate::assemble::DM_PROGRAMS_ENV)
                .is_some_and(|v| !v.trim().is_empty())
        })
        .and_then(|v| v.trim().parse::<u16>().ok())
        .unwrap_or(0);
    let dir = if program == 0 {
        booted_overlay_dir(ctx, &tid)
    } else {
        program_overlay_dir(ctx, program)
    };
    if !is_dir(&dir) {
        return false;
    }
    let has_files = collect_relative_files(&dir)
        .map(|v| !v.is_empty())
        .unwrap_or(false);
    if !has_files {
        return false;
    }
    let dir_str = dir.to_string_lossy().into_owned();
    match ctx.env.get("DM_ROMFS_OVERLAY") {
        Some(existing) if !existing.trim().is_empty() => {
            if existing.split(':').any(|p| p == dir_str) {
                return false;
            }
            ctx.env
                .set("DM_ROMFS_OVERLAY", &format!("{existing}:{dir_str}"));
        }
        _ => {
            ctx.env.set("DM_ROMFS_OVERLAY", &dir_str);
        }
    }
    ctx.log(&format!(
        "romfs-defaults: overlay {dir_str} attached to DM_ROMFS_OVERLAY"
    ));
    true
}

fn read_romfs_file(rf: &RomfsFile) -> Result<Vec<u8>, String> {
    let len = usize::try_from(rf.len).map_err(|_| format!("RomFS file {} too large", rf.path))?;
    let data = rf
        .read(0, len)
        .map_err(|e| format!("read RomFS {}: {e}", rf.path))?;
    if data.len() != len {
        return Err(format!("truncated RomFS file {}", rf.path));
    }
    Ok(data)
}

fn collect_relative_files(root: &Path) -> Result<Vec<(String, PathBuf)>, String> {
    fn walk(base: &Path, cur: &Path, out: &mut Vec<(String, PathBuf)>) -> Result<(), String> {
        let entries = fs::read_dir(cur).map_err(|e| format!("read {}: {e}", cur.display()))?;
        let mut children: Vec<PathBuf> = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|e| format!("dir entry {}: {e}", cur.display()))?;
            children.push(entry.path());
        }
        children.sort();
        for path in children {
            if path.is_dir() {
                walk(base, &path, out)?;
            } else if path.is_file() {
                let rel = path
                    .strip_prefix(base)
                    .map_err(|e| format!("strip_prefix: {e}"))?;
                let posix = rel
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("/");
                out.push((posix, path));
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(root, root, &mut out)?;
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

/// Normalize a relative POSIX path like Python's `PurePosixPath(name).as_posix()`, refusing
/// absolute paths, empty paths, and `..` components.
fn normalize_relative_posix(raw: &str) -> Result<String, String> {
    if raw.is_empty() || raw.starts_with('/') {
        return Err(format!("expected a relative path, got {raw:?}"));
    }
    let mut parts = Vec::new();
    for part in raw.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            return Err(format!(
                "expected a relative path without '..', got {raw:?}"
            ));
        }
        parts.push(part);
    }
    if parts.is_empty() {
        return Err(format!("expected a relative path, got {raw:?}"));
    }
    Ok(parts.join("/"))
}

// ============================================================================
// 1. Basil XBIN script archive defaults (`basil_defaults.py`)
// ============================================================================

pub mod basil {
    use sha2::{Digest, Sha256};

    pub const XBIN: &[u8; 8] = b"XBIN\x34\x12\x02\x00";

    pub fn archive_path(settings: &[Vec<String>]) -> Result<String, String> {
        if settings.len() < 2 || settings[0].len() != 3 {
            return Err(
                "expected a Basil archive path, unit name and SHA-256 followed by word edits"
                    .into(),
            );
        }
        let path = &settings[0][0];
        if path.split('/').any(|p| matches!(p, "" | "." | "..")) {
            return Err("expected a path relative to the RomFS root".into());
        }
        Ok(path.clone())
    }

    fn u32_le(data: &[u8], offset: usize) -> Result<u32, String> {
        let end = offset
            .checked_add(4)
            .ok_or_else(|| "truncated Basil archive".to_string())?;
        if end > data.len() {
            return Err("truncated Basil archive".into());
        }
        Ok(u32::from_le_bytes(data[offset..end].try_into().unwrap()))
    }

    fn find_unit<'a>(data: &'a [u8], name: &[u8]) -> Result<(usize, &'a [u8]), String> {
        if !data.starts_with(XBIN)
            || u32_le(data, 8)? as usize != data.len()
            || !matches!(u32_le(data, 16)?, 0x0002_0007 | 0x0006_0007)
        {
            return Err("unrecognized Basil archive".into());
        }
        let count = u32_le(data, 28)? as usize;
        let table = u32_le(data, 32)? as usize;
        let table_end = count
            .checked_mul(8)
            .and_then(|n| table.checked_add(n))
            .ok_or_else(|| "invalid Basil unit directory".to_string())?;
        if table < 36 || table_end > data.len() {
            return Err("invalid Basil unit directory".into());
        }
        let mut matches = Vec::new();
        for i in 0..count {
            let label = u32_le(data, table + i * 8)? as usize;
            let start = u32_le(data, table + i * 8 + 4)? as usize;
            let size = u32_le(data, label)? as usize;
            let name_end = label
                .checked_add(4)
                .and_then(|n| n.checked_add(size))
                .ok_or_else(|| "truncated Basil unit name".to_string())?;
            if name_end > data.len() {
                return Err("truncated Basil unit name".into());
            }
            if size == name.len() && &data[label + 4..name_end] == name {
                matches.push(start);
            }
        }
        if matches.len() != 1 {
            return Err(format!(
                "expected one Basil unit named {}",
                String::from_utf8_lossy(name)
            ));
        }
        let start = matches[0];
        let length = u32_le(
            data,
            start
                .checked_add(8)
                .ok_or("invalid Basil unit extent or header")?,
        )? as usize;
        let end = start
            .checked_add(length)
            .ok_or_else(|| "invalid Basil unit extent or header".to_string())?;
        if length < 40 || end > data.len() || &data[start..start + 8] != XBIN {
            return Err("invalid Basil unit extent or header".into());
        }
        Ok((start, &data[start..end]))
    }

    fn parse_offset(raw: &str) -> Result<usize, String> {
        let s = raw.trim();
        let val = if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
            usize::from_str_radix(hex, 16)
        } else {
            s.parse::<usize>()
        };
        val.map_err(|_| format!("invalid Basil offset {raw:?}"))
    }

    fn parse_hex4(raw: &str) -> Result<[u8; 4], String> {
        let s = raw.trim();
        if s.len() != 8 || !s.is_ascii() {
            return Err(format!("expected 4-byte hex word, got {raw:?}"));
        }
        let mut out = [0u8; 4];
        for i in 0..4 {
            out[i] = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16)
                .map_err(|_| format!("invalid hex word {raw:?}"))?;
        }
        Ok(out)
    }

    pub fn apply(data: &[u8], settings: &[Vec<String>]) -> Result<Vec<u8>, String> {
        if settings.len() < 2 || settings[0].len() != 3 {
            return Err(
                "expected a Basil archive path, unit name and SHA-256 followed by word edits"
                    .into(),
            );
        }
        let name = &settings[0][1];
        let digest = &settings[0][2];
        let (start, unit) = find_unit(data, name.as_bytes())?;
        let mut stock = unit.to_vec();
        let mut updated = unit.to_vec();
        for row in &settings[1..] {
            if row.len() != 3 {
                return Err(format!("expected 3 columns for Basil edit in {name}"));
            }
            let (offset_str, original, replacement) = (&row[0], &row[1], &row[2]);
            let at = parse_offset(offset_str)
                .map_err(|_| format!("expected the reviewed Basil word at {name}+{offset_str}"))?;
            let before = parse_hex4(original)
                .map_err(|_| format!("expected the reviewed Basil word at {name}+{offset_str}"))?;
            let after = parse_hex4(replacement)
                .map_err(|_| format!("expected the reviewed Basil word at {name}+{offset_str}"))?;
            let Some(end) = at.checked_add(4) else {
                return Err(format!(
                    "expected the reviewed Basil word at {name}+{offset_str}"
                ));
            };
            if at % 4 != 0
                || end > unit.len()
                || (unit[at..end] != before && unit[at..end] != after)
            {
                return Err(format!(
                    "expected the reviewed Basil word at {name}+{offset_str}"
                ));
            }
            stock[at..end].copy_from_slice(&before);
            updated[at..end].copy_from_slice(&after);
        }
        let got_digest: String = Sha256::digest(&stock)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        if got_digest != *digest {
            return Err(format!("unrecognized implementation of {name}"));
        }
        if updated == unit {
            return Ok(data.to_vec());
        }
        let mut out = Vec::with_capacity(data.len());
        out.extend_from_slice(&data[..start]);
        out.extend_from_slice(&updated);
        out.extend_from_slice(&data[start + unit.len()..]);
        Ok(out)
    }
}

// ============================================================================
// 2. Feral `resources/specifications.xml` defaults (`feral_defaults.py`)
// ============================================================================

pub mod feral {
    use std::collections::BTreeMap;

    pub const PATH: &str = "resources/specifications.xml";

    #[derive(Debug)]
    struct XmlNode {
        tag: String,
        attrs: BTreeMap<String, String>,
        children: Vec<XmlNode>,
        /// True when the element had any non-text child (including comments, matching ET with `insert_comments=True`).
        has_child_nodes: bool,
        /// Byte range of inner text inside the original XML document (`None` if self-closing).
        text_span: Option<(usize, usize)>,
        /// Byte range of the whole element (used if converting a self-closing tag).
        elem_span: (usize, usize),
        /// Decoded text content (only meaningful when `!has_child_nodes`).
        text: String,
    }

    struct XmlParser<'a> {
        src: &'a [u8],
        pos: usize,
    }

    impl<'a> XmlParser<'a> {
        fn new(src: &'a [u8]) -> Self {
            let mut pos = 0;
            if src.starts_with(&[0xEF, 0xBB, 0xBF]) {
                pos = 3;
            }
            Self { src, pos }
        }

        fn skip_ws(&mut self) {
            while self.pos < self.src.len() && self.src[self.pos].is_ascii_whitespace() {
                self.pos += 1;
            }
        }

        fn starts_with(&self, pat: &[u8]) -> bool {
            self.src[self.pos..].starts_with(pat)
        }

        fn skip_misc(&mut self) -> Result<(), String> {
            loop {
                self.skip_ws();
                if self.starts_with(b"<!--") {
                    self.skip_comment()?;
                } else if self.starts_with(b"<?") {
                    self.skip_pi()?;
                } else {
                    break;
                }
            }
            Ok(())
        }

        fn skip_comment(&mut self) -> Result<(), String> {
            self.pos += 4;
            let rel = self.src[self.pos..]
                .windows(3)
                .position(|w| w == b"-->")
                .ok_or_else(|| "invalid Feral specifications: unclosed XML comment".to_string())?;
            self.pos += rel + 3;
            Ok(())
        }

        fn skip_pi(&mut self) -> Result<(), String> {
            self.pos += 2;
            let rel = self.src[self.pos..]
                .windows(2)
                .position(|w| w == b"?>")
                .ok_or_else(|| {
                    "invalid Feral specifications: unclosed processing instruction".to_string()
                })?;
            self.pos += rel + 2;
            Ok(())
        }

        fn read_name(&mut self) -> Result<String, String> {
            let start = self.pos;
            while self.pos < self.src.len() {
                let b = self.src[self.pos];
                if b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b':' | b'.') {
                    self.pos += 1;
                } else {
                    break;
                }
            }
            if self.pos == start {
                return Err("invalid Feral specifications: expected XML name".into());
            }
            std::str::from_utf8(&self.src[start..self.pos])
                .map(str::to_string)
                .map_err(|e| format!("invalid Feral specifications: {e}"))
        }

        fn read_attr_value(&mut self) -> Result<String, String> {
            if self.pos >= self.src.len() {
                return Err("invalid Feral specifications: unexpected EOF in attribute".into());
            }
            let quote = self.src[self.pos];
            if quote != b'"' && quote != b'\'' {
                return Err("invalid Feral specifications: expected quoted attribute value".into());
            }
            self.pos += 1;
            let start = self.pos;
            while self.pos < self.src.len() && self.src[self.pos] != quote {
                self.pos += 1;
            }
            if self.pos >= self.src.len() {
                return Err("invalid Feral specifications: unclosed attribute value".into());
            }
            let raw = std::str::from_utf8(&self.src[start..self.pos])
                .map_err(|e| format!("invalid Feral specifications: {e}"))?;
            self.pos += 1;
            unescape_xml(raw)
        }

        fn parse_document(&mut self) -> Result<XmlNode, String> {
            self.skip_misc()?;
            let root = self.parse_element()?;
            self.skip_misc()?;
            if self.pos != self.src.len() {
                return Err("invalid Feral specifications: trailing content after root".into());
            }
            Ok(root)
        }

        fn parse_element(&mut self) -> Result<XmlNode, String> {
            let elem_start = self.pos;
            if !self.starts_with(b"<") || self.starts_with(b"</") {
                return Err("invalid Feral specifications: expected '<'".into());
            }
            self.pos += 1;
            let tag = self.read_name()?;
            let mut attrs = BTreeMap::new();
            loop {
                self.skip_ws();
                if self.starts_with(b"/>") {
                    self.pos += 2;
                    return Ok(XmlNode {
                        tag,
                        attrs,
                        children: Vec::new(),
                        has_child_nodes: false,
                        text_span: None,
                        elem_span: (elem_start, self.pos),
                        text: String::new(),
                    });
                }
                if self.starts_with(b">") {
                    self.pos += 1;
                    break;
                }
                let attr_name = self.read_name()?;
                self.skip_ws();
                if !self.starts_with(b"=") {
                    return Err("invalid Feral specifications: expected '=' in attribute".into());
                }
                self.pos += 1;
                self.skip_ws();
                let attr_val = self.read_attr_value()?;
                attrs.insert(attr_name, attr_val);
            }

            let content_start = self.pos;
            let mut children = Vec::new();
            let mut has_child_nodes = false;
            loop {
                if self.pos >= self.src.len() {
                    return Err(format!(
                        "invalid Feral specifications: unclosed <{tag}> element"
                    ));
                }
                if self.starts_with(b"</") {
                    let content_end = self.pos;
                    self.pos += 2;
                    let close_tag = self.read_name()?;
                    self.skip_ws();
                    if !self.starts_with(b">") || close_tag != tag {
                        return Err(format!(
                            "invalid Feral specifications: mismatched closing tag </{close_tag}> for <{tag}>"
                        ));
                    }
                    self.pos += 1;
                    let text = if !has_child_nodes {
                        let raw = std::str::from_utf8(&self.src[content_start..content_end])
                            .map_err(|e| format!("invalid Feral specifications: {e}"))?;
                        unescape_xml(raw)?
                    } else {
                        String::new()
                    };
                    return Ok(XmlNode {
                        tag,
                        attrs,
                        children,
                        has_child_nodes,
                        text_span: Some((content_start, content_end)),
                        elem_span: (elem_start, self.pos),
                        text,
                    });
                } else if self.starts_with(b"<!--") {
                    has_child_nodes = true;
                    self.skip_comment()?;
                } else if self.starts_with(b"<?") {
                    has_child_nodes = true;
                    self.skip_pi()?;
                } else if self.starts_with(b"<![CDATA[") {
                    self.pos += 9;
                    let rel = self.src[self.pos..]
                        .windows(3)
                        .position(|w| w == b"]]>")
                        .ok_or_else(|| {
                            "invalid Feral specifications: unclosed CDATA section".to_string()
                        })?;
                    self.pos += rel + 3;
                } else if self.starts_with(b"<") {
                    has_child_nodes = true;
                    children.push(self.parse_element()?);
                } else {
                    self.pos += 1;
                }
            }
        }
    }

    fn unescape_xml(s: &str) -> Result<String, String> {
        let mut out = String::with_capacity(s.len());
        let bytes = s.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'&' {
                let semi = bytes[i + 1..]
                    .iter()
                    .position(|&b| b == b';')
                    .ok_or_else(|| {
                        "invalid Feral specifications: unterminated entity".to_string()
                    })?;
                let ent = &s[i + 1..i + 1 + semi];
                match ent {
                    "amp" => out.push('&'),
                    "lt" => out.push('<'),
                    "gt" => out.push('>'),
                    "quot" => out.push('"'),
                    "apos" => out.push('\''),
                    _ if ent.starts_with("#x") || ent.starts_with("#X") => {
                        let cp = u32::from_str_radix(&ent[2..], 16).map_err(|_| {
                            format!("invalid Feral specifications: bad entity &{ent};")
                        })?;
                        let ch = char::from_u32(cp).ok_or_else(|| {
                            format!("invalid Feral specifications: bad entity &{ent};")
                        })?;
                        out.push(ch);
                    }
                    _ if ent.starts_with('#') => {
                        let cp = ent[1..].parse::<u32>().map_err(|_| {
                            format!("invalid Feral specifications: bad entity &{ent};")
                        })?;
                        let ch = char::from_u32(cp).ok_or_else(|| {
                            format!("invalid Feral specifications: bad entity &{ent};")
                        })?;
                        out.push(ch);
                    }
                    _ => {
                        return Err(format!(
                            "invalid Feral specifications: unknown entity &{ent};"
                        ));
                    }
                }
                i += semi + 2;
            } else {
                let ch = s[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
            }
        }
        Ok(out)
    }

    pub fn apply(data: &[u8], settings: &[Vec<String>]) -> Result<Vec<u8>, String> {
        let root = XmlParser::new(data).parse_document()?;
        if root.tag != "gameinfo" {
            return Err("expected a Feral gameinfo document".into());
        }
        // Unconditional <spec> elements: none of their <conditions> children contain child elements
        // (comments inside <conditions> do not count, matching ElementTree's `isinstance(node.tag, str)`).
        let default_specs: Vec<&XmlNode> = root
            .children
            .iter()
            .filter(|node| node.tag == "spec")
            .filter(|spec| {
                !spec
                    .children
                    .iter()
                    .filter(|c| c.tag == "conditions")
                    .any(|cond| !cond.children.is_empty())
            })
            .collect();

        // Map from target byte span to replacement bytes; track edits by element span so
        // repeated rules targeting the same entry stay consistent.
        let mut edits: BTreeMap<(usize, usize), Vec<u8>> = BTreeMap::new();
        let mut changed = false;

        for row in settings {
            if row.len() != 3 {
                return Err("expected 3 columns (path, name, value) in feral_defaults.tsv".into());
            }
            let (path, name, raw_val) = (&row[0], &row[1], &row[2]);
            let mut matches = Vec::new();
            for spec in &default_specs {
                for key in spec.children.iter().filter(|c| c.tag == "regkey") {
                    if key.attrs.get("path").map(String::as_str) == Some(path.as_str()) {
                        for entry in key.children.iter().filter(|c| c.tag == "value") {
                            if entry.attrs.get("name").map(String::as_str) == Some(name.as_str()) {
                                matches.push(entry);
                            }
                        }
                    }
                }
            }
            if matches.len() != 1
                || matches[0].attrs.get("type").map(String::as_str) != Some("integer")
                || matches[0].has_child_nodes
            {
                return Err(format!(
                    "expected one unconditional integer default for {path} / {name}"
                ));
            }
            let parsed: i64 = raw_val
                .trim()
                .parse()
                .map_err(|_| format!("invalid integer value {raw_val:?} for {path} / {name}"))?;
            let value = parsed.to_string();
            let node = matches[0];
            if node.text != value {
                changed = true;
                if let Some((start, end)) = node.text_span {
                    edits.insert((start, end), value.into_bytes());
                } else {
                    // Self-closing `<value .../>` -> `<value ...>VALUE</value>`
                    let (es, ee) = node.elem_span;
                    let mut repl = Vec::new();
                    repl.extend_from_slice(&data[es..ee - 2]);
                    repl.push(b'>');
                    repl.extend_from_slice(value.as_bytes());
                    repl.extend_from_slice(b"</value>");
                    edits.insert((es, ee), repl);
                }
            }
        }

        if !changed {
            return Ok(data.to_vec());
        }
        let mut out = data.to_vec();
        for ((start, end), repl) in edits.into_iter().rev() {
            out.splice(start..end, repl);
        }
        Ok(out)
    }
}

// ============================================================================
// 3. Serious Engine GRO ZIP overlay defaults (`gro_defaults.py`)
// ============================================================================

pub mod gro {
    use super::{normalize_relative_posix, read_romfs_file};
    use crate::adapters::RomfsFile;
    use flate2::Compression;
    use flate2::read::DeflateDecoder;
    use flate2::write::DeflateEncoder;
    use std::collections::{BTreeMap, BTreeSet};
    use std::io::{Read, Write};

    const MAX_GRO_CONFIG_SIZE: u32 = 1 << 20;

    fn is_ident(s: &str) -> bool {
        let bytes = s.as_bytes();
        !bytes.is_empty()
            && (bytes[0].is_ascii_alphabetic() || bytes[0] == b'_')
            && bytes[1..]
                .iter()
                .all(|&b| b.is_ascii_alphanumeric() || b == b'_')
    }

    /// Replace a unique integer assignment `<name> = <int>; [-- comment]` in a Serious Engine `.cfg`.
    pub fn set_integer(data: &[u8], name: &str, value: i64) -> Result<Vec<u8>, String> {
        let name_bytes = name.as_bytes();
        let mut matches: Vec<(usize, usize)> = Vec::new();
        let mut line_start = 0;
        while line_start <= data.len() {
            let line_end = data[line_start..]
                .iter()
                .position(|&b| b == b'\n')
                .map(|rel| line_start + rel)
                .unwrap_or(data.len());
            let mut content_end = line_end;
            if content_end > line_start && data[content_end - 1] == b'\r' {
                content_end -= 1;
            }
            let line = &data[line_start..content_end];
            let mut p = 0;
            while p < line.len() && matches!(line[p], b' ' | b'\t') {
                p += 1;
            }
            if line[p..].starts_with(name_bytes) {
                p += name_bytes.len();
                while p < line.len() && matches!(line[p], b' ' | b'\t') {
                    p += 1;
                }
                if p < line.len() && line[p] == b'=' {
                    p += 1;
                    while p < line.len() && matches!(line[p], b' ' | b'\t') {
                        p += 1;
                    }
                    matches.push((line_start + p, content_end));
                }
            }
            if line_end == data.len() {
                break;
            }
            line_start = line_end + 1;
        }
        if matches.len() != 1 {
            return Err(format!("expected one assignment to {name}"));
        }
        let (rhs_start, rhs_end) = matches[0];
        let rhs = &data[rhs_start..rhs_end];
        let mut q = 0;
        if q < rhs.len() && rhs[q] == b'-' {
            q += 1;
        }
        let digits_start = q;
        while q < rhs.len() && rhs[q].is_ascii_digit() {
            q += 1;
        }
        if q == digits_start {
            return Err(format!("expected an integer assignment to {name}"));
        }
        let num_end = q;
        while q < rhs.len() && matches!(rhs[q], b' ' | b'\t') {
            q += 1;
        }
        if q >= rhs.len() || rhs[q] != b';' {
            return Err(format!("expected an integer assignment to {name}"));
        }
        q += 1;
        while q < rhs.len() && matches!(rhs[q], b' ' | b'\t') {
            q += 1;
        }
        if q < rhs.len() && !rhs[q..].starts_with(b"--") {
            return Err(format!("expected an integer assignment to {name}"));
        }
        let mut out = Vec::with_capacity(data.len() + 16);
        out.extend_from_slice(&data[..rhs_start]);
        out.extend_from_slice(value.to_string().as_bytes());
        out.extend_from_slice(&data[rhs_start + num_end..]);
        Ok(out)
    }

    struct ZipEntry {
        filename: String,
        compression: u16,
        comp_size: u32,
        uncomp_size: u32,
        local_header_offset: u32,
    }

    fn u16_le(b: &[u8], off: usize) -> Result<u16, String> {
        let end = off.checked_add(2).ok_or("truncated ZIP")?;
        if end > b.len() {
            return Err("truncated ZIP".into());
        }
        Ok(u16::from_le_bytes(b[off..end].try_into().unwrap()))
    }

    fn u32_le(b: &[u8], off: usize) -> Result<u32, String> {
        let end = off.checked_add(4).ok_or("truncated ZIP")?;
        if end > b.len() {
            return Err("truncated ZIP".into());
        }
        Ok(u32::from_le_bytes(b[off..end].try_into().unwrap()))
    }

    fn parse_zip_directory(data: &[u8]) -> Result<Vec<ZipEntry>, String> {
        if data.len() < 22 {
            return Err("not a ZIP archive".into());
        }
        let search_start = data.len().saturating_sub(22 + 65_535);
        let eocd = (search_start..=data.len() - 22)
            .rev()
            .find(|&i| &data[i..i + 4] == b"PK\x05\x06")
            .ok_or_else(|| "missing ZIP EOCD".to_string())?;
        let count = u16_le(data, eocd + 10)? as usize;
        let cd_size = u32_le(data, eocd + 12)? as usize;
        let cd_offset = u32_le(data, eocd + 16)? as usize;
        let cd_end = cd_offset
            .checked_add(cd_size)
            .ok_or("invalid ZIP central directory")?;
        if cd_end > eocd {
            return Err("invalid ZIP central directory".into());
        }
        let mut entries = Vec::with_capacity(count);
        let mut pos = cd_offset;
        for _ in 0..count {
            if pos + 46 > cd_end || &data[pos..pos + 4] != b"PK\x01\x02" {
                return Err("invalid ZIP central directory header".into());
            }
            let compression = u16_le(data, pos + 10)?;
            let comp_size = u32_le(data, pos + 20)?;
            let uncomp_size = u32_le(data, pos + 24)?;
            let name_len = u16_le(data, pos + 28)? as usize;
            let extra_len = u16_le(data, pos + 30)? as usize;
            let comment_len = u16_le(data, pos + 32)? as usize;
            let local_header_offset = u32_le(data, pos + 42)?;
            let name_end = pos + 46 + name_len;
            let next = name_end + extra_len + comment_len;
            if next > cd_end {
                return Err("truncated ZIP central directory entry".into());
            }
            let filename = std::str::from_utf8(&data[pos + 46..name_end])
                .map(str::to_string)
                .map_err(|_| "non-UTF-8 ZIP entry name".to_string())?;
            entries.push(ZipEntry {
                filename,
                compression,
                comp_size,
                uncomp_size,
                local_header_offset,
            });
            pos = next;
        }
        Ok(entries)
    }

    fn read_zip_entry(data: &[u8], entry: &ZipEntry) -> Result<Vec<u8>, String> {
        let lfh = entry.local_header_offset as usize;
        if lfh + 30 > data.len() || &data[lfh..lfh + 4] != b"PK\x03\x04" {
            return Err("invalid ZIP local file header".into());
        }
        let name_len = u16_le(data, lfh + 26)? as usize;
        let extra_len = u16_le(data, lfh + 28)? as usize;
        let payload_start = lfh
            .checked_add(30)
            .and_then(|n| n.checked_add(name_len))
            .and_then(|n| n.checked_add(extra_len))
            .ok_or("invalid ZIP local header")?;
        let payload_end = payload_start
            .checked_add(entry.comp_size as usize)
            .ok_or("invalid ZIP entry size")?;
        if payload_end > data.len() {
            return Err("truncated ZIP entry data".into());
        }
        let payload = &data[payload_start..payload_end];
        let out = match entry.compression {
            0 => payload.to_vec(),
            8 => {
                let mut dec = DeflateDecoder::new(payload);
                let mut buf = Vec::with_capacity(entry.uncomp_size as usize);
                dec.read_to_end(&mut buf)
                    .map_err(|e| format!("deflate error: {e}"))?;
                buf
            }
            other => return Err(format!("unsupported ZIP compression method {other}")),
        };
        if out.len() != entry.uncomp_size as usize {
            return Err("ZIP entry size mismatch".into());
        }
        Ok(out)
    }

    fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &byte in data {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
        !crc
    }

    fn write_zip_deflated(entries: &BTreeMap<String, Vec<u8>>) -> Result<Vec<u8>, String> {
        let mut out = Vec::new();
        let mut central = Vec::new();
        for (name, plain) in entries {
            let name_bytes = name.as_bytes();
            let crc = crc32(plain);
            let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
            enc.write_all(plain)
                .map_err(|e| format!("zip deflate: {e}"))?;
            let comp = enc.finish().map_err(|e| format!("zip deflate: {e}"))?;

            let lfh_offset = u32::try_from(out.len()).map_err(|_| "ZIP too large")?;
            let comp_len = u32::try_from(comp.len()).map_err(|_| "ZIP entry too large")?;
            let plain_len = u32::try_from(plain.len()).map_err(|_| "ZIP entry too large")?;
            let name_len = u16::try_from(name_bytes.len()).map_err(|_| "ZIP name too long")?;

            // Local file header
            out.extend_from_slice(b"PK\x03\x04");
            out.extend_from_slice(&20u16.to_le_bytes()); // version needed
            out.extend_from_slice(&0u16.to_le_bytes()); // flags
            out.extend_from_slice(&8u16.to_le_bytes()); // method: deflate
            out.extend_from_slice(&0u16.to_le_bytes()); // mod time
            out.extend_from_slice(&0u16.to_le_bytes()); // mod date
            out.extend_from_slice(&crc.to_le_bytes());
            out.extend_from_slice(&comp_len.to_le_bytes());
            out.extend_from_slice(&plain_len.to_le_bytes());
            out.extend_from_slice(&name_len.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes()); // extra len
            out.extend_from_slice(name_bytes);
            out.extend_from_slice(&comp);

            // Central directory header
            central.extend_from_slice(b"PK\x01\x02");
            central.extend_from_slice(&20u16.to_le_bytes()); // version made by
            central.extend_from_slice(&20u16.to_le_bytes()); // version needed
            central.extend_from_slice(&0u16.to_le_bytes()); // flags
            central.extend_from_slice(&8u16.to_le_bytes()); // method: deflate
            central.extend_from_slice(&0u16.to_le_bytes()); // mod time
            central.extend_from_slice(&0u16.to_le_bytes()); // mod date
            central.extend_from_slice(&crc.to_le_bytes());
            central.extend_from_slice(&comp_len.to_le_bytes());
            central.extend_from_slice(&plain_len.to_le_bytes());
            central.extend_from_slice(&name_len.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes()); // extra len
            central.extend_from_slice(&0u16.to_le_bytes()); // comment len
            central.extend_from_slice(&0u16.to_le_bytes()); // disk start
            central.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
            central.extend_from_slice(&0u32.to_le_bytes()); // external attrs
            central.extend_from_slice(&lfh_offset.to_le_bytes());
            central.extend_from_slice(name_bytes);
        }
        let cd_offset = u32::try_from(out.len()).map_err(|_| "ZIP too large")?;
        let cd_size = u32::try_from(central.len()).map_err(|_| "ZIP too large")?;
        let count = u16::try_from(entries.len()).map_err(|_| "too many ZIP entries")?;
        out.extend_from_slice(&central);
        // EOCD
        out.extend_from_slice(b"PK\x05\x06");
        out.extend_from_slice(&0u16.to_le_bytes()); // disk num
        out.extend_from_slice(&0u16.to_le_bytes()); // cd disk
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // comment len
        Ok(out)
    }

    /// Build a `.gro` overlay from a slice of `(archive_filename, archive_bytes)` in the target's parent folder.
    pub fn build_overlay(
        archives: &[(&str, &[u8])],
        settings: &[Vec<String>],
    ) -> Result<(String, Vec<u8>), String> {
        if settings.len() < 2 || settings[0].len() != 1 {
            return Err("expected a GRO overlay path followed by settings".into());
        }
        let target = normalize_relative_posix(&settings[0][0])
            .map_err(|_| "expected a .gro path relative to the RomFS root".to_string())?;
        if !target.ends_with(".gro") {
            return Err("expected a .gro path relative to the RomFS root".into());
        }
        let target_name = target.rsplit('/').next().unwrap_or(&target);

        let mut wanted: BTreeMap<String, Vec<(String, i64)>> = BTreeMap::new();
        let mut seen: BTreeSet<(String, String)> = BTreeSet::new();
        for row in &settings[1..] {
            if row.len() != 3 {
                return Err("expected 3 columns (member, name, value) in gro_defaults.tsv".into());
            }
            let (member, name, raw_val) = (&row[0], &row[1], &row[2]);
            if !is_ident(name) || !member.ends_with(".cfg") {
                return Err(format!("invalid GRO config setting {member}: {name}"));
            }
            if !seen.insert((member.clone(), name.clone())) {
                return Err(format!("duplicate GRO setting {member}: {name}"));
            }
            let val: i64 = raw_val.trim().parse().map_err(|_| {
                format!("invalid GRO integer value {raw_val:?} for {member}: {name}")
            })?;
            wanted
                .entry(member.clone())
                .or_default()
                .push((name.clone(), val));
        }

        let mut sorted: Vec<(&str, &[u8])> = archives.to_vec();
        sorted.sort_by(|a, b| b.0.cmp(a.0));

        let mut changed: BTreeMap<String, Vec<u8>> = BTreeMap::new();
        for (arch_name, arch_bytes) in sorted {
            if arch_name == target_name {
                continue;
            }
            let entries = parse_zip_directory(arch_bytes)
                .map_err(|e| format!("invalid GRO archive {arch_name}: {e}"))?;
            for entry in &entries {
                if !wanted.contains_key(&entry.filename) {
                    continue;
                }
                let dup_count = entries
                    .iter()
                    .filter(|e| e.filename == entry.filename)
                    .count();
                if dup_count != 1 || entry.uncomp_size > MAX_GRO_CONFIG_SIZE {
                    return Err(format!(
                        "ambiguous or oversized GRO config {}",
                        entry.filename
                    ));
                }
                let data = read_zip_entry(arch_bytes, entry)
                    .map_err(|e| format!("invalid GRO archive {arch_name}: {e}"))?;
                let rules = wanted.remove(&entry.filename).unwrap();
                let mut updated = data.clone();
                for (name, value) in rules {
                    updated = set_integer(&updated, &name, value)?;
                }
                if updated != data {
                    if arch_name > target_name {
                        return Err(format!(
                            "{target_name} would load before {arch_name} for {}",
                            entry.filename
                        ));
                    }
                    changed.insert(entry.filename.clone(), updated);
                }
            }
            if wanted.is_empty() {
                break;
            }
        }
        if !wanted.is_empty() {
            let missing: Vec<&str> = wanted.keys().map(String::as_str).collect();
            return Err(format!(
                "GRO config members missing: {}",
                missing.join(", ")
            ));
        }
        if changed.is_empty() {
            return Ok((target, Vec::new()));
        }
        let zip_bytes = write_zip_deflated(&changed)?;
        Ok((target, zip_bytes))
    }

    /// Build a `.gro` overlay directly from a RomFS file listing.
    pub fn build_overlay_from_romfs(
        romfs_files: &[RomfsFile],
        settings: &[Vec<String>],
    ) -> Result<(String, Vec<u8>), String> {
        if settings.len() < 2 || settings[0].len() != 1 {
            return Err("expected a GRO overlay path followed by settings".into());
        }
        let target = normalize_relative_posix(&settings[0][0])
            .map_err(|_| "expected a .gro path relative to the RomFS root".to_string())?;
        let parent = target.rsplit_once('/').map(|(p, _)| p).unwrap_or("");
        let mut owned: Vec<(String, Vec<u8>)> = Vec::new();
        for rf in romfs_files {
            let (rf_parent, rf_name) = rf.path.rsplit_once('/').unwrap_or(("", rf.path.as_str()));
            if rf_parent == parent && rf_name.ends_with(".gro") {
                owned.push((rf_name.to_string(), read_romfs_file(rf)?));
            }
        }
        let refs: Vec<(&str, &[u8])> = owned
            .iter()
            .map(|(n, b)| (n.as_str(), b.as_slice()))
            .collect();
        build_overlay(&refs, settings)
    }
}

// ============================================================================
// 4. Loose INI integer defaults (`ini_defaults.py`)
// ============================================================================

pub mod ini {
    use super::normalize_relative_posix;
    use std::collections::BTreeSet;

    pub fn config_path(settings: &[Vec<String>]) -> Result<String, String> {
        if settings.len() < 2 || settings[0].len() != 1 {
            return Err(
                "expected an INI path followed by setting, original and new value rows".into(),
            );
        }
        let name = &settings[0][0];
        normalize_relative_posix(name)
            .map_err(|_| format!("expected a relative INI path, got {name:?}"))
    }

    pub fn apply(data: &[u8], settings: &[Vec<String>]) -> Result<Vec<u8>, String> {
        if settings.len() < 2 || settings[0].len() != 1 {
            return Err(
                "expected an INI path followed by setting, original and new value rows".into(),
            );
        }
        let mut edits: Vec<(usize, usize, Vec<u8>)> = Vec::new();
        let mut seen: BTreeSet<&[u8]> = BTreeSet::new();

        for row in &settings[1..] {
            if row.len() != 3 {
                return Err(
                    "expected 3 columns (setting, original, updated) in ini_defaults.tsv".into(),
                );
            }
            let (name, original, updated) = (&row[0], &row[1], &row[2]);
            let name_bytes = name.as_bytes();
            let (target_section, key): (Option<&[u8]>, &[u8]) = if let Some(rest) =
                name_bytes.strip_prefix(b"[")
                && let Some(close) = rest.iter().position(|&b| b == b']')
            {
                let sec = rest[..close].trim_ascii();
                let mut k = &rest[close + 1..];
                while let Some(b) = k.first() {
                    if matches!(b, b' ' | b'\t') {
                        k = &k[1..];
                    } else {
                        break;
                    }
                }
                (Some(sec), k)
            } else {
                (None, name_bytes)
            };
            let before = original.as_bytes();
            let after = updated.as_bytes();
            if key.is_empty()
                || !seen.insert(name_bytes)
                || before.is_empty()
                || !before.iter().all(u8::is_ascii_digit)
                || after.is_empty()
                || !after.iter().all(u8::is_ascii_digit)
            {
                return Err(format!("invalid or duplicate INI rule for {name:?}"));
            }

            let mut matches: Vec<(usize, usize)> = Vec::new();
            let mut current_section: &[u8] = b"";
            let mut line_start = 0;
            while line_start <= data.len() {
                let line_end = data[line_start..]
                    .iter()
                    .position(|&b| b == b'\n')
                    .map(|rel| line_start + rel)
                    .unwrap_or(data.len());
                let mut content_end = line_end;
                if content_end > line_start && data[content_end - 1] == b'\r' {
                    content_end -= 1;
                }
                let line = &data[line_start..content_end];
                let mut p = 0;
                while p < line.len() && matches!(line[p], b' ' | b'\t') {
                    p += 1;
                }
                let trimmed = line[p..].trim_ascii_end();
                if let Some(rest) = trimmed.strip_prefix(b"[")
                    && let Some(inner) = rest.strip_suffix(b"]")
                {
                    current_section = inner.trim_ascii();
                } else if target_section.is_none_or(|sec| current_section == sec)
                    && line[p..].starts_with(key)
                {
                    p += key.len();
                    while p < line.len() && matches!(line[p], b' ' | b'\t') {
                        p += 1;
                    }
                    if p < line.len() && line[p] == b'=' {
                        p += 1;
                        while p < line.len() && matches!(line[p], b' ' | b'\t') {
                            p += 1;
                        }
                        matches.push((line_start + p, content_end));
                    }
                }
                if line_end == data.len() {
                    break;
                }
                line_start = line_end + 1;
            }

            if matches.len() != 1 {
                return Err(format!("expected one INI setting {name}"));
            }
            let (rhs_start, rhs_end) = matches[0];
            let rhs = &data[rhs_start..rhs_end];
            let mut q = 0;
            while q < rhs.len() && rhs[q].is_ascii_digit() {
                q += 1;
            }
            let num_end = q;
            while q < rhs.len() && matches!(rhs[q], b' ' | b'\t') {
                q += 1;
            }
            let comment_ok = q == rhs.len() || matches!(rhs[q], b';' | b'#');
            let token = &rhs[..num_end];
            if num_end == 0 || !comment_ok || (token != before && token != after) {
                return Err(format!("unrecognized INI value for {name}"));
            }
            edits.push((rhs_start, rhs_start + num_end, after.to_vec()));
        }

        edits.sort_by_key(|b| std::cmp::Reverse(b.0));
        let mut out = data.to_vec();
        for (start, end, val) in edits {
            out.splice(start..end, val);
        }
        Ok(out)
    }
}

// ============================================================================
// 5. KT Engine Switch device table defaults (`kt_defaults.py`)
// ============================================================================

pub mod kt {
    pub const PATH: &str = "COMMON/SETTINGS/SETTINGS.CFG";
    const MODES: [&[u8]; 2] = [b"E_VSYNCMODE_30FPS", b"E_VSYNCMODE_60FPS"];

    /// Iterate `(line_start, line_end_without_nl)` spans for every line in `data`.
    fn line_spans(data: &[u8]) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        let mut start = 0;
        while start <= data.len() {
            let end = data[start..]
                .iter()
                .position(|&b| b == b'\n')
                .map(|r| start + r)
                .unwrap_or(data.len());
            out.push((start, end));
            if end == data.len() {
                break;
            }
            start = end + 1;
        }
        out
    }

    fn trim_cr(line: &[u8]) -> &[u8] {
        line.strip_suffix(b"\r").unwrap_or(line)
    }

    /// Find all matches of `^Engine\.Device[ \t]*=[ \t\r\n]*\{(?P<body>.*?)^\}` (non-greedy).
    fn find_device_bodies(data: &[u8]) -> Vec<(usize, usize)> {
        let spans = line_spans(data);
        let mut results = Vec::new();
        let mut i = 0;
        while i < spans.len() {
            let (ls, le) = spans[i];
            let line = trim_cr(&data[ls..le]);
            if let Some(rest) = line.strip_prefix(b"Engine.Device") {
                let mut p = 0;
                while p < rest.len() && matches!(rest[p], b' ' | b'\t') {
                    p += 1;
                }
                if p < rest.len() && rest[p] == b'=' {
                    let after_eq = ls + b"Engine.Device".len() + p + 1;
                    let mut q = after_eq;
                    while q < data.len() && matches!(data[q], b' ' | b'\t' | b'\r' | b'\n') {
                        q += 1;
                    }
                    if q < data.len() && data[q] == b'{' {
                        let body_start = q + 1;
                        // Find the first `}` at column 0 at or after `body_start`.
                        if let Some((close_idx, &(cs, _))) = spans
                            .iter()
                            .enumerate()
                            .skip(i)
                            .find(|&(_, &(s, e))| s >= body_start && e > s && data[s] == b'}')
                        {
                            results.push((body_start, cs));
                            i = close_idx + 1;
                            continue;
                        }
                    }
                }
            }
            i += 1;
        }
        results
    }

    /// Find all matches of `^(?P<indent>[ \t]+)Switch[ \t]*=[ \t\r\n]*\{(?P<body>[^{}]*)^(?P=indent)\}` inside `body`.
    fn find_switch_bodies(body: &[u8]) -> Vec<(usize, usize)> {
        let spans = line_spans(body);
        let mut results = Vec::new();
        let mut i = 0;
        while i < spans.len() {
            let (ls, le) = spans[i];
            let line = trim_cr(&body[ls..le]);
            let mut ind = 0;
            while ind < line.len() && matches!(line[ind], b' ' | b'\t') {
                ind += 1;
            }
            if ind > 0 && line[ind..].starts_with(b"Switch") {
                let indent = &line[..ind];
                let rest = &line[ind + b"Switch".len()..];
                let mut p = 0;
                while p < rest.len() && matches!(rest[p], b' ' | b'\t') {
                    p += 1;
                }
                if p < rest.len() && rest[p] == b'=' {
                    let after_eq = ls + ind + b"Switch".len() + p + 1;
                    let mut q = after_eq;
                    while q < body.len() && matches!(body[q], b' ' | b'\t' | b'\r' | b'\n') {
                        q += 1;
                    }
                    if q < body.len() && body[q] == b'{' {
                        let sw_start = q + 1;
                        // Scan forward for a line starting with `indent` followed by `}`, with no `{` or `}` inside.
                        let mut found = None;
                        for (j, &(cs, ce)) in spans.iter().enumerate().skip(i) {
                            if cs < sw_start {
                                continue;
                            }
                            let cline = trim_cr(&body[cs..ce]);
                            if cline.starts_with(indent)
                                && cline.len() > indent.len()
                                && cline[indent.len()] == b'}'
                            {
                                if !body[sw_start..cs].iter().any(|&b| b == b'{' || b == b'}') {
                                    found = Some((j, cs));
                                }
                                break;
                            }
                        }
                        if let Some((close_idx, cs)) = found {
                            results.push((sw_start, cs));
                            i = close_idx + 1;
                            continue;
                        }
                    }
                }
            }
            i += 1;
        }
        results
    }

    /// Find all matches of `^[ \t]+VSyncMode[ \t]*=[ \t]*"(?P<value>[^"]+)"` inside `body`.
    fn find_vsync_values(body: &[u8]) -> Vec<(usize, usize)> {
        let mut results = Vec::new();
        for (ls, le) in line_spans(body) {
            let line = trim_cr(&body[ls..le]);
            let mut p = 0;
            while p < line.len() && matches!(line[p], b' ' | b'\t') {
                p += 1;
            }
            if p == 0 || !line[p..].starts_with(b"VSyncMode") {
                continue;
            }
            p += b"VSyncMode".len();
            while p < line.len() && matches!(line[p], b' ' | b'\t') {
                p += 1;
            }
            if p >= line.len() || line[p] != b'=' {
                continue;
            }
            p += 1;
            while p < line.len() && matches!(line[p], b' ' | b'\t') {
                p += 1;
            }
            if p >= line.len() || line[p] != b'"' {
                continue;
            }
            let val_start = p + 1;
            if let Some(rel_end) = line[val_start..].iter().position(|&b| b == b'"')
                && rel_end > 0
            {
                results.push((ls + val_start, ls + val_start + rel_end));
            }
        }
        results
    }

    pub fn apply(data: &[u8], settings: &[Vec<String>]) -> Result<Vec<u8>, String> {
        if settings.len() != 1 || settings[0].len() != 2 || settings[0][0] != "VSyncMode" {
            return Err("expected a single VSyncMode default for Engine.Device.Switch".into());
        }
        let value = settings[0][1].as_bytes();
        if !MODES.contains(&value) {
            return Err("expected the native 30 or 60 fps VSyncMode".into());
        }

        let devices = find_device_bodies(data);
        if devices.len() != 1 {
            return Err("expected one Engine.Device table in the KT Engine settings".into());
        }
        let (dev_start, dev_end) = devices[0];

        let switches = find_switch_bodies(&data[dev_start..dev_end]);
        if switches.len() != 1 {
            return Err("expected one Switch device table in the KT Engine settings".into());
        }
        let (sw_start, sw_end) = switches[0];
        let base = dev_start + sw_start;

        let modes = find_vsync_values(&data[base..dev_start + sw_end]);
        if modes.len() != 1 {
            return Err("expected one Switch VSyncMode in the KT Engine settings".into());
        }
        let (m_start, m_end) = modes[0];
        if !MODES.contains(&&data[base + m_start..base + m_end]) {
            return Err("unrecognized Switch VSyncMode".into());
        }

        let mut out = Vec::with_capacity(data.len());
        out.extend_from_slice(&data[..base + m_start]);
        out.extend_from_slice(value);
        out.extend_from_slice(&data[base + m_end..]);
        Ok(out)
    }
}

// ============================================================================
// 6. Unreal Engine 3 cooked config archives (`ue3_defaults.py`)
// ============================================================================

pub mod ue3 {
    use std::collections::{BTreeMap, BTreeSet};

    struct Archive<'a> {
        data: &'a [u8],
        offset: usize,
    }

    impl<'a> Archive<'a> {
        fn new(data: &'a [u8]) -> Self {
            Self { data, offset: 0 }
        }

        fn integer(&mut self) -> Result<i32, String> {
            let end = self
                .offset
                .checked_add(4)
                .ok_or_else(|| "truncated UE3 config archive".to_string())?;
            if end > self.data.len() {
                return Err("truncated UE3 config archive".into());
            }
            let val = i32::from_le_bytes(self.data[self.offset..end].try_into().unwrap());
            self.offset = end;
            Ok(val)
        }

        fn count(&mut self) -> Result<usize, String> {
            let c = self.integer()?;
            let max = (self.data.len() - self.offset) / 8;
            if c < 0 || (c as usize) > max {
                return Err("invalid UE3 config entry count".into());
            }
            Ok(c as usize)
        }

        /// Read an FString: signed count including NUL terminator, negative for UTF-16LE.
        fn string(&mut self) -> Result<(String, bool), String> {
            let length = self.integer()?;
            if length == 0 {
                return Ok((String::new(), false));
            }
            let wide = length < 0;
            let width: usize = if wide { 2 } else { 1 };
            let units = length.unsigned_abs() as usize;
            let byte_len = units
                .checked_mul(width)
                .ok_or_else(|| "invalid UE3 config string".to_string())?;
            let end = self
                .offset
                .checked_add(byte_len)
                .ok_or_else(|| "invalid UE3 config string".to_string())?;
            if end > self.data.len() {
                return Err("invalid UE3 config string".into());
            }
            let raw = &self.data[self.offset..end];
            self.offset = end;
            if !raw[byte_len - width..].iter().all(|&b| b == 0) {
                return Err("invalid UE3 config string".into());
            }
            let body = &raw[..byte_len - width];
            if wide {
                let code_units: Vec<u16> = body
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| u16::from_le_bytes([c[0], c[1]]))
                    .collect();
                let s = String::from_utf16_lossy(&code_units);
                Ok((s, true))
            } else {
                // latin-1: byte value maps 1:1 to Unicode scalar value.
                let s: String = body.iter().map(|&b| b as char).collect();
                Ok((s, false))
            }
        }
    }

    fn encode_fstring(value: &str, wide: bool) -> Result<Vec<u8>, String> {
        let mut out = Vec::new();
        if wide {
            let mut units: Vec<u16> = value.encode_utf16().collect();
            units.push(0);
            let len = -(i32::try_from(units.len()).map_err(|_| "UE3 string too long")?);
            out.extend_from_slice(&len.to_le_bytes());
            for u in units {
                out.extend_from_slice(&u.to_le_bytes());
            }
        } else {
            let mut bytes = Vec::with_capacity(value.len() + 1);
            for ch in value.chars() {
                let cp = ch as u32;
                if cp > 0xFF {
                    return Err(format!("non-latin1 character in UE3 string: {value:?}"));
                }
                bytes.push(cp as u8);
            }
            bytes.push(0);
            let len = i32::try_from(bytes.len()).map_err(|_| "UE3 string too long")?;
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&bytes);
        }
        Ok(out)
    }

    /// Glob matching on POSIX paths (supports `*`, `?`, and `**` segment wildcards).
    fn glob_match(pattern: &str, path: &str) -> bool {
        fn seg_match(pat: &[u8], text: &[u8]) -> bool {
            let (mut pi, mut ti) = (0, 0);
            let (mut star_p, mut star_t) = (None, 0);
            while ti < text.len() {
                if pi < pat.len() && (pat[pi] == b'?' || pat[pi] == text[ti]) {
                    pi += 1;
                    ti += 1;
                } else if pi < pat.len() && pat[pi] == b'*' {
                    star_p = Some(pi);
                    pi += 1;
                    star_t = ti;
                } else if let Some(sp) = star_p {
                    pi = sp + 1;
                    star_t += 1;
                    ti = star_t;
                } else {
                    return false;
                }
            }
            while pi < pat.len() && pat[pi] == b'*' {
                pi += 1;
            }
            pi == pat.len()
        }

        fn parts_match(pat: &[&str], path: &[&str]) -> bool {
            if pat.is_empty() {
                return path.is_empty();
            }
            if pat[0] == "**" {
                return parts_match(&pat[1..], path)
                    || (!path.is_empty() && parts_match(pat, &path[1..]));
            }
            if path.is_empty() {
                return false;
            }
            seg_match(pat[0].as_bytes(), path[0].as_bytes()) && parts_match(&pat[1..], &path[1..])
        }

        let pat_parts: Vec<&str> = pattern.split('/').filter(|s| !s.is_empty()).collect();
        let path_parts: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        parts_match(&pat_parts, &path_parts)
    }

    pub fn archive_paths(
        all_paths: &[&str],
        settings: &[Vec<String>],
    ) -> Result<Vec<String>, String> {
        if settings.len() < 2 || settings[0].len() != 1 {
            return Err("expected an archive glob followed by UE3 settings".into());
        }
        let pattern = &settings[0][0];
        let mut paths: Vec<String> = all_paths
            .iter()
            .filter(|p| glob_match(pattern, p))
            .map(|p| (*p).to_string())
            .collect();
        paths.sort();
        if paths.is_empty() {
            return Err(format!("no UE3 config archives match {pattern}"));
        }
        Ok(paths)
    }

    pub fn apply(data: &[u8], settings: &[Vec<String>]) -> Result<Vec<u8>, String> {
        if settings.len() < 2 || settings[0].len() != 1 {
            return Err("expected an archive glob followed by UE3 settings".into());
        }
        let mut wanted: BTreeMap<(String, String, String), (String, String)> = BTreeMap::new();
        for row in &settings[1..] {
            if row.len() != 5 {
                return Err(
                    "expected 5 columns (ini, section, key, old, new) in ue3_defaults.tsv".into(),
                );
            }
            let field = (row[0].clone(), row[1].clone(), row[2].clone());
            if wanted.contains_key(&field) {
                return Err(format!(
                    "duplicate UE3 config rule for {} [{}] {}",
                    field.0, field.1, field.2
                ));
            }
            wanted.insert(field, (row[3].clone(), row[4].clone()));
        }

        let mut archive = Archive::new(data);
        let mut found: BTreeSet<(String, String, String)> = BTreeSet::new();
        let mut edits: Vec<(usize, usize, Vec<u8>)> = Vec::new();

        let ini_count = archive.count()?;
        for _ in 0..ini_count {
            let (ini_raw, _) = archive.string()?;
            let normalized = ini_raw.replace('\\', "/");
            let ini = normalized
                .rsplit('/')
                .next()
                .unwrap_or(&normalized)
                .to_string();
            let sec_count = archive.count()?;
            for _ in 0..sec_count {
                let (section, _) = archive.string()?;
                let key_count = archive.count()?;
                for _ in 0..key_count {
                    let (key, _) = archive.string()?;
                    let start = archive.offset;
                    let (value, wide) = archive.string()?;
                    let field = (ini.clone(), section.clone(), key);
                    let Some((old, new)) = wanted.get(&field) else {
                        continue;
                    };
                    if found.contains(&field) || (&value != old && &value != new) {
                        return Err(format!(
                            "expected one known UE3 config value for {} [{}] {}",
                            field.0, field.1, field.2
                        ));
                    }
                    found.insert(field);
                    if &value != new {
                        let payload = encode_fstring(new, wide)?;
                        edits.push((start, archive.offset, payload));
                    }
                }
            }
        }

        if archive.offset != data.len() {
            return Err("trailing bytes in UE3 config archive".into());
        }
        for field in wanted.keys() {
            if !found.contains(field) {
                return Err(format!(
                    "missing UE3 config setting {} [{}] {}",
                    field.0, field.1, field.2
                ));
            }
        }
        if edits.is_empty() {
            return Ok(data.to_vec());
        }
        let mut out = data.to_vec();
        for (start, end, payload) in edits.into_iter().rev() {
            out.splice(start..end, payload);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::RomfsRead;
    use flate2::Compression;
    use flate2::write::DeflateEncoder;
    use sha2::{Digest, Sha256};
    use std::io::Write;
    use std::sync::Arc;

    struct MemRomfs(Vec<u8>);
    impl RomfsRead for MemRomfs {
        fn read_at(&self, off: u64, buf: &mut [u8]) -> std::io::Result<usize> {
            let off = off as usize;
            if off >= self.0.len() {
                return Ok(0);
            }
            let n = buf.len().min(self.0.len() - off);
            buf[..n].copy_from_slice(&self.0[off..off + n]);
            Ok(n)
        }
    }

    fn mem_file(path: &str, bytes: Vec<u8>) -> RomfsFile {
        RomfsFile {
            path: path.to_string(),
            len: bytes.len() as u64,
            data: Arc::new(MemRomfs(bytes)),
        }
    }

    fn make_zip(entries: &[(&str, &[u8])], deflate: bool) -> Vec<u8> {
        let mut out = Vec::new();
        let mut central = Vec::new();
        for &(name, plain) in entries {
            let name_bytes = name.as_bytes();
            let mut crc = 0xFFFF_FFFFu32;
            for &b in plain {
                crc ^= u32::from(b);
                for _ in 0..8 {
                    let mask = (crc & 1).wrapping_neg();
                    crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
                }
            }
            crc = !crc;
            let (method, comp): (u16, Vec<u8>) = if deflate {
                let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
                enc.write_all(plain).unwrap();
                (8, enc.finish().unwrap())
            } else {
                (0, plain.to_vec())
            };
            let lfh = out.len() as u32;
            out.extend_from_slice(b"PK\x03\x04");
            out.extend_from_slice(&20u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&method.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&crc.to_le_bytes());
            out.extend_from_slice(&(comp.len() as u32).to_le_bytes());
            out.extend_from_slice(&(plain.len() as u32).to_le_bytes());
            out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(name_bytes);
            out.extend_from_slice(&comp);

            central.extend_from_slice(b"PK\x01\x02");
            central.extend_from_slice(&20u16.to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&method.to_le_bytes());
            central.extend_from_slice(&0u32.to_le_bytes());
            central.extend_from_slice(&crc.to_le_bytes());
            central.extend_from_slice(&(comp.len() as u32).to_le_bytes());
            central.extend_from_slice(&(plain.len() as u32).to_le_bytes());
            central.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u32.to_le_bytes());
            central.extend_from_slice(&lfh.to_le_bytes());
            central.extend_from_slice(name_bytes);
        }
        let cd_off = out.len() as u32;
        let cd_len = central.len() as u32;
        let count = entries.len() as u16;
        out.extend_from_slice(&central);
        out.extend_from_slice(b"PK\x05\x06");
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&cd_len.to_le_bytes());
        out.extend_from_slice(&cd_off.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    // ---- 1. Basil -----------------------------------------------------------

    fn make_basil_archive(padding: usize, duplicate: bool, kind: u32) -> (Vec<u8>, String) {
        let name = b"Scene.Performance";
        let mut unit = vec![0u8; 40];
        unit[..8].copy_from_slice(basil::XBIN);
        let unit_len = unit.len() as u32;
        unit[8..12].copy_from_slice(&unit_len.to_le_bytes());
        unit[32..36].copy_from_slice(&[0x0b, 0x01, 0x04, 0x00]);
        unit[36..40].copy_from_slice(&[0x1e, 0x00, 0x00, 0x00]);
        let count = if duplicate { 2 } else { 1 };
        let table = if kind == 0x0002_0007 { 100 } else { 36 };
        let label = table + 8 * count;
        let start = ((label + 4 + name.len() + 4) & !3) + padding;
        let mut data = vec![0u8; start + unit.len()];
        data[..8].copy_from_slice(basil::XBIN);
        let total = data.len() as u32;
        data[8..12].copy_from_slice(&total.to_le_bytes());
        data[16..20].copy_from_slice(&kind.to_le_bytes());
        data[28..32].copy_from_slice(&(count as u32).to_le_bytes());
        data[32..36].copy_from_slice(&(table as u32).to_le_bytes());
        for i in 0..count {
            data[table + 8 * i..table + 8 * i + 4].copy_from_slice(&(label as u32).to_le_bytes());
            data[table + 8 * i + 4..table + 8 * i + 8]
                .copy_from_slice(&(start as u32).to_le_bytes());
        }
        data[label..label + 4].copy_from_slice(&(name.len() as u32).to_le_bytes());
        data[label + 4..label + 4 + name.len()].copy_from_slice(name);
        data[start..].copy_from_slice(&unit);
        let digest: String = Sha256::digest(&unit)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        (data, digest)
    }

    #[test]
    fn basil_patches_relocated_unit_and_is_idempotent() {
        for (kind, padding) in [(0x0006_0007, 0), (0x0002_0007, 128)] {
            let (stock, digest) = make_basil_archive(padding, false, kind);
            let rules = parse_tsv(&format!(
                "basil/Scenes.bin\tScene.Performance\t{digest}\n\
                 0x20\t0b010400\t0b010c00\n\
                 0x24\t1e000000\t3c000000\n"
            ));
            assert_eq!(basil::archive_path(&rules).unwrap(), "basil/Scenes.bin");
            let patched = basil::apply(&stock, &rules).unwrap();
            assert_eq!(
                &patched[patched.len() - 8..],
                &[0x0b, 0x01, 0x0c, 0x00, 0x3c, 0x00, 0x00, 0x00]
            );
            // Already-patched dump passes SHA-256 verification and returns unchanged bytes.
            let again = basil::apply(&patched, &rules).unwrap();
            assert_eq!(again, patched);
        }
    }

    #[test]
    fn basil_rejects_bad_digest_duplicate_and_corrupted_word() {
        let (stock, digest) = make_basil_archive(0, false, 0x0006_0007);
        let (dup, _) = make_basil_archive(0, true, 0x0006_0007);
        let rules = parse_tsv(&format!(
            "basil/Scenes.bin\tScene.Performance\t{digest}\n\
             0x20\t0b010400\t0b010c00\n\
             0x24\t1e000000\t3c000000\n"
        ));
        assert!(basil::apply(&stock[..stock.len() - 1], &rules).is_err());
        assert!(basil::apply(&dup, &rules).is_err());
        let mut wrong_other = stock.clone();
        let n = wrong_other.len();
        wrong_other[n - 12..n - 8].copy_from_slice(b"edit");
        assert!(basil::apply(&wrong_other, &rules).is_err());
        let mut wrong_word = stock.clone();
        wrong_word[n - 4..].copy_from_slice(b"edit");
        assert!(basil::apply(&wrong_word, &rules).is_err());
    }

    // ---- 2. Feral -----------------------------------------------------------

    const FERAL_SPEC: &[u8] = br#"<gameinfo>
      <spec><conditions><!-- Default for all hardware --></conditions><uuid>OriginalDefaultUUID</uuid>
        <regkey path="Software\IO Interactive\Hitman Absolution\Setup">
          <value name="IdleFPS" type="integer">30</value>
          <value name="ResponsiveFPS" type="integer">30</value>
          <value name="FPSTarget" type="integer">30</value>
        </regkey>
      </spec>
      <spec><conditions><OS_version_major><equal>2</equal></OS_version_major></conditions>
        <regkey path="Software\IO Interactive\Hitman Absolution\Setup">
          <value name="IdleFPS" type="integer">30</value>
        </regkey>
      </spec></gameinfo>"#;

    #[test]
    fn feral_updates_only_unconditional_integer_defaults() {
        let rules = parse_tsv(
            "# comment\n\
             Software\\IO Interactive\\Hitman Absolution\\Setup\tIdleFPS\t60\n\
             Software\\IO Interactive\\Hitman Absolution\\Setup\tResponsiveFPS\t60\n",
        );
        let patched = feral::apply(FERAL_SPEC, &rules).unwrap();
        let text = std::str::from_utf8(&patched).unwrap();
        assert!(text.contains(r#"<value name="IdleFPS" type="integer">60</value>"#));
        assert!(text.contains(r#"<value name="ResponsiveFPS" type="integer">60</value>"#));
        assert!(text.contains(r#"<value name="FPSTarget" type="integer">30</value>"#));
        assert!(text.contains("<uuid>OriginalDefaultUUID</uuid>"));
        // Conditional spec stays at 30.
        assert_eq!(
            text.matches(r#"<value name="IdleFPS" type="integer">30</value>"#)
                .count(),
            1
        );
        // Re-applying is a no-op.
        assert_eq!(feral::apply(&patched, &rules).unwrap(), patched);
    }

    #[test]
    fn feral_rejects_duplicate_or_missing_entry() {
        let rules = parse_tsv(
            "Software\\IO Interactive\\Hitman Absolution\\Setup\tIdleFPS\t60\n\
             Software\\IO Interactive\\Hitman Absolution\\Setup\tResponsiveFPS\t60\n",
        );
        let dup = std::str::from_utf8(FERAL_SPEC)
            .unwrap()
            .replace(r#"name="ResponsiveFPS""#, r#"name="IdleFPS""#);
        assert!(feral::apply(dup.as_bytes(), &rules).is_err());
        assert!(feral::apply(b"<other/>", &rules).is_err());
    }

    // ---- 3. GRO -------------------------------------------------------------

    #[test]
    fn gro_uses_latest_archive_and_builds_deflated_overlay() {
        let cfg = b"other = 33;\r\n men_iMaxAllowedFPS\t= 33; -- menu\r\n";
        let base_gro = make_zip(
            &[(
                "Content/Talos/Config/example.cfg",
                b"men_iMaxAllowedFPS = 30;",
            )],
            false,
        );
        let upd_gro = make_zip(
            &[
                ("Content/Talos/Config/example.cfg", cfg),
                ("other", b"unchanged"),
            ],
            true,
        );
        let rules = parse_tsv(
            "Content/Talos/99_defaults.gro\n\
             Content/Talos/Config/example.cfg\tmen_iMaxAllowedFPS\t60\n",
        );
        let (rel, overlay) = gro::build_overlay(
            &[("00_base.gro", &base_gro), ("50_update.gro", &upd_gro)],
            &rules,
        )
        .unwrap();
        assert_eq!(rel, "Content/Talos/99_defaults.gro");
        assert!(!overlay.is_empty());

        // Verify the overlay ZIP itself parses cleanly with updated cfg.
        let rules_check = parse_tsv(
            "Content/Talos/zz_check.gro\n\
             Content/Talos/Config/example.cfg\tmen_iMaxAllowedFPS\t60\n",
        );
        let (_, noop) = gro::build_overlay(&[("99_defaults.gro", &overlay)], &rules_check).unwrap();
        assert!(
            noop.is_empty(),
            "already at 60 should produce empty overlay"
        );
    }

    #[test]
    fn gro_rejects_ambiguous_assignment_and_higher_priority_archive() {
        let cfg = b"men_iMaxAllowedFPS = 33;\n";
        let rules = parse_tsv(
            "Content/Talos/99_defaults.gro\n\
             Content/Talos/Config/example.cfg\tmen_iMaxAllowedFPS\t60\n",
        );
        let dup_cfg = [cfg.as_slice(), cfg.as_slice()].concat();
        let dup_gro = make_zip(&[("Content/Talos/Config/example.cfg", &dup_cfg)], false);
        assert!(gro::build_overlay(&[("00_base.gro", &dup_gro)], &rules).is_err());

        let higher_gro = make_zip(&[("Content/Talos/Config/example.cfg", cfg)], false);
        let err = gro::build_overlay(&[("zz_custom.gro", &higher_gro)], &rules).unwrap_err();
        assert!(err.contains("would load before"), "{err}");
    }

    // ---- 4. INI -------------------------------------------------------------

    #[test]
    fn ini_patches_unique_guarded_values_preserving_comments_and_crlf() {
        let config = b"# RefreshRate_Switch = 30\r\n\
RefreshRate_Switch = 30  # keep this comment\r\n\
PresentationInterval_Switch\t= 2\r\n\
RefreshRate_PC_Low=30\r\n";
        let expected = b"# RefreshRate_Switch = 30\r\n\
RefreshRate_Switch = 60  # keep this comment\r\n\
PresentationInterval_Switch\t= 1\r\n\
RefreshRate_PC_Low=30\r\n";
        let rules = parse_tsv(
            "Config/BGE.ini\n\
             RefreshRate_Switch\t30\t60\n\
             PresentationInterval_Switch\t2\t1\n",
        );
        assert_eq!(ini::config_path(&rules).unwrap(), "Config/BGE.ini");
        let patched = ini::apply(config, &rules).unwrap();
        assert_eq!(patched, expected);
        // Idempotent on already-updated values.
        assert_eq!(ini::apply(&patched, &rules).unwrap(), expected);

        // Duplicate or unknown original value is rejected.
        let mut dup = config.to_vec();
        dup.extend_from_slice(b"PresentationInterval_Switch=2\r\n");
        assert!(ini::apply(&dup, &rules).is_err());
        let bad_val = std::str::from_utf8(config)
            .unwrap()
            .replace("= 2\r\n", "= 3\r\n");
        assert!(ini::apply(bad_val.as_bytes(), &rules).is_err());
    }

    #[test]
    fn ini_root_section_prefix_only_patches_before_first_header() {
        let config = b"FPS = 30\r\n[WINDOWS]\r\nFPS = 30\r\n";
        let expected = b"FPS = 60\r\n[WINDOWS]\r\nFPS = 30\r\n";
        let rules = parse_tsv("resource/common/boot_config.ini\n[] FPS\t30\t60\n");
        let patched = ini::apply(config, &rules).unwrap();
        assert_eq!(patched, expected);
        assert_eq!(ini::apply(&patched, &rules).unwrap(), expected);

        let win_rules = parse_tsv("resource/common/boot_config.ini\n[WINDOWS] FPS\t30\t60\n");
        assert_eq!(
            ini::apply(config, &win_rules).unwrap(),
            b"FPS = 30\r\n[WINDOWS]\r\nFPS = 60\r\n"
        );
    }

    // ---- 5. KT Engine -------------------------------------------------------

    #[test]
    fn kt_patches_only_switch_vsync_in_engine_device() {
        let config_str = r#"Engine.Device =
{
    PS4 = {
        VSyncMode = "E_VSYNCMODE_30FPS",
    },
    Switch =
    {
        Width = 1920,
        VSyncMode = "E_VSYNCMODE_30FPS", -- Switch device setting
    },
}
Engine.Renderer =
{
    Switch = {
        OptimalFrameDuration_ms = 31.0,
    },
}
"#
        .replace('\n', "\r\n");
        let config = config_str.as_bytes();
        let rules = parse_tsv("VSyncMode\tE_VSYNCMODE_60FPS\n");
        let patched = kt::apply(config, &rules).unwrap();
        let text = std::str::from_utf8(&patched).unwrap();
        assert!(text.contains("VSyncMode = \"E_VSYNCMODE_60FPS\", -- Switch"));
        assert!(text.contains("PS4 = {\r\n        VSyncMode = \"E_VSYNCMODE_30FPS\","));

        // Missing or duplicate Switch VSyncMode is rejected.
        let missing = config_str.replace(
            "VSyncMode = \"E_VSYNCMODE_30FPS\", -- Switch device setting",
            "",
        );
        assert!(kt::apply(missing.as_bytes(), &rules).is_err());
    }

    // ---- 6. UE3 -------------------------------------------------------------

    fn make_ue3_archive(rate: &str, wide: bool, duplicate: bool) -> Vec<u8> {
        let push_i32 = |out: &mut Vec<u8>, v: i32| out.extend_from_slice(&v.to_le_bytes());
        let push_str = |out: &mut Vec<u8>, s: &str| {
            if wide {
                let mut u: Vec<u16> = s.encode_utf16().collect();
                u.push(0);
                push_i32(out, -(u.len() as i32));
                for c in u {
                    out.extend_from_slice(&c.to_le_bytes());
                }
            } else {
                let mut b: Vec<u8> = s.bytes().collect();
                b.push(0);
                push_i32(out, b.len() as i32);
                out.extend_from_slice(&b);
            }
        };
        let mut out = Vec::new();
        push_i32(&mut out, 1);
        push_str(&mut out, r"..\BmGame\Config\Switch-BmEngine.ini");
        push_i32(&mut out, 2);
        push_str(&mut out, "Engine.Unrelated");
        push_i32(&mut out, 1);
        push_str(&mut out, "MaxSmoothedFrameRate");
        push_str(&mut out, "30");
        push_str(&mut out, "Engine.GameEngine");
        let n = if duplicate { 2 } else { 1 };
        push_i32(&mut out, n);
        for _ in 0..n {
            push_str(&mut out, "MaxSmoothedFrameRate");
            push_str(&mut out, rate);
        }
        out
    }

    #[test]
    fn ue3_patches_latin1_and_utf16_archives_and_rejects_bad_inputs() {
        let rules = parse_tsv(
            "BmGame/CookedSwitch/Coalesced_*.bin\n\
             Switch-BmEngine.ini\tEngine.GameEngine\tMaxSmoothedFrameRate\t30\t60\n",
        );
        let paths = ue3::archive_paths(
            &[
                "BmGame/CookedSwitch/Coalesced_INT.bin",
                "BmGame/CookedSwitch/Coalesced_DEU.bin",
                "BmGame/CookedSwitch/other.bin",
            ],
            &rules,
        )
        .unwrap();
        assert_eq!(
            paths,
            vec![
                "BmGame/CookedSwitch/Coalesced_DEU.bin",
                "BmGame/CookedSwitch/Coalesced_INT.bin",
            ]
        );

        for wide in [false, true] {
            let stock = make_ue3_archive("30", wide, false);
            let want = make_ue3_archive("60", wide, false);
            let got = ue3::apply(&stock, &rules).unwrap();
            assert_eq!(got, want);
            assert_eq!(ue3::apply(&got, &rules).unwrap(), want);
        }

        // Unknown value, duplicate key, and truncated archive are all rejected.
        assert!(ue3::apply(&make_ue3_archive("28", false, false), &rules).is_err());
        assert!(ue3::apply(&make_ue3_archive("30", false, true), &rules).is_err());
        let trunc = make_ue3_archive("30", false, false);
        assert!(ue3::apply(&trunc[..trunc.len() - 1], &rules).is_err());
    }

    // ---- End-to-end staging -------------------------------------------------

    #[test]
    fn stage_from_files_stages_tsv_and_static_romfs_defaults() {
        let tmp = tempfile_dir("stage");
        let profile = tmp.join("profile");
        let out = tmp.join("overlay");
        fs::create_dir_all(profile.join("romfs_defaults/app_config")).unwrap();
        fs::write(
            profile.join("ini_defaults.tsv"),
            "Config/BGE.ini\nRefreshRate_Switch\t30\t60\n",
        )
        .unwrap();
        fs::write(
            profile.join("romfs_defaults/app_config/boot_config.xml"),
            b"<boot/>",
        )
        .unwrap();

        let romfs = vec![mem_file(
            "Config/BGE.ini",
            b"RefreshRate_Switch = 30\n".to_vec(),
        )];
        let res = stage_from_files(&profile, &romfs, &out).unwrap();
        assert_eq!(res.kind, Some(Kind::Ini));
        assert_eq!(
            res.staged_files,
            vec!["Config/BGE.ini", "app_config/boot_config.xml"]
        );
        assert_eq!(
            fs::read(out.join("Config/BGE.ini")).unwrap(),
            b"RefreshRate_Switch = 60\n"
        );
        assert_eq!(
            fs::read(out.join("app_config/boot_config.xml")).unwrap(),
            b"<boot/>"
        );
        let _ = fs::remove_dir_all(&tmp);
    }

    /// C2-C-2.13: a rebuild stopped after stage 2 leaves the build before it its own files, and a build's files are the ones of its stage 2, none included.
    #[test]
    fn staged_files_belong_to_the_build_that_boots() {
        let tid = "0100582010AE0000";
        let d = crate::testutil::TempDir::new("romfs-defaults-build");
        let docs = d.join("Documents");
        let rules = d.join("app/dm/games").join(tid).join("ini_defaults.tsv");
        crate::testutil::write(&rules, "Config/BGE.ini\nRefreshRate_Switch\t30\t60\n");
        crate::testutil::write(docs.join("profile.tsv"), format!("title_id\t{tid}\n"));
        let mut ctx = Ctx::builder(&docs).bundle(d.join("app")).build();
        ctx.cfg
            .set("profile", docs.join("profile.tsv").to_string_lossy());
        let booted = |ctx: &Ctx| {
            ctx.env.remove("DM_ROMFS_OVERLAY");
            apply_overlay(ctx).then(|| ctx.env.get("DM_ROMFS_OVERLAY").unwrap())
        };
        let new = docs.join("extract").join(OVERLAY);
        let old = docs.join("games").join(tid).join(OVERLAY);
        let path = |p: &Path| Some(p.to_string_lossy().into_owned());
        assert_eq!(booted(&ctx), None);
        // a build of an earlier version: its files are in the game's folder
        crate::testutil::write(old.join("Config/BGE.ini"), "v1");
        assert_eq!(booted(&ctx), path(&old));
        let romfs = [mem_file(
            "Config/BGE.ini",
            b"RefreshRate_Switch = 30\n".to_vec(),
        )];
        stage_for_ctx(&ctx, &romfs);
        assert_eq!(booted(&ctx), path(&new));
        assert_eq!(fs::read(old.join("Config/BGE.ini")).unwrap(), b"v1");
        // the next build stages nothing (its rules went): neither its predecessor's files nor the older ones are its
        fs::remove_file(&rules).unwrap();
        stage_for_ctx(&ctx, &romfs);
        assert_eq!(booted(&ctx), None);
        // a new chain removes them; the build before it, brought back from its slot, reads its own
        crate::profile::invalidate_previous_build(&ctx);
        assert_eq!(booted(&ctx), path(&old));
    }

    /// R9-H12: the 13 upstream profiles with RomFS defaults have no `game.tsv` (a derived profile): their bundled folder is still found.
    #[test]
    fn defaults_dir_does_not_need_a_game_tsv() {
        let tmp = tempfile_dir("lookup");
        let (derived, bundle) = (tmp.join("Documents/profile-derived"), tmp.join("app"));
        let tid = "0100582010AE0000";
        assert_eq!(defaults_dir(&derived, &bundle, tid), None);
        fs::create_dir_all(derived.join(tid)).unwrap();
        fs::write(derived.join(tid).join("game.tsv"), "name\tx\n").unwrap();
        assert_eq!(defaults_dir(&derived, &bundle, tid), None);
        let b = bundle.join("dm/games").join(tid);
        fs::create_dir_all(&b).unwrap();
        fs::write(b.join("ini_defaults.tsv"), "a.ini\n").unwrap();
        assert_eq!(defaults_dir(&derived, &bundle, tid), Some(b.clone()));
        let p5r = bundle.join("dm/games/01005CA01580E000/romfs_defaults/app_config");
        fs::create_dir_all(&p5r).unwrap();
        assert_eq!(
            defaults_dir(&derived, &bundle, "01005CA01580E000"),
            Some(bundle.join("dm/games/01005CA01580E000"))
        );
        assert_eq!(defaults_dir(&derived, &bundle, ""), None);
        let _ = fs::remove_dir_all(&tmp);
    }

    /// R9-M6: malformed TSV rows with 8-byte non-ASCII hex strings or overflowing offsets return Err instead of panicking.
    #[test]
    fn basil_rejects_non_ascii_hex_and_overflow_offset_without_panic() {
        let (stock, digest) = make_basil_archive(0, false, 0x0006_0007);
        // 4 x 'é' = 8 UTF-8 bytes, non-ASCII: slicing at byte boundaries would panic without is_ascii().
        let non_ascii_rules = vec![
            vec![
                "basil/Scenes.bin".into(),
                "Scene.Performance".into(),
                digest.clone(),
            ],
            vec!["0x20".into(), "éééé".into(), "0b010c00".into()],
        ];
        assert!(basil::apply(&stock, &non_ascii_rules).is_err());

        // Offset that would overflow `at + 4` to 0 (usize::MAX - 3 = 0xffff...fffc).
        let overflow_off = format!("{:#x}", usize::MAX - 3);
        let overflow_rules = vec![
            vec![
                "basil/Scenes.bin".into(),
                "Scene.Performance".into(),
                digest,
            ],
            vec![overflow_off, "0b010400".into(), "0b010c00".into()],
        ];
        assert!(basil::apply(&stock, &overflow_rules).is_err());
    }

    /// The Witcher 3 Switch 2 asks for `bin/commandline.txt` and waits for ever without it: a copy that has the options at the root gets them there.
    #[test]
    fn redengine_options_at_the_root_are_staged_under_bin() {
        let tmp = tempfile_dir("redengine");
        let ctx = crate::ctx::Ctx::builder(&tmp).build();
        let out = tmp.join("romfs-defaults");
        let target = out.join("bin/commandline.txt");
        let files = |names: &[&str]| -> Vec<RomfsFile> {
            names
                .iter()
                .map(|n| mem_file(n, format!("-{n}").into_bytes()))
                .collect()
        };
        let layout = [
            "commandline.txt",
            "bin/gameconf.cfg",
            "content/content0/shaderswitch2.cache",
        ];
        stage_for_title(&ctx, "040012F028BC2000", &files(&layout), &out);
        assert_eq!(fs::read(&target).unwrap(), b"-commandline.txt");
        // a file already at the path the game asks for takes precedence, and another layout is left alone
        let mut own = layout.to_vec();
        own.push("bin/commandline.txt");
        stage_for_title(&ctx, "040012F028BC2000", &files(&own), &out);
        assert!(!target.exists());
        for missing in 0..layout.len() {
            let mut some = layout.to_vec();
            some.remove(missing);
            stage_for_title(&ctx, "040012F028BC2000", &files(&some), &out);
            assert!(!target.exists(), "without {}", layout[missing]);
        }
        let _ = fs::remove_dir_all(&tmp);
    }

    fn tempfile_dir(tag: &str) -> PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let p = std::env::temp_dir().join(format!(
            "ibuilder-romfs-defaults-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&p).unwrap();
        p
    }
}
