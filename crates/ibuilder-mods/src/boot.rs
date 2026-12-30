//! The boot's hook: RomFS files and cheats. Read at each boot, so changing them needs no rebuild.

use crate::chain::Log;
use crate::error::{ModsError, Result};
use crate::pyfmt::{self, os_error};
use crate::store::{enabled_mods, files, game_dir, mods_dir, read_state};
use crate::{CHEATS_DIR, STATE_NAME};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// The environment `apply_boot` writes to (`os.environ`, or the dict a test passes).
pub trait Environ {
    fn get(&self, name: &str) -> Option<String>;
    fn set(&mut self, name: &str, value: &str);
}

impl Environ for BTreeMap<String, String> {
    fn get(&self, name: &str) -> Option<String> {
        BTreeMap::get(self, name).cloned()
    }
    fn set(&mut self, name: &str, value: &str) {
        self.insert(name.to_string(), value.to_string());
    }
}

/// One line of a cheat file that is a `[section]` header: `^[ \t]*\[([^\]\r\n]+)\][ \t]*$` (re.M; the text has no `\n` inside a segment).
fn section_line(seg: &str) -> Option<(&str, &str, &str)> {
    let rest = seg.trim_start_matches([' ', '\t']);
    let lead = &seg[..seg.len() - rest.len()];
    let inner = rest.strip_prefix('[')?;
    let close = inner.find(']')?;
    let name = &inner[..close];
    if name.is_empty() || name.contains('\r') {
        return None;
    }
    let trail = &inner[close + 1..];
    if trail.chars().all(|c| c == ' ' || c == '\t') {
        Some((lead, name, trail))
    } else {
        None
    }
}

/// One line of a cheat file that is a `{Master}` header: `^[ \t]*\{([^\}\r\n]+)\}[ \t]*$` (always on, never listed in `cheat_sections`).
fn master_line(seg: &str) -> Option<(&str, &str, &str)> {
    let rest = seg.trim_start_matches([' ', '\t']);
    let lead = &seg[..seg.len() - rest.len()];
    let inner = rest.strip_prefix('{')?;
    let close = inner.find('}')?;
    let name = &inner[..close];
    if pyfmt::strip(name).is_empty() || name.contains('\r') {
        return None;
    }
    let trail = &inner[close + 1..];
    if trail.chars().all(|c| c == ' ' || c == '\t') {
        Some((lead, name, trail))
    } else {
        None
    }
}

fn is_hex_words_line(s: &str) -> bool {
    let trimmed = s.trim();
    !trimmed.is_empty()
        && trimmed
            .split_whitespace()
            .all(|w| w.len() == 8 && w.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Normalizes Atmosphère cheat file text across CRLF/CR/LF newlines, strips UTF-8 BOM, and splits
/// glued headers (`000F423F[60 FPS]`) as well as inline code placed after a header
/// (`[60 FPS] 04000000 00123456 00000001`) onto separate lines so `cheat_sections`,
/// `split_cheat_sections`, and `cheat_anchor::parse_cheat_file` agree with the engine (C2-C-1.16).
pub(crate) fn normalize_cheat_text(text: &str) -> String {
    let unix = pyfmt::universal_newlines(text);
    let unix = unix.strip_prefix('\u{feff}').unwrap_or(&unix);
    let mut out: Vec<String> = Vec::new();
    for line in unix.split('\n') {
        let mut work = line;
        // 1. Glued header after code words: e.g. `04000000 00123456 000F423F[60 FPS]` or `...{Master}`
        if section_line(work).is_none()
            && master_line(work).is_none()
            && let Some(pos) = work.find(['[', '{'])
            && pos > 0
            && is_hex_words_line(&work[..pos])
        {
            let before = work[..pos].trim_end_matches([' ', '\t']);
            let after = &work[pos..];
            if section_line(after).is_some()
                || master_line(after).is_some()
                || split_inline_header(after).is_some()
            {
                out.push(before.to_string());
                work = after;
            }
        }
        // 2. Inline code right after a `[Section]` or `{Master}` header on the same line
        if let Some((hdr, code)) = split_inline_header(work) {
            out.push(hdr.to_string());
            out.push(code.to_string());
        } else {
            out.push(work.to_string());
        }
    }
    out.join("\n")
}

fn split_inline_header(seg: &str) -> Option<(&str, &str)> {
    let rest = seg.trim_start_matches([' ', '\t']);
    let (open, close) = if rest.starts_with('[') {
        ('[', ']')
    } else if rest.starts_with('{') {
        ('{', '}')
    } else {
        return None;
    };
    let lead_len = seg.len() - rest.len();
    let inner = rest.strip_prefix(open)?;
    let close_idx = inner.find(close)?;
    if pyfmt::strip(&inner[..close_idx]).is_empty() {
        return None;
    }
    let after = inner[close_idx + 1..].trim();
    if is_hex_words_line(after) {
        let hdr_end = lead_len + 1 + close_idx + 1;
        Some((&seg[..hdr_end], after))
    } else {
        None
    }
}

/// `cheat_sections`: the names of a cheat file's `[toggle]` sections in file order (a `{Master}` is always on and not listed). A line of `[`...`]` only; the
/// engine reads the same text.
pub fn cheat_sections(text: &str) -> Vec<String> {
    let text = normalize_cheat_text(text);
    text.split('\n')
        .filter_map(section_line)
        .map(|(_, n, _)| pyfmt::strip(n).to_string())
        .filter(|n| !n.is_empty())
        .collect()
}

fn split_cheat_sections(text: &str) -> Vec<String> {
    let text = normalize_cheat_text(text);
    let mut sections: Vec<String> = Vec::new();
    let mut current: Vec<&str> = Vec::new();
    for line in text.split('\n') {
        if section_line(line).is_some() || master_line(line).is_some() {
            if !current.is_empty() {
                sections.push(current.join("\n"));
                current.clear();
            }
            current.push(line);
        } else if !current.is_empty() {
            current.push(line);
        }
    }
    if !current.is_empty() {
        sections.push(current.join("\n"));
    }
    sections
}

/// The module image and where its `.text` ends (a file that is no NSO is taken as text only).
fn load_main_image(bytes: Vec<u8>) -> (Vec<u8>, usize) {
    if bytes.starts_with(b"NSO0")
        && let Ok(m) = ibuilder_nso::load(&bytes, "main")
    {
        let text_end = m.text_end() as usize;
        return (m.image, text_end);
    }
    let text_end = bytes.len();
    (bytes, text_end)
}

fn normalize_bid16(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.chars().count() >= 16 && pyfmt::hex_match(s) {
        Some(s.chars().take(16).collect::<String>().to_ascii_uppercase())
    } else {
        None
    }
}

fn read_current_main_bid(docs: &Path, tid: &str) -> Option<String> {
    let text = fs::read_to_string(game_dir(docs, tid).join(crate::BUILD_IDS_NAME)).ok()?;
    for line in text.lines() {
        let mut parts = line.split('\t');
        let module = parts.next()?.trim();
        let bid = parts.next()?.trim();
        if module == "main" {
            return normalize_bid16(bid);
        }
    }
    None
}

/// The `main` build ids of a collection's other programs (`chain::record_build_ids`): their cheat files are for this game as it is, the engine picking
/// the file by the build id of the program that runs.
fn read_program_main_bids(docs: &Path, tid: &str) -> Vec<String> {
    let text =
        fs::read_to_string(game_dir(docs, tid).join(crate::BUILD_IDS_NAME)).unwrap_or_default();
    text.lines()
        .filter_map(|l| l.split_once('\t'))
        .filter(|(module, _)| module.starts_with("program/") && module.ends_with("/main"))
        .filter_map(|(_, bid)| normalize_bid16(bid))
        .collect()
}

fn nso_bid16_matches(bytes: &[u8], cur_bid: &str) -> bool {
    let Some(bid) = crate::nso::nso_build_id(bytes) else {
        return false;
    };
    normalize_bid16(&pyfmt::hex_upper(bid)).as_deref() == Some(cur_bid)
}

fn find_current_main_image(docs: &Path, tid: &str, cur_bid: &str) -> Option<(Vec<u8>, usize)> {
    let gdir = game_dir(docs, tid);
    let candidates = [
        gdir.join("ExeFS/main"),
        gdir.join("main"),
        docs.join("extract/ExeFS/main"),
        gdir.join(crate::MODS_REF_DIR)
            .join(format!("{cur_bid}.bin")),
    ];
    for p in candidates {
        let Ok(bytes) = fs::read(&p) else {
            continue;
        };
        if !nso_bid16_matches(&bytes, cur_bid) {
            continue;
        }
        return Some(load_main_image(bytes));
    }
    None
}

/// `cheat_file_bid`: the first 16 hex digits (upper case) of a cheat file's name, which is its build id, or `None`.
pub fn cheat_file_bid(name: &str) -> Option<String> {
    normalize_bid16(pyfmt::splitext_stem(pyfmt::basename(name)))
}

fn os(e: std::io::Error, p: &Path) -> ModsError {
    ModsError::Os(os_error(&e, p))
}

/// `write_cheats_folder`: `Documents/games/<id>/cheats-run/`: for each build id the enabled mods have a cheat file for, one `<id>.txt` (their files joined; a
/// section name two mods share gets the mod's name added), `<id>.enabled` (the sections the player turned on, one per line: the engine's own state file) and
/// `<id>.origin.tsv` (name in the joined file, mod, name in the mod's file, for the in-game menu to write a toggle back to `mods.tsv`). Returns the folder, or
/// `None` when there is nothing to run.
pub fn write_cheats_folder(docs: &Path, tid: &str, log: Log) -> Result<Option<PathBuf>> {
    write_cheats_folder_inner(docs, tid, None, log)
}

fn write_cheats_folder_inner(
    docs: &Path,
    tid: &str,
    current_main_bid: Option<&str>,
    log: Log,
) -> Result<Option<PathBuf>> {
    let state = read_state(&game_dir(docs, tid).join(STATE_NAME))?;
    let cur_bid = current_main_bid.and_then(normalize_bid16);
    let mut lazy_cur_img: Option<Option<(Vec<u8>, usize)>> = None;
    let mut by_bid: Vec<(String, Vec<(String, String)>)> = Vec::new();
    let push_part = |by_bid: &mut Vec<(String, Vec<(String, String)>)>,
                     bid: String,
                     m: String,
                     text: String| {
        match by_bid.iter_mut().find(|(b, _)| *b == bid) {
            Some((_, parts)) => parts.push((m, text)),
            None => by_bid.push((bid, vec![(m, text)])),
        }
    };
    // what became of each cheat file (the mods sheet's badges): mod, file, its build id, status, sections kept, sections set aside
    let mut report: Vec<String> = Vec::new();
    let programs = read_program_main_bids(docs, tid);
    for m in enabled_mods(docs, tid)? {
        let base = mods_dir(docs, tid).join(&m).join("cheats");
        let rels = if base.is_dir() { files(&base) } else { vec![] };
        let has_exact_cur_bid = cur_bid.as_deref().is_some_and(|cb| {
            rels.iter()
                .any(|r| cheat_file_bid(r).as_deref() == Some(cb))
        });
        for rel in rels {
            let Some(bid) = cheat_file_bid(&rel) else {
                log(&format!(
                    "mods: {m}/cheats/{rel} is not named by a build id: the engine cannot pick it"
                ));
                continue;
            };
            let path = base.join(&rel);
            let raw = fs::read(&path).map_err(|e| os(e, &path))?;
            let text = normalize_cheat_text(&String::from_utf8_lossy(&raw));
            let of_program = programs.contains(&bid);
            let mut status = match cur_bid.as_deref() {
                None => "unknown-build",
                Some(cb) if cb == bid || of_program => "exact",
                Some(_) if has_exact_cur_bid => "other-build",
                Some(_) => "no-reference",
            };
            let sections = split_cheat_sections(&text);
            let (mut kept, mut set_aside) = (sections.len(), 0usize);
            if status != "exact" {
                kept = 0;
            }
            if let Some(cb) = cur_bid.as_deref()
                && bid != cb
                && !has_exact_cur_bid
                && !of_program
            {
                let per_bid_ref = game_dir(docs, tid)
                    .join(crate::MODS_REF_DIR)
                    .join(format!("{bid}.bin"));
                if let Some((ref_img, ref_end)) = fs::read(&per_bid_ref).ok().map(load_main_image)
                    && let Some((cur_img, cur_end)) = lazy_cur_img
                        .get_or_insert_with(|| find_current_main_image(docs, tid, cb))
                        .as_ref()
                {
                    let mut relocated = 0usize;
                    let mut ambiguous = 0usize;
                    let mut missing = 0usize;
                    let mut emitted_sections = Vec::new();
                    // every other section of a file may count on its {Master} code
                    let mut master_failed = false;
                    let reports = crate::cheat_anchor::relocate_cheat_sections(
                        &sections,
                        &ref_img,
                        cur_img,
                        cb,
                        (ref_end, *cur_end),
                    );
                    for (sec, rep) in sections.iter().zip(reports) {
                        let mut sec_reloc = 0usize;
                        let mut sec_ambig = 0usize;
                        let mut sec_miss = 0usize;
                        for o in &rep.outcomes {
                            match o {
                                crate::cheat_anchor::SiteOutcome::Relocated { .. } => {
                                    sec_reloc += 1
                                }
                                crate::cheat_anchor::SiteOutcome::Ambiguous { .. } => {
                                    sec_ambig += 1
                                }
                                crate::cheat_anchor::SiteOutcome::NotFound { .. } => sec_miss += 1,
                                crate::cheat_anchor::SiteOutcome::SkippedNonAddressForm => {}
                            }
                        }
                        sec_miss += rep.unrelocatable_main;
                        relocated += sec_reloc;
                        ambiguous += sec_ambig;
                        missing += sec_miss;
                        let is_master = sec
                            .split('\n')
                            .next()
                            .is_some_and(|l| master_line(l).is_some());
                        master_failed |= is_master && (sec_ambig > 0 || sec_miss > 0);
                        // Never emit a section with any Ambiguous, NotFound, or unrelocatable
                        // Main-relative opcode into `<cur_bid>.txt` to prevent stale old-build
                        // offsets from corrupting guest memory.
                        // A `{Master}` block with only non-Main opcodes (register/heap setup) or
                        // relocated sites is emitted whenever it has no failed site.
                        if (sec_reloc > 0 || is_master) && sec_ambig == 0 && sec_miss == 0 {
                            emitted_sections
                                .push(rep.relocated_text.trim_end_matches('\n').to_string());
                        } else if sec_ambig > 0
                            || sec_miss > 0
                            || (!is_master && crate::cheat_anchor::section_has_code(sec))
                        {
                            // C2-G-1.17: count every non-emitted section that holds real cheat
                            // code (ignoring header-only / separator sections) as set aside so
                            // the user is informed instead of silently losing cheats.
                            set_aside += 1;
                        }
                    }
                    if master_failed {
                        emitted_sections.clear();
                        set_aside = sections
                            .iter()
                            .filter(|s| crate::cheat_anchor::section_has_code(s))
                            .count();
                    }
                    status = "relocated";
                    kept = emitted_sections.len();
                    if !emitted_sections.is_empty() {
                        push_part(
                            &mut by_bid,
                            cb.to_string(),
                            m.clone(),
                            emitted_sections.join("\n"),
                        );
                    }
                    if relocated > 0 || ambiguous > 0 || missing > 0 {
                        log(&format!(
                            "mods: relocated {relocated} cheat site(s) from {bid} -> {cb} ({ambiguous} ambiguous, {missing} missing)"
                        ));
                    }
                }
            }
            let clean = |x: &str| x.replace(['\t', '\n', '\r'], " ");
            report.push(format!(
                "{}\t{}\t{bid}\t{status}\t{kept}\t{set_aside}",
                clean(&m),
                clean(&rel)
            ));
            push_part(&mut by_bid, bid, m.clone(), text);
        }
    }
    let report_path = game_dir(docs, tid).join(crate::CHEATS_REPORT_NAME);
    if report.is_empty() {
        let _ = fs::remove_file(&report_path);
    } else {
        let _ = fs::write(&report_path, report.join("\n") + "\n");
    }
    let out = game_dir(docs, tid).join(CHEATS_DIR);
    let _ = fs::remove_dir_all(&out);
    if by_bid.is_empty() {
        return Ok(None);
    }
    fs::create_dir(&out).map_err(|e| os(e, &out))?;
    for (bid, parts) in &by_bid {
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        for (_m, text) in parts {
            let mut seen: Vec<String> = cheat_sections(text);
            seen.sort();
            seen.dedup();
            for n in seen {
                *counts.entry(n).or_insert(0) += 1;
            }
        }
        let (mut body, mut on, mut origin) = (Vec::new(), Vec::new(), Vec::new());
        for (m, text) in parts {
            let lines: Vec<String> = text
                .split('\n')
                .map(|seg| match section_line(seg) {
                    Some((lead, name, trail)) => {
                        let n = pyfmt::strip(name);
                        let new = if counts.get(n).copied().unwrap_or(0) > 1 {
                            format!("{n} ({m})")
                        } else {
                            n.to_string()
                        };
                        origin.push(format!("{new}\t{m}\t{n}"));
                        if state
                            .cheat
                            .get(&(m.clone(), n.to_string()))
                            .copied()
                            .unwrap_or(false)
                        {
                            on.push(new.clone());
                        }
                        format!("{lead}[{new}]{trail}")
                    }
                    None => seg.to_string(),
                })
                .collect();
            body.push(lines.join("\n"));
        }
        let w = |ext: &str, text: String| {
            fs::write(out.join(format!("{bid}.{ext}")), text)
                .map_err(|e| os(e, &out.join(format!("{bid}.{ext}"))))
        };
        w("txt", body.join("\n") + "\n")?;
        w("enabled", on.iter().map(|n| format!("{n}\n")).collect())?;
        w(
            "origin.tsv",
            origin.iter().map(|r| format!("{r}\n")).collect(),
        )?;
    }
    Ok(Some(out))
}

/// `romfs_overlays`: the enabled mods' `romfs/` folders, the first one winning a file two mods both have (the engine tries them in order).
pub fn romfs_overlays(docs: &Path, tid: &str) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    for m in enabled_mods(docs, tid)? {
        let d = mods_dir(docs, tid).join(&m).join("romfs");
        if d.is_dir() && !d.to_string_lossy().contains(':') {
            out.push(d); // the engine splits the list on ':'
        }
    }
    Ok(out)
}

/// `aoc_overlays`: the enabled mods' `aoc/<index>/` folders (numeric DLC index `<index>`),
/// grouped per index in mod priority order for `DM_AOC_OVERLAY_<index>` (`hle_fs.c`).
pub fn aoc_overlays(
    docs: &Path,
    tid: &str,
) -> Result<std::collections::BTreeMap<u32, Vec<PathBuf>>> {
    let mut out: std::collections::BTreeMap<u32, Vec<PathBuf>> = std::collections::BTreeMap::new();
    for m in enabled_mods(docs, tid)? {
        let aoc_root = mods_dir(docs, tid).join(&m).join("aoc");
        let Ok(rd) = std::fs::read_dir(&aoc_root) else {
            continue;
        };
        let mut entries: Vec<(u32, PathBuf)> = Vec::new();
        for ent in rd.flatten() {
            let p = ent.path();
            if !p.is_dir() || p.to_string_lossy().contains(':') {
                continue;
            }
            if let Some(name) = ent.file_name().to_str()
                && !name.is_empty()
                && name.bytes().all(|b| b.is_ascii_digit())
                && let Ok(idx) = name.parse::<u32>()
            {
                entries.push((idx, p));
            }
        }
        entries.sort_by_key(|(idx, _)| *idx);
        for (idx, p) in entries {
            out.entry(idx).or_default().push(p);
        }
    }
    Ok(out)
}

/// `apply_boot`: set the engine's switches for the enabled mods before the boot: `DM_ROMFS_OVERLAY`, `DM_AOC_OVERLAY_<n>`, and `DM_CHEATS`. A switch the environment already
/// names wins (a harness, `Documents/env.txt`). Returns `{name: value}` set. An `OSError` is said and the game starts without the rest; anything else the
/// Python lets through ([`ModsError::Unhandled`]) is returned to the caller (the pipeline's `apply_mods` logs it).
pub fn apply_boot(
    docs: &Path,
    tid: &str,
    log: Log,
    env: &mut dyn Environ,
) -> Result<Vec<(String, String)>> {
    let mut out: Vec<(String, String)> = Vec::new();
    if tid.is_empty() {
        return Ok(out);
    }
    let mut run = |out: &mut Vec<(String, String)>| -> Result<()> {
        let dirs = romfs_overlays(docs, tid)?;
        if !dirs.is_empty() && env.get("DM_ROMFS_OVERLAY").is_none() {
            let v = dirs
                .iter()
                .map(|d| d.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join(":");
            env.set("DM_ROMFS_OVERLAY", &v);
            out.push(("DM_ROMFS_OVERLAY".into(), v));
            let n: usize = dirs.iter().map(|d| files(d).len()).sum();
            log(&format!(
                "mods: RomFS overlay: {n} file(s) from {} mod(s) read before the game's own",
                dirs.len()
            ));
        }
        for (idx, aoc_dirs) in aoc_overlays(docs, tid)? {
            let var = format!("DM_AOC_OVERLAY_{idx}");
            if !aoc_dirs.is_empty() && env.get(&var).is_none() {
                let v = aoc_dirs
                    .iter()
                    .map(|d| d.to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join(":");
                env.set(&var, &v);
                out.push((var, v));
                log(&format!(
                    "mods: AOC overlay {idx}: {} mod(s) read before DLC #{idx}",
                    aoc_dirs.len()
                ));
            }
        }
        let cur_bid = read_current_main_bid(docs, tid);
        if let Some(folder) = write_cheats_folder_inner(docs, tid, cur_bid.as_deref(), log)?
            && env.get("DM_CHEATS").is_none()
        {
            let v = folder.to_string_lossy().into_owned();
            env.set("DM_CHEATS", &v);
            out.push(("DM_CHEATS".into(), v.clone()));
            log(&format!(
                "mods: cheats: {v} (the engine picks the file by the game's build id)"
            ));
        }
        Ok(())
    };
    match run(&mut out) {
        Ok(()) => Ok(out),
        Err(ModsError::Os(e)) => {
            log(&format!(
                "mods: not applied at the boot ({e}) -- the game starts without them"
            ));
            Ok(out)
        }
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enc_words(words: &[u32]) -> Vec<u8> {
        words.iter().flat_map(|w| w.to_le_bytes()).collect()
    }

    fn build_test_nso(text: &[u8], bid_hex16: &str) -> Vec<u8> {
        let mut h = vec![0u8; 0x100];
        h[..4].copy_from_slice(b"NSO0");
        // text: fo=0x100, mo=0, sz=text.len()
        h[0x10..0x14].copy_from_slice(&0x100u32.to_le_bytes());
        h[0x14..0x18].copy_from_slice(&0u32.to_le_bytes());
        h[0x18..0x1c].copy_from_slice(&(text.len() as u32).to_le_bytes());
        let end = (text.len() as u32 + 0xfff) & !0xfff;
        let fo_end = 0x100 + text.len() as u32;
        for i in 1..3 {
            h[0x10 + i * 0x10..0x14 + i * 0x10].copy_from_slice(&fo_end.to_le_bytes());
            h[0x14 + i * 0x10..0x18 + i * 0x10].copy_from_slice(&end.to_le_bytes());
        }
        for i in 0..8 {
            h[0x40 + i] = u8::from_str_radix(&bid_hex16[2 * i..2 * i + 2], 16).unwrap();
        }
        h.extend_from_slice(text);
        h
    }

    #[test]
    fn write_cheats_folder_relocates_mismatched_bid_into_cheats_run() {
        let root = std::env::temp_dir().join(format!(
            "ibuilder_mods_boot_reloc_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let tid = "0100000000010000";
        let gdir = game_dir(&root, tid);
        let cheat_dir = mods_dir(&root, tid).join("fps_mod").join("cheats");
        fs::create_dir_all(&cheat_dir).unwrap();
        fs::write(
            gdir.join(STATE_NAME),
            "mod\tfps_mod\t1\ncheat\tfps_mod\t60 FPS\t1\n",
        )
        .unwrap();

        let old_bid = "1111222233334444";
        let cur_bid = "AAAABBBBCCCCDDDD";
        fs::write(
            cheat_dir.join(format!("{old_bid}.txt")),
            "[60 FPS]\n04000000 00000030 52800780\n",
        )
        .unwrap();

        let old_fn = [
            0xD100_43FF,
            0x9000_0088,
            0x5280_0021,
            0x9100_4108,
            0x5280_03C0, // target at +0x10 (0x30)
            0x3400_0040,
            0xA8C1_7BFD,
            0xD65F_03C0,
        ];
        let mut ref_img = vec![0u8; 0x20];
        ref_img.extend_from_slice(&enc_words(&old_fn));

        let new_fn = [
            0xD100_43FF,
            0x9000_1208,
            0x5280_0021,
            0x9108_0108,
            0x5280_03C0, // target at +0x10 (0x50)
            0x3400_0120,
            0xA8C1_7BFD,
            0xD65F_03C0,
        ];
        let mut cur_img = vec![0u8; 0x40];
        cur_img.extend_from_slice(&enc_words(&new_fn));
        cur_img.resize(0x100, 0);

        let ref_dir = gdir.join(crate::MODS_REF_DIR);
        fs::create_dir_all(&ref_dir).unwrap();
        fs::write(ref_dir.join(format!("{old_bid}.bin")), &ref_img).unwrap();
        fs::write(
            ref_dir.join(format!("{cur_bid}.bin")),
            build_test_nso(&cur_img, cur_bid),
        )
        .unwrap();

        let mut logs = Vec::new();
        let out =
            write_cheats_folder_inner(&root, tid, Some(cur_bid), &mut |l| logs.push(l.to_string()))
                .unwrap()
                .expect("cheats-run folder should be created");

        let relocated_txt = fs::read_to_string(out.join(format!("{cur_bid}.txt"))).unwrap();
        assert_eq!(
            relocated_txt.trim_end_matches('\n'),
            "[60 FPS]\n04000000 00000050 52800780"
        );
        let enabled = fs::read_to_string(out.join(format!("{cur_bid}.enabled"))).unwrap();
        assert_eq!(enabled, "60 FPS\n");
        assert!(
            logs.iter().any(|l| l.contains(&format!(
                "mods: relocated 1 cheat site(s) from {old_bid} -> {cur_bid} (0 ambiguous, 0 missing)"
            ))),
            "unexpected logs: {logs:?}"
        );
        // the sheet's report: one file, relocated, one section kept, none set aside
        let report = fs::read_to_string(gdir.join(crate::CHEATS_REPORT_NAME)).unwrap();
        let row: Vec<&str> = report.trim_end().split('\t').collect();
        assert_eq!(
            (row[0], row[2], row[3], row[4], row[5]),
            ("fps_mod", old_bid, "relocated", "1", "0"),
            "{report}"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn partial_section_relocation_skips_incomplete_section_and_emits_resolved_section() {
        let root = std::env::temp_dir().join(format!(
            "ibuilder_mods_boot_partial_sec_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let tid = "0100000000010000";
        let gdir = game_dir(&root, tid);
        let cheat_dir = mods_dir(&root, tid).join("fps_mod").join("cheats");
        fs::create_dir_all(&cheat_dir).unwrap();
        fs::create_dir_all(gdir.join("mods-ref")).unwrap();
        fs::create_dir_all(root.join("extract/ExeFS")).unwrap();
        fs::write(
            gdir.join(STATE_NAME),
            "mod\tfps_mod\t1\ncheat\tfps_mod\tGood Section\t1\ncheat\tfps_mod\tPartial Section\t1\n",
        )
        .unwrap();

        let old_bid = "1111222233334444";
        let cur_bid = "AAAABBBBCCCCDDDD";
        fs::write(
            gdir.join(crate::BUILD_IDS_NAME),
            format!("main\t{cur_bid}\n"),
        )
        .unwrap();

        // Good Section: 1 site at 0x30 (resolved in cur_img at 0x50).
        // Partial Section: 1 site at 0x30 (resolved) + 1 site at 0x90 (not present in cur_img -> NotFound).
        fs::write(
            cheat_dir.join(format!("{old_bid}.txt")),
            "[Good Section]\n04000000 00000030 52800780\n[Partial Section]\n04000000 00000030 52800780\n04000000 00000090 52800780\n",
        )
        .unwrap();

        let old_fn = [
            0xD100_43FF,
            0x9000_0088,
            0x5280_0021,
            0x9100_4108,
            0x5280_03C0, // target at +0x10 (0x30)
            0x3400_0040,
            0xA8C1_7BFD,
            0xD65F_03C0,
        ];
        let mut ref_img = vec![0u8; 0x20];
        ref_img.extend_from_slice(&enc_words(&old_fn));
        // Second distinct function at 0x80..0xA0 for site 0x90 that won't exist in cur_img.
        ref_img.resize(0x80, 0);
        let missing_fn = [
            0xD100_83FF,
            0x9000_0109,
            0x5280_0042,
            0x9100_8129,
            0x5280_07E0, // at 0x90
            0x3400_0080,
            0xA8C2_7BFD,
            0xD65F_03C0,
        ];
        ref_img.extend_from_slice(&enc_words(&missing_fn));
        fs::write(
            gdir.join("mods-ref").join(format!("{old_bid}.bin")),
            &ref_img,
        )
        .unwrap();

        let new_fn = [
            0xD100_43FF,
            0x9000_1208,
            0x5280_0021,
            0x9108_0108,
            0x5280_03C0, // target at +0x10 (0x50)
            0x3400_0120,
            0xA8C1_7BFD,
            0xD65F_03C0,
        ];
        let mut cur_img = vec![0u8; 0x40];
        cur_img.extend_from_slice(&enc_words(&new_fn));
        cur_img.resize(0x100, 0);
        fs::write(
            root.join("extract/ExeFS/main"),
            build_test_nso(&cur_img, cur_bid),
        )
        .unwrap();

        let mut env = BTreeMap::new();
        let mut logs = Vec::new();
        let applied = apply_boot(&root, tid, &mut |l| logs.push(l.to_string()), &mut env).unwrap();
        assert!(applied.iter().any(|(k, _)| k == "DM_CHEATS"));

        let out = gdir.join(CHEATS_DIR);
        let relocated_txt = fs::read_to_string(out.join(format!("{cur_bid}.txt"))).unwrap();
        assert_eq!(
            relocated_txt.trim_end_matches('\n'),
            "[Good Section]\n04000000 00000050 52800780"
        );
        assert!(
            !relocated_txt.contains("Partial Section"),
            "incomplete section must not be emitted: {relocated_txt}"
        );
        assert!(
            !relocated_txt.contains("00000090"),
            "stale offset must not be emitted: {relocated_txt}"
        );
        let enabled = fs::read_to_string(out.join(format!("{cur_bid}.enabled"))).unwrap();
        assert_eq!(enabled, "Good Section\n");
        // one section kept, the incomplete one set aside: the sheet says so
        let report = fs::read_to_string(gdir.join(crate::CHEATS_REPORT_NAME)).unwrap();
        let row: Vec<&str> = report.trim_end().split('\t').collect();
        assert_eq!(
            (row[3], row[4], row[5]),
            ("relocated", "1", "1"),
            "{report}"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn full_64_hex_build_ids_txt_matches_16_hex_cheat_and_relocates_to_16_hex() {
        let root = std::env::temp_dir().join(format!(
            "ibuilder_mods_boot_64hex_bid_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let tid = "0100000000010000";
        let gdir = game_dir(&root, tid);
        let cheat_dir = mods_dir(&root, tid).join("fps_mod").join("cheats");
        fs::create_dir_all(&cheat_dir).unwrap();
        fs::write(
            gdir.join(STATE_NAME),
            "mod\tfps_mod\t1\ncheat\tfps_mod\t60 FPS\t1\n",
        )
        .unwrap();

        // chain.rs writes 64-hex (32-byte) NSO build ids to build_ids.txt.
        let full_bid = "aaaabbbbccccdddd1111222233334444555566667777888899990000abcdef12";
        let short_bid = "AAAABBBBCCCCDDDD";
        fs::write(
            gdir.join(crate::BUILD_IDS_NAME),
            format!("main\t{full_bid}\n"),
        )
        .unwrap();
        assert_eq!(
            read_current_main_bid(&root, tid).as_deref(),
            Some(short_bid)
        );

        // Exact match: 16-hex cheat file matches the 64-hex build_ids.txt entry.
        fs::write(
            cheat_dir.join(format!("{short_bid}.txt")),
            "[60 FPS]\n04000000 00000030 52800780\n",
        )
        .unwrap();
        let mut env = BTreeMap::new();
        let mut logs = Vec::new();
        let applied = apply_boot(&root, tid, &mut |l| logs.push(l.to_string()), &mut env).unwrap();
        assert!(applied.iter().any(|(k, _)| k == "DM_CHEATS"));
        let report = fs::read_to_string(gdir.join(crate::CHEATS_REPORT_NAME)).unwrap();
        let row: Vec<&str> = report.trim_end().split('\t').collect();
        assert_eq!(
            (row[0], row[2], row[3], row[4], row[5]),
            ("fps_mod", short_bid, "exact", "1", "0"),
            "64-hex build_ids.txt must match 16-hex cheat file as exact: {report}"
        );

        // Passing a 64-hex current_main_bid directly also normalizes to 16 hex for relocation output.
        fs::remove_file(cheat_dir.join(format!("{short_bid}.txt"))).unwrap();
        let old_bid = "1111222233334444";
        fs::write(
            cheat_dir.join(format!("{old_bid}.txt")),
            "[60 FPS]\n04000000 00000030 52800780\n",
        )
        .unwrap();
        let old_fn = [
            0xD100_43FF,
            0x9000_0088,
            0x5280_0021,
            0x9100_4108,
            0x5280_03C0,
            0x3400_0040,
            0xA8C1_7BFD,
            0xD65F_03C0,
        ];
        let mut ref_img = vec![0u8; 0x20];
        ref_img.extend_from_slice(&enc_words(&old_fn));
        let new_fn = [
            0xD100_43FF,
            0x9000_1208,
            0x5280_0021,
            0x9108_0108,
            0x5280_03C0,
            0x3400_0120,
            0xA8C1_7BFD,
            0xD65F_03C0,
        ];
        let mut cur_img = vec![0u8; 0x40];
        cur_img.extend_from_slice(&enc_words(&new_fn));
        cur_img.resize(0x100, 0);

        let ref_dir = gdir.join(crate::MODS_REF_DIR);
        fs::create_dir_all(&ref_dir).unwrap();
        fs::write(ref_dir.join(format!("{old_bid}.bin")), &ref_img).unwrap();
        fs::write(
            ref_dir.join(format!("{short_bid}.bin")),
            build_test_nso(&cur_img, short_bid),
        )
        .unwrap();

        let out = write_cheats_folder_inner(&root, tid, Some(full_bid), &mut |_| {})
            .unwrap()
            .expect("cheats-run folder should be created");
        assert!(
            out.join(format!("{short_bid}.txt")).is_file(),
            "relocated cheat file must be named with 16 uppercase hex digits"
        );
        assert!(
            !out.join(format!("{}.txt", full_bid.to_ascii_uppercase()))
                .exists(),
            "must not emit a 64-hex cheat filename"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn relocation_preserves_master_sections_and_isolates_failures() {
        // G-4.2: `{Master}` blocks are section boundaries in `split_cheat_sections`,
        // kept when they have no failed site (even with only non-address opcodes),
        // relocated when they contain Main-relative sites, and never merged with adjacent `[toggle]` sections.
        let text =
            "{Master Code}\n40000000 00000000 00000001\n[60 FPS]\n04000000 00000030 52800780\n";
        let parts = split_cheat_sections(text);
        assert_eq!(
            parts,
            vec![
                "{Master Code}\n40000000 00000000 00000001",
                "[60 FPS]\n04000000 00000030 52800780\n",
            ],
            "leading {{Master}} must not be dropped by split_cheat_sections"
        );
        assert_eq!(
            cheat_sections(text),
            vec!["60 FPS"],
            "cheat_sections must still list only [toggle] sections, never {{Master}}"
        );

        let root = std::env::temp_dir().join(format!(
            "ibuilder_mods_boot_master_reloc_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let tid = "0100000000010000";
        let gdir = game_dir(&root, tid);
        let cheat_dir = mods_dir(&root, tid).join("fps_mod").join("cheats");
        fs::create_dir_all(&cheat_dir).unwrap();
        fs::write(
            gdir.join(STATE_NAME),
            "mod\tfps_mod\t1\ncheat\tfps_mod\t60 FPS\t1\n",
        )
        .unwrap();

        let old_bid = "1111222233334444";
        let cur_bid = "AAAABBBBCCCCDDDD";
        // Case 1: leading non-address {Master Code} + relocatable [60 FPS] + trailing broken [Broken]
        fs::write(
            cheat_dir.join(format!("{old_bid}.txt")),
            concat!(
                "{Master Code}\n",
                "40000000 00000000 00000001\n",
                "{Master Patch}\n",
                "04000000 00000030 52800780\n",
                "[60 FPS]\n",
                "04000000 00000030 52800780\n",
                "[Broken]\n",
                "04000000 00000090 52800780\n",
            ),
        )
        .unwrap();

        let old_fn = [
            0xD100_43FF,
            0x9000_0088,
            0x5280_0021,
            0x9100_4108,
            0x5280_03C0, // target at +0x10 (0x30)
            0x3400_0040,
            0xA8C1_7BFD,
            0xD65F_03C0,
        ];
        let mut ref_img = vec![0u8; 0x20];
        ref_img.extend_from_slice(&enc_words(&old_fn));
        ref_img.resize(0x80, 0);
        let missing_fn = [
            0xD100_83FF,
            0x9000_0109,
            0x5280_0042,
            0x9100_8129,
            0x5280_07E0, // at 0x90 (missing in cur_img)
            0x3400_0080,
            0xA8C2_7BFD,
            0xD65F_03C0,
        ];
        ref_img.extend_from_slice(&enc_words(&missing_fn));

        let new_fn = [
            0xD100_43FF,
            0x9000_1208,
            0x5280_0021,
            0x9108_0108,
            0x5280_03C0, // target at +0x10 (0x50)
            0x3400_0120,
            0xA8C1_7BFD,
            0xD65F_03C0,
        ];
        let mut cur_img = vec![0u8; 0x40];
        cur_img.extend_from_slice(&enc_words(&new_fn));
        cur_img.resize(0x100, 0);

        let ref_dir = gdir.join(crate::MODS_REF_DIR);
        fs::create_dir_all(&ref_dir).unwrap();
        fs::write(ref_dir.join(format!("{old_bid}.bin")), &ref_img).unwrap();
        fs::write(
            ref_dir.join(format!("{cur_bid}.bin")),
            build_test_nso(&cur_img, cur_bid),
        )
        .unwrap();

        let out = write_cheats_folder_inner(&root, tid, Some(cur_bid), &mut |_| {})
            .unwrap()
            .expect("cheats-run folder should be created");

        let relocated_txt = fs::read_to_string(out.join(format!("{cur_bid}.txt"))).unwrap();
        assert_eq!(
            relocated_txt.trim_end_matches('\n'),
            concat!(
                "{Master Code}\n",
                "40000000 00000000 00000001\n",
                "{Master Patch}\n",
                "04000000 00000050 52800780\n",
                "[60 FPS]\n",
                "04000000 00000050 52800780",
            )
        );
        assert!(
            !relocated_txt.contains("[Broken]") && !relocated_txt.contains("00000090"),
            "failed block must be set aside without poisoning [60 FPS]: {relocated_txt}"
        );
        let enabled = fs::read_to_string(out.join(format!("{cur_bid}.enabled"))).unwrap();
        assert_eq!(enabled, "60 FPS\n");
        let origin = fs::read_to_string(out.join(format!("{cur_bid}.origin.tsv"))).unwrap();
        assert_eq!(origin, "60 FPS\tfps_mod\t60 FPS\n");
        let report = fs::read_to_string(gdir.join(crate::CHEATS_REPORT_NAME)).unwrap();
        let row: Vec<&str> = report.trim_end().split('\t').collect();
        assert_eq!(
            (row[3], row[4], row[5]),
            ("relocated", "3", "1"),
            "3 kept (2 master + 1 toggle), 1 broken section set aside: {report}"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn unrelocatable_main_opcodes_set_aside_master_and_toggle_sections() {
        let root = std::env::temp_dir().join(format!(
            "ibuilder_mods_boot_unreloc_main_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let tid = "0100000000010001";
        let gdir = game_dir(&root, tid);
        let cheat_dir = mods_dir(&root, tid).join("ptr_mod").join("cheats");
        fs::create_dir_all(&cheat_dir).unwrap();
        fs::write(
            gdir.join(STATE_NAME),
            "mod\tptr_mod\t1\ncheat\tptr_mod\tMixed Toggle\t1\ncheat\tptr_mod\t60 FPS\t1\n",
        )
        .unwrap();

        let old_bid = "1111222233334444";
        let cur_bid = "AAAABBBBCCCCDDDD";
        fs::write(
            cheat_dir.join(format!("{old_bid}.txt")),
            concat!(
                "[Ptr]\n",
                "580F0000 00000030\n",
                "640F0000 00000000 00000001\n",
                "{Master Heap}\n",
                "581F0000 00000030\n",
                "640F0000 00000000 00000001\n",
                "[Mixed Toggle]\n",
                "04000000 00000030 52800780\n",
                "580F0000 00000030\n",
                "[60 FPS]\n",
                "04000000 00000030 52800780\n",
            ),
        )
        .unwrap();

        let old_fn = [
            0xD100_43FF,
            0x9000_0088,
            0x5280_0021,
            0x9100_4108,
            0x5280_03C0, // target at +0x10 (0x30)
            0x3400_0040,
            0xA8C1_7BFD,
            0xD65F_03C0,
        ];
        let mut ref_img = vec![0u8; 0x20];
        ref_img.extend_from_slice(&enc_words(&old_fn));
        ref_img.resize(0x80, 0);

        let new_fn = [
            0xD100_43FF,
            0x9000_1208,
            0x5280_0021,
            0x9108_0108,
            0x5280_03C0, // target at +0x10 (0x50)
            0x3400_0120,
            0xA8C1_7BFD,
            0xD65F_03C0,
        ];
        let mut cur_img = vec![0u8; 0x40];
        cur_img.extend_from_slice(&enc_words(&new_fn));
        cur_img.resize(0x100, 0);

        let ref_dir = gdir.join(crate::MODS_REF_DIR);
        fs::create_dir_all(&ref_dir).unwrap();
        fs::write(ref_dir.join(format!("{old_bid}.bin")), &ref_img).unwrap();
        fs::write(
            ref_dir.join(format!("{cur_bid}.bin")),
            build_test_nso(&cur_img, cur_bid),
        )
        .unwrap();

        let mut logs = Vec::new();
        let out = write_cheats_folder_inner(&root, tid, Some(cur_bid), &mut |line| {
            logs.push(line.to_string())
        })
        .unwrap()
        .expect("cheats-run folder should be created");

        let relocated_txt = fs::read_to_string(out.join(format!("{cur_bid}.txt"))).unwrap();
        assert_eq!(
            relocated_txt.trim_end_matches('\n'),
            concat!(
                "{Master Heap}\n",
                "581F0000 00000030\n",
                "640F0000 00000000 00000001\n",
                "[60 FPS]\n",
                "04000000 00000050 52800780",
            )
        );
        assert!(
            !relocated_txt.contains("580F0000")
                && !relocated_txt.contains("[Ptr]")
                && !relocated_txt.contains("Mixed Toggle"),
            "sections with unrelocatable Main opcodes must not be emitted: {relocated_txt}"
        );
        let report = fs::read_to_string(gdir.join(crate::CHEATS_REPORT_NAME)).unwrap();
        let row: Vec<&str> = report.trim_end().split('\t').collect();
        assert_eq!(
            (row[3], row[4], row[5]),
            ("relocated", "2", "2"),
            "2 kept (Master Heap + 60 FPS), 2 set aside (Ptr + Mixed Toggle): {report}"
        );
        assert!(
            logs.iter().any(|l| l.contains("2 missing")),
            "relocation log must count unrelocatable Main sites as missing: {logs:?}"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn find_current_main_image_prefers_gdir_and_verifies_build_id() {
        let root = std::env::temp_dir().join(format!(
            "ibuilder_mods_boot_find_main_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let tid = "0100000000010002";
        let gdir = game_dir(&root, tid);
        fs::create_dir_all(root.join("extract/ExeFS")).unwrap();
        fs::create_dir_all(gdir.join("ExeFS")).unwrap();

        let cur_bid = "AAAABBBBCCCCDDDD";
        let other_bid = "DEADBEEFCAFEBABE";
        let wrong_img = vec![0xAAu8; 0x40];
        let global_img = vec![0xBBu8; 0x40];
        let gdir_img = vec![0xCCu8; 0x40];

        // Global extract/ExeFS/main has another game's build ID -> must be rejected.
        fs::write(
            root.join("extract/ExeFS/main"),
            build_test_nso(&wrong_img, other_bid),
        )
        .unwrap();
        assert!(find_current_main_image(&root, tid, cur_bid).is_none());

        // Global extract/ExeFS/main with matching build ID is accepted when gdir has none.
        fs::write(
            root.join("extract/ExeFS/main"),
            build_test_nso(&global_img, cur_bid),
        )
        .unwrap();
        let img = find_current_main_image(&root, tid, cur_bid).unwrap();
        assert_eq!(&img.0[..0x40], &global_img[..]);

        // gdir/ExeFS/main with matching build ID wins over global extract/ExeFS/main.
        fs::write(gdir.join("ExeFS/main"), build_test_nso(&gdir_img, cur_bid)).unwrap();
        let img = find_current_main_image(&root, tid, cur_bid).unwrap();
        assert_eq!(&img.0[..0x40], &gdir_img[..]);

        // gdir/ExeFS/main with mismatched build ID is skipped and falls back to matching global.
        fs::write(
            gdir.join("ExeFS/main"),
            build_test_nso(&wrong_img, other_bid),
        )
        .unwrap();
        let img = find_current_main_image(&root, tid, cur_bid).unwrap();
        assert_eq!(&img.0[..0x40], &global_img[..]);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn cheat_bom_is_stripped_in_sections_and_boot() {
        let bom_cheat = "\u{feff}[60 FPS]\n04000000 00000030 52800780\n";
        assert_eq!(cheat_sections(bom_cheat), vec!["60 FPS"]);
        assert_eq!(split_cheat_sections(bom_cheat).len(), 1);

        let root = std::env::temp_dir().join(format!(
            "ibuilder_mods_boot_bom_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let tid = "0100000000010003";
        let gdir = game_dir(&root, tid);
        let cheat_dir = mods_dir(&root, tid).join("bom_mod").join("cheats");
        fs::create_dir_all(&cheat_dir).unwrap();
        fs::write(
            gdir.join(STATE_NAME),
            "mod\tbom_mod\t1\ncheat\tbom_mod\t60 FPS\t1\n",
        )
        .unwrap();
        let bid = "AAAABBBBCCCCDDDD";
        fs::write(cheat_dir.join(format!("{bid}.txt")), bom_cheat).unwrap();

        let out = write_cheats_folder(&root, tid, &mut |_| {})
            .unwrap()
            .expect("cheats-run folder");
        let txt = fs::read_to_string(out.join(format!("{bid}.txt"))).unwrap();
        assert!(!txt.starts_with('\u{feff}'));
        assert_eq!(
            fs::read_to_string(out.join(format!("{bid}.enabled"))).unwrap(),
            "60 FPS\n"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn find_current_main_image_falls_back_to_mods_ref_after_extract_deleted() {
        let root = std::env::temp_dir().join(format!(
            "ibuilder_mods_boot_mods_ref_fallback_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let tid = "0100000000010004";
        let gdir = game_dir(&root, tid);
        let ref_dir = gdir.join(crate::MODS_REF_DIR);
        fs::create_dir_all(&ref_dir).unwrap();

        let cur_bid = "AAAABBBBCCCCDDDD";
        let other_bid = "DEADBEEFCAFEBABE";
        let ref_img = vec![0xDDu8; 0x40];

        // Mismatched build ID stored under cur_bid.bin must be rejected.
        fs::write(
            ref_dir.join(format!("{cur_bid}.bin")),
            build_test_nso(&ref_img, other_bid),
        )
        .unwrap();
        assert!(find_current_main_image(&root, tid, cur_bid).is_none());

        // Valid NSO0 in mods-ref/<cur_bid>.bin is found even when extract/ExeFS is absent.
        fs::write(
            ref_dir.join(format!("{cur_bid}.bin")),
            build_test_nso(&ref_img, cur_bid),
        )
        .unwrap();
        let img = find_current_main_image(&root, tid, cur_bid).unwrap();
        assert_eq!(&img.0[..0x40], &ref_img[..]);

        let _ = fs::remove_dir_all(&root);
    }

    /// Build an LZ4-compressed `NSO0` whose `text` segment is `prefix` followed by zeros up to `total_len` (must be >= prefix.len() + 25).
    fn build_lz4_test_nso(prefix: &[u8], total_len: usize, bid_hex16: &str) -> Vec<u8> {
        let lit_len = prefix.len() + 1; // prefix + one 0 byte to repeat
        let tail_lits = 5usize;
        let match_len = total_len - lit_len - tail_lits;
        assert!(match_len >= 19 && lit_len >= 15);
        let mut comp = Vec::new();
        comp.push(0xFF); // lit_len >= 15, match_len - 4 >= 15
        let mut rem = lit_len - 15;
        while rem >= 255 {
            comp.push(255);
            rem -= 255;
        }
        comp.push(rem as u8);
        comp.extend_from_slice(prefix);
        comp.push(0);
        comp.extend_from_slice(&1u16.to_le_bytes()); // offset 1 (repeat the trailing 0)
        let mut mrem = match_len - 19;
        while mrem >= 255 {
            comp.push(255);
            mrem -= 255;
        }
        comp.push(mrem as u8);
        comp.push((tail_lits as u8) << 4);
        comp.extend_from_slice(&vec![0u8; tail_lits]);
        assert!(comp.len() < total_len);

        let mut h = vec![0u8; 0x100];
        h[..4].copy_from_slice(b"NSO0");
        h[0x0C..0x10].copy_from_slice(&1u32.to_le_bytes()); // text LZ4-compressed
        h[0x10..0x14].copy_from_slice(&0x100u32.to_le_bytes());
        h[0x14..0x18].copy_from_slice(&0u32.to_le_bytes());
        h[0x18..0x1C].copy_from_slice(&(total_len as u32).to_le_bytes());
        h[0x60..0x64].copy_from_slice(&(comp.len() as u32).to_le_bytes());
        let end = (total_len as u32 + 0xFFF) & !0xFFF;
        let fo_end = 0x100 + comp.len() as u32;
        for i in 1..3 {
            h[0x10 + i * 0x10..0x14 + i * 0x10].copy_from_slice(&fo_end.to_le_bytes());
            h[0x14 + i * 0x10..0x18 + i * 0x10].copy_from_slice(&end.to_le_bytes());
        }
        for i in 0..8 {
            h[0x40 + i] = u8::from_str_radix(&bid_hex16[2 * i..2 * i + 2], 16).unwrap();
        }
        h.extend_from_slice(&comp);
        h
    }

    #[test]
    fn end_to_end_relocation_across_update_after_extract_exefs_deleted() {
        let root = std::env::temp_dir().join(format!(
            "ibuilder_mods_boot_e2e_update_reloc_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let tid = "0100000000010005";
        let gdir = game_dir(&root, tid);
        let exe = root.join("extract/ExeFS");
        let cheat_dir = mods_dir(&root, tid).join("fps_mod").join("cheats");
        fs::create_dir_all(&exe).unwrap();
        fs::create_dir_all(&cheat_dir).unwrap();

        let old_bid = "1111222233334444";
        let cur_bid = "AAAABBBBCCCCDDDD";

        // Build 1 (v1.0): record_build_ids saves build_ids.txt and raw compressed NSO0 mods-ref/<old_bid>.bin, then drop_exefs removes extract/ExeFS.
        let old_fn = [
            0xD100_43FF,
            0x9000_0088,
            0x5280_0021,
            0x9100_4108,
            0x5280_03C0, // target at +0x10 (0x30)
            0x3400_0040,
            0xA8C1_7BFD,
            0xD65F_03C0,
        ];
        let mut v1_prefix = vec![0u8; 0x20];
        v1_prefix.extend_from_slice(&enc_words(&old_fn));
        let v1_nso = build_lz4_test_nso(&v1_prefix, 0x100, old_bid);
        fs::write(exe.join("main"), &v1_nso).unwrap();
        crate::chain::record_build_ids(&exe, &gdir.join(crate::BUILD_IDS_NAME), &mut |_| {})
            .unwrap();
        fs::remove_dir_all(&exe).unwrap();

        // Install v1.0 cheat and enable it.
        fs::write(
            cheat_dir.join(format!("{old_bid}.txt")),
            "[60 FPS]\n04000000 00000030 52800780\n",
        )
        .unwrap();
        fs::write(
            gdir.join(STATE_NAME),
            "mod\tfps_mod\t1\ncheat\tfps_mod\t60 FPS\t1\n",
        )
        .unwrap();

        // Build 2 (v1.1 update): record_build_ids updates build_ids.txt and saves raw compressed NSO0 mods-ref/<cur_bid>.bin, then drop_exefs removes extract/ExeFS.
        let new_fn = [
            0xD100_43FF,
            0x9000_1208,
            0x5280_0021,
            0x9108_0108,
            0x5280_03C0, // target at +0x10 (0x50)
            0x3400_0120,
            0xA8C1_7BFD,
            0xD65F_03C0,
        ];
        let mut v2_prefix = vec![0u8; 0x40];
        v2_prefix.extend_from_slice(&enc_words(&new_fn));
        let v2_nso = build_lz4_test_nso(&v2_prefix, 0x100, cur_bid);
        fs::create_dir_all(&exe).unwrap();
        fs::write(exe.join("main"), &v2_nso).unwrap();
        crate::chain::record_build_ids(&exe, &gdir.join(crate::BUILD_IDS_NAME), &mut |_| {})
            .unwrap();
        fs::remove_dir_all(&exe).unwrap();
        assert!(!exe.exists(), "extract/ExeFS must be gone at boot");

        // At boot (no extract/ExeFS on disk): apply_boot decompresses both compressed NSO0 refs from mods-ref/ and relocates v1.0 cheat -> v1.1.
        let mut env = BTreeMap::new();
        let mut logs = Vec::new();
        let applied = apply_boot(&root, tid, &mut |l| logs.push(l.to_string()), &mut env).unwrap();
        assert!(applied.iter().any(|(k, _)| k == "DM_CHEATS"));

        let out = gdir.join(CHEATS_DIR);
        let relocated_txt = fs::read_to_string(out.join(format!("{cur_bid}.txt"))).unwrap();
        assert_eq!(
            relocated_txt.trim_end_matches('\n'),
            "[60 FPS]\n04000000 00000050 52800780"
        );
        let enabled = fs::read_to_string(out.join(format!("{cur_bid}.enabled"))).unwrap();
        assert_eq!(enabled, "60 FPS\n");
        let report = fs::read_to_string(gdir.join(crate::CHEATS_REPORT_NAME)).unwrap();
        let row: Vec<&str> = report.trim_end().split('\t').collect();
        assert_eq!(
            (row[0], row[2], row[3], row[4], row[5]),
            ("fps_mod", old_bid, "relocated", "1", "0"),
            "{report}"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn crlf_glued_and_inline_cheats_are_parsed_for_display_and_relocation() {
        let crlf = "[60 FPS]\r\n04000000 00000030 52800780\r\n[Infinite HP] 04000000 00000040 52800020\r\n000F423F[Glued]\r\n04000000 00000050 52800040\r\n";
        let secs = cheat_sections(crlf);
        assert_eq!(secs, vec!["60 FPS", "Infinite HP", "Glued"]);
    }
}
