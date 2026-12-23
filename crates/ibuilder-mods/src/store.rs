//! The store and the player's state: `mods.tsv`, the list of mods, the files of a folder, the exefs signature.

use crate::boot::cheat_file_bid;
use crate::error::{ModsError, Result};
use crate::patch::parse_pchtxt;
use crate::pyfmt::{self, os_error};
use crate::{BUILD_IDS_NAME, MODS_REF_DIR, STATE_NAME};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

pub fn game_dir(docs: &Path, tid: &str) -> PathBuf {
    docs.join("games").join(tid)
}

pub fn mods_dir(docs: &Path, tid: &str) -> PathBuf {
    game_dir(docs, tid).join("mods")
}

/// `mods.tsv` as `{'mod': {name: on}, 'patch': {(mod, name): on}, 'cheat': {(mod, name): on}}`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModState {
    pub mods: BTreeMap<String, bool>,
    pub patch: BTreeMap<(String, String), bool>,
    pub cheat: BTreeMap<(String, String), bool>,
}

/// `read_state(path)`. A missing or unreadable file is an empty state: no mod is on until the player turns it on. A file that is not UTF-8 is a
/// `UnicodeDecodeError` in Python (not an `OSError`), which propagates: [`ModsError::Unhandled`].
pub fn read_state(path: &Path) -> Result<ModState> {
    let mut state = ModState::default();
    let Ok(bytes) = fs::read(path) else {
        return Ok(state);
    };
    let text = match std::str::from_utf8(&bytes) {
        Ok(t) => t,
        Err(e) => {
            return Err(ModsError::unhandled(
                "UnicodeDecodeError",
                pyfmt::utf8_error_text(&bytes, &e),
            ));
        }
    };
    let text = pyfmt::universal_newlines(text);
    for line in pyfmt::splitlines(&text) {
        let cols: Vec<&str> = line.split('\t').collect();
        let on = |c: &str| pyfmt::strip(c) == "1";
        if cols[0] == "mod" && cols.len() >= 3 {
            state.mods.insert(cols[1].to_string(), on(cols[2]));
        } else if (cols[0] == "patch" || cols[0] == "cheat") && cols.len() >= 4 {
            let key = (cols[1].to_string(), cols[2].to_string());
            if cols[0] == "patch" {
                state.patch.insert(key, on(cols[3]))
            } else {
                state.cheat.insert(key, on(cols[3]))
            };
        }
    }
    Ok(state)
}

pub fn state_path(docs: &Path, tid: &str) -> PathBuf {
    game_dir(docs, tid).join(STATE_NAME)
}

/// `list_mods`: the names of the stored mods, sorted (the order is the priority: the first one wins a file two mods both have).
pub fn list_mods(docs: &Path, tid: &str) -> Vec<String> {
    let d = mods_dir(docs, tid);
    let Ok(rd) = fs::read_dir(&d) else {
        return vec![];
    };
    let mut out: Vec<String> = rd
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| !n.starts_with('.') && d.join(n).is_dir())
        .collect();
    out.sort();
    out
}

pub fn enabled_mods(docs: &Path, tid: &str) -> Result<Vec<String>> {
    let state = read_state(&state_path(docs, tid))?;
    Ok(list_mods(docs, tid)
        .into_iter()
        .filter(|m| state.mods.get(m).copied().unwrap_or(false))
        .collect())
}

/// `_files(base)`: every file under `base` as sorted paths relative to it with forward slashes, hidden files (a name that starts with a dot) left out.
/// `os.walk` semantics: a symbolic link to a folder is neither listed nor entered; an unreadable folder is skipped; a folder's name does not have to be
/// visible (a file inside a hidden folder is listed).
pub fn files(base: &Path) -> Vec<String> {
    fn walk(dir: &Path, rel: &str, out: &mut Vec<String>) {
        let Ok(rd) = fs::read_dir(dir) else { return };
        let mut subdirs = Vec::new();
        for e in rd.filter_map(|e| e.ok()) {
            let Ok(name) = e.file_name().into_string() else {
                continue;
            };
            let path = e.path();
            // DirEntry.is_dir() follows symlinks; an error counts as "not a directory"
            if path.is_dir() {
                subdirs.push((name, path));
            } else if !name.starts_with('.') {
                out.push(if rel.is_empty() {
                    name
                } else {
                    format!("{rel}/{name}")
                });
            }
        }
        for (name, path) in subdirs {
            if fs::symlink_metadata(&path)
                .map(|m| m.file_type().is_symlink())
                .unwrap_or(false)
            {
                continue; // followlinks=False
            }
            walk(
                &path,
                &if rel.is_empty() {
                    name
                } else {
                    format!("{rel}/{name}")
                },
                out,
            );
        }
    }
    let mut out = Vec::new();
    walk(base, "", &mut out);
    out.sort();
    out
}

/// `_sha(path)`
pub fn sha(path: &Path) -> Result<String> {
    let mut f = fs::File::open(path).map_err(|e| ModsError::Os(os_error(&e, path)))?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f
            .read(&mut buf)
            .map_err(|e| ModsError::Os(os_error(&e, path)))?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

const MAX_PCHTXT_BYTES: u64 = 16 << 20;
const MAX_CHEAT_BYTES: u64 = 4 << 20;

/// Returns `name -> Some(default_on)` when every parsed `.pchtxt` block of `mod_name` with that name agrees on its `@enabled`/`@disabled` default,
/// or `None` when two blocks share a name with conflicting defaults.
pub(crate) fn pchtxt_defaults(
    docs: &Path,
    tid: &str,
    mod_name: &str,
) -> BTreeMap<String, Option<bool>> {
    let base = mods_dir(docs, tid).join(mod_name).join("exefs");
    let mut defaults: BTreeMap<String, Option<bool>> = BTreeMap::new();
    if !base.is_dir() {
        return defaults;
    }
    for rel in files(&base) {
        if !rel.to_lowercase().ends_with(".pchtxt") {
            continue;
        }
        let path = base.join(&rel);
        if !fs::metadata(&path).is_ok_and(|md| md.len() <= MAX_PCHTXT_BYTES) {
            continue;
        }
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        let Ok(patches) = parse_pchtxt(&String::from_utf8_lossy(&bytes), mod_name, &rel) else {
            continue;
        };
        for p in patches {
            defaults
                .entry(p.name)
                .and_modify(|slot| {
                    if *slot != Some(p.on) {
                        *slot = None;
                    }
                })
                .or_insert(Some(p.on));
        }
    }
    defaults
}

/// Normalizes a stored `mods.applied` text for comparison with [`exefs_signature`]: strips legacy `patch\t<mod>\t<name>\t<0|1>` lines written by older
/// app versions whose choice equals the `.pchtxt` file's own unambiguous default, avoiding a spurious one-time rebuild prompt after updating the app.
pub(crate) fn normalize_applied_signature(docs: &Path, tid: &str, applied: &str) -> String {
    let mut cache: BTreeMap<String, BTreeMap<String, Option<bool>>> = BTreeMap::new();
    let mut kept: Vec<&str> = Vec::new();
    for line in applied.lines() {
        let mut cols = line.split('\t');
        if cols.next() == Some("patch")
            && let (Some(m), Some(name), Some(val), None) =
                (cols.next(), cols.next(), cols.next(), cols.next())
            && let Some(on) = match val {
                "0" => Some(false),
                "1" => Some(true),
                _ => None,
            }
        {
            let defaults = cache
                .entry(m.to_string())
                .or_insert_with(|| pchtxt_defaults(docs, tid, m));
            if defaults.get(name).copied().flatten() == Some(on) {
                continue;
            }
        }
        kept.push(line);
    }
    kept.join("\n")
}

fn read_main_bid16(docs: &Path, tid: &str) -> Option<String> {
    let text = fs::read_to_string(game_dir(docs, tid).join(BUILD_IDS_NAME)).ok()?;
    for line in text.lines() {
        let mut parts = line.split('\t');
        let module = parts.next()?.trim();
        let bid = parts.next()?.trim();
        if module == "main" && bid.chars().count() >= 16 && pyfmt::hex_match(bid) {
            return Some(
                bid.chars()
                    .take(16)
                    .collect::<String>()
                    .to_ascii_uppercase(),
            );
        }
    }
    None
}

/// True if an Atmosphère cheat `.txt` file contains at least one static `Main`-relative write (Type 0, `mem_type == 0 || mem_type >= 5`, width 1/2/4/8)
/// that stage 2's offline cheat baker (`cheat_bake`) may bake into `main`. Pure heap/alias/pointer-chain cheats run live in the VM and need no rebuild.
fn cheat_text_has_code_writes(text: &str) -> bool {
    fn step_opcode(words: &[u32], idx: usize) -> Option<(usize, bool)> {
        let n = words.len().saturating_sub(idx);
        if n == 0 {
            return None;
        }
        let w = words[idx];
        let mut op = w >> 28;
        if op >= 0xC {
            op = (op << 4) | ((w >> 24) & 0xF);
        }
        if op >= 0xF0 {
            op = (op << 4) | ((w >> 20) & 0xF);
        }
        match op {
            0 => {
                let t = (w >> 24) & 0xF;
                if !matches!(t, 1 | 2 | 4 | 8) {
                    return None;
                }
                let len = if t == 8 { 4 } else { 3 };
                if n < len {
                    return None;
                }
                let m = (w >> 20) & 0xF;
                Some((len, m == 0 || m >= 5))
            }
            1 => {
                let t = (w >> 24) & 0xF;
                if !matches!(t, 1 | 2 | 4 | 8) {
                    return None;
                }
                let len = if t == 8 { 4 } else { 3 };
                (n >= len).then_some((len, false))
            }
            2 | 8 => Some((1, false)),
            3 => {
                let len = if ((w >> 24) & 0xF) == 0 { 2 } else { 1 };
                (n >= len).then_some((len, false))
            }
            4 => (n >= 3).then_some((3, false)),
            5 => (n >= 2).then_some((2, false)),
            6 => (n >= 3).then_some((3, false)),
            7 => (n >= 2).then_some((2, false)),
            9 => {
                let t = (w >> 24) & 0xF;
                let has_imm = ((w >> 8) & 0xF) != 0; // 9TCRSIs0: I, not the register R
                let len = if !has_imm {
                    1
                } else if t == 8 {
                    3
                } else {
                    2
                };
                (n >= len).then_some((len, false))
            }
            0xA => {
                let o = (w >> 8) & 0xF;
                let len = if matches!(o, 2 | 4 | 5) { 2 } else { 1 };
                (n >= len).then_some((len, false))
            }
            0xC0 => {
                let t = (w >> 20) & 0xF;
                let o = (w >> 8) & 0xF;
                let len = match o {
                    0 | 2 => 2,
                    4 => {
                        if t == 8 {
                            3
                        } else {
                            2
                        }
                    }
                    _ => 1,
                };
                (n >= len).then_some((len, false))
            }
            0xC1..=0xC3 => Some((1, false)),
            0xC4 => (n >= 3).then_some((3, false)),
            _ => None,
        }
    }

    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    // Match `cheat_bake::split_glued_headers`: some community cheat files omit the newline between an 8-hex-digit word and the next `[Title]` / `{Master}` header.
    let bytes = text.as_bytes();
    let mut normalized = String::with_capacity(text.len());
    for (i, ch) in text.char_indices() {
        if (ch == '[' || ch == '{') && i >= 8 {
            let prev8 = &bytes[i - 8..i];
            if prev8.iter().all(|b| b.is_ascii_hexdigit())
                && (i == 8 || matches!(bytes[i - 9], b' ' | b'\t' | b'\n' | b'\r'))
            {
                normalized.push('\n');
            }
        }
        normalized.push(ch);
    }
    let mut in_entry = false;
    let mut words: Vec<u32> = Vec::new();
    let check_words = |words: &[u32]| -> bool {
        let mut idx = 0;
        while idx < words.len() {
            match step_opcode(words, idx) {
                Some((_, true)) => return true,
                Some((len, false)) => idx += len,
                None => break,
            }
        }
        false
    };
    for raw_line in normalized.split('\n') {
        let p = raw_line.trim_start_matches([' ', '\t']);
        if p.starts_with('[') || p.starts_with('{') {
            let end_ch = if p.starts_with('[') { ']' } else { '}' };
            if let Some(rel_q) = p[1..].find(end_ch) {
                if check_words(&words) {
                    return true;
                }
                words.clear();
                in_entry = rel_q > 0;
                let rest = p[rel_q + 2..].trim();
                if in_entry && !rest.is_empty() {
                    for tok in rest.split_whitespace() {
                        if tok.len() % 8 == 0 && tok.bytes().all(|b| b.is_ascii_hexdigit()) {
                            for k in (0..tok.len()).step_by(8) {
                                if let Ok(v) = u32::from_str_radix(&tok[k..k + 8], 16) {
                                    words.push(v);
                                }
                            }
                        }
                    }
                }
                continue;
            }
        }
        if !in_entry {
            continue;
        }
        for tok in p.split_whitespace() {
            if tok.len() % 8 == 0 && tok.bytes().all(|b| b.is_ascii_hexdigit()) {
                for k in (0..tok.len()).step_by(8) {
                    if let Ok(v) = u32::from_str_radix(&tok[k..k + 8], 16) {
                        words.push(v);
                    }
                }
            }
        }
    }
    check_words(&words)
}

fn cheat_file_has_code_writes(path: &Path) -> bool {
    if !fs::metadata(path).is_ok_and(|md| md.is_file() && md.len() <= MAX_CHEAT_BYTES) {
        return false;
    }
    let Ok(bytes) = fs::read(path) else {
        return false;
    };
    cheat_text_has_code_writes(&String::from_utf8_lossy(&bytes))
}

/// `exefs_signature`: what the last rewrite must have seen for the player's enabled mods: each enabled mod's exefs files with their digests, the
/// non-default patch-block choices of the enabled mods, and each enabled mod's `cheats/*.txt` files for this build that contain static `Main` code writes
/// (because stage 2 bakes those code cheats into `main`; pure memory/heap cheats and unrelated-build cheat files run live or are skipped without rebuilding).
/// A `.pchtxt` block whose explicit entry in `mods.tsv` matches the file's own default (`@enabled`/`@disabled`) is omitted so toggling a patch off and back
/// on reproduces the untouched default signature. Individual cheat toggles in `mods.tsv` (`state.cheat`) are intentionally omitted because toggling a baked
/// cheat on or off happens live at runtime without rebuilding.
pub fn exefs_signature(docs: &Path, tid: &str) -> Result<String> {
    let state = read_state(&state_path(docs, tid))?;
    let cur_bid = read_main_bid16(docs, tid);
    let ref_dir = game_dir(docs, tid).join(MODS_REF_DIR);
    let mut lines: Vec<String> = Vec::new();
    for m in enabled_mods(docs, tid)? {
        let mod_root = mods_dir(docs, tid).join(&m);
        let base = mod_root.join("exefs");
        let has_patch_overrides = state.patch.keys().any(|(pm, _)| *pm == m);
        let defaults = if has_patch_overrides {
            pchtxt_defaults(docs, tid, &m)
        } else {
            BTreeMap::new()
        };
        if base.is_dir() {
            for rel in files(&base) {
                let path = base.join(&rel);
                lines.push(format!("file\t{m}\t{rel}\t{}", sha(&path)?));
            }
        }
        for ((pm, name), on) in &state.patch {
            if *pm == m && defaults.get(name).copied().flatten() != Some(*on) {
                lines.push(format!("patch\t{m}\t{name}\t{}", if *on { 1 } else { 0 }));
            }
        }
        let cheats_base = mod_root.join("cheats");
        if cheats_base.is_dir() {
            let txt_rels: Vec<String> = files(&cheats_base)
                .into_iter()
                .filter(|rel| rel.to_ascii_lowercase().ends_with(".txt"))
                .collect();
            let has_exact_cur_bid = cur_bid.as_deref().is_some_and(|cb| {
                txt_rels
                    .iter()
                    .any(|r| cheat_file_bid(r).as_deref() == Some(cb))
            });
            for rel in txt_rels {
                let Some(bid) = cheat_file_bid(&rel) else {
                    continue;
                };
                if let Some(cb) = cur_bid.as_deref() {
                    let exact = bid == cb;
                    let relocatable = !has_exact_cur_bid
                        && fs::metadata(ref_dir.join(format!("{bid}.bin")))
                            .is_ok_and(|md| md.is_file() && md.len() > 0);
                    if !exact && !relocatable {
                        continue;
                    }
                }
                let path = cheats_base.join(&rel);
                if !cheat_file_has_code_writes(&path) {
                    continue;
                }
                lines.push(format!("cheat-file\t{m}\t{rel}\t{}", sha(&path)?));
            }
        }
    }
    Ok(lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manage;

    #[test]
    fn exefs_signature_normalizes_toggled_pchtxt_back_to_default() {
        let root = std::env::temp_dir().join(format!("ibuilder-mods-sig-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let tid = "0100ABCDEF012000";
        let exefs = mods_dir(&root, tid).join("Perf").join("exefs");
        fs::create_dir_all(&exefs).unwrap();
        let pch = "\
@nsobid-0102030405060708
// 60 FPS
@enabled
00000200 1F2003D5
// 120 FPS
@disabled
00000204 1F2003D5
// Mixed
@enabled
00000208 1F2003D5
// Mixed
@disabled
0000020C 1F2003D5
";
        fs::write(exefs.join("perf.pchtxt"), pch).unwrap();
        manage::set(&root, tid, "mod", "Perf", None, true).unwrap();

        let original = exefs_signature(&root, tid).unwrap();
        fs::write(game_dir(&root, tid).join(crate::APPLIED_NAME), &original).unwrap();
        assert!(!manage::rebuild_needed(&root, tid));

        // Toggle an @enabled block off -> signature changes and rebuild is required.
        manage::set(&root, tid, "patch", "Perf", Some("60 FPS"), false).unwrap();
        assert_ne!(exefs_signature(&root, tid).unwrap(), original);
        assert!(manage::rebuild_needed(&root, tid));

        // Toggle it back on (back to its @enabled default) -> exact original signature restored.
        manage::set(&root, tid, "patch", "Perf", Some("60 FPS"), true).unwrap();
        assert_eq!(exefs_signature(&root, tid).unwrap(), original);
        assert!(!manage::rebuild_needed(&root, tid));

        // Same round-trip for a @disabled block: on -> differs, back off -> equals original.
        manage::set(&root, tid, "patch", "Perf", Some("120 FPS"), true).unwrap();
        assert_ne!(exefs_signature(&root, tid).unwrap(), original);
        manage::set(&root, tid, "patch", "Perf", Some("120 FPS"), false).unwrap();
        assert_eq!(exefs_signature(&root, tid).unwrap(), original);
        assert!(!manage::rebuild_needed(&root, tid));

        // Duplicate block name with conflicting defaults: explicit override must stay in signature.
        manage::set(&root, tid, "patch", "Perf", Some("Mixed"), true).unwrap();
        assert_ne!(exefs_signature(&root, tid).unwrap(), original);

        // Legacy `mods.applied` written before C-3.21 still lists default patch rows; rebuild_needed must not prompt once for nothing.
        let root2 =
            std::env::temp_dir().join(format!("ibuilder-mods-sig-legacy-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root2);
        let exefs2 = mods_dir(&root2, tid).join("Perf").join("exefs");
        fs::create_dir_all(&exefs2).unwrap();
        fs::write(exefs2.join("perf.pchtxt"), pch).unwrap();
        manage::set(&root2, tid, "mod", "Perf", None, true).unwrap();
        let clean = exefs_signature(&root2, tid).unwrap();
        let legacy_applied = format!("{clean}\npatch\tPerf\t60 FPS\t1\npatch\tPerf\t120 FPS\t0");
        fs::write(
            game_dir(&root2, tid).join(crate::APPLIED_NAME),
            &legacy_applied,
        )
        .unwrap();
        assert!(
            !manage::rebuild_needed(&root2, tid),
            "legacy mods.applied with default patch rows must not trigger a spurious rebuild"
        );
        // A legacy row that recorded a non-default override still differs from the current default state.
        let legacy_non_default = format!("{clean}\npatch\tPerf\t60 FPS\t0");
        fs::write(
            game_dir(&root2, tid).join(crate::APPLIED_NAME),
            &legacy_non_default,
        )
        .unwrap();
        assert!(manage::rebuild_needed(&root2, tid));

        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&root2);
    }

    #[test]
    fn exefs_signature_tracks_only_matching_code_cheat_files_not_toggles() {
        let root =
            std::env::temp_dir().join(format!("ibuilder-mods-sig-cheats-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let tid = "0100ABCDEF012001";
        let gdir = game_dir(&root, tid);
        fs::create_dir_all(&gdir).unwrap();
        fs::write(
            gdir.join(BUILD_IDS_NAME),
            "main\t01020304050607089999999999999999\n",
        )
        .unwrap();
        let cheats = mods_dir(&root, tid).join("CheatPack").join("cheats");
        fs::create_dir_all(&cheats).unwrap();
        // Heap-only cheat (mem_type = 1) needs no stage-2 baking and must not force a rebuild.
        let heap_mod = mods_dir(&root, tid).join("HeapOnly").join("cheats");
        fs::create_dir_all(&heap_mod).unwrap();
        fs::write(
            heap_mod.join("0102030405060708.txt"),
            "[Max Coins]\n04100000 00012340 000F423F\n",
        )
        .unwrap();
        manage::set(&root, tid, "mod", "HeapOnly", None, true).unwrap();
        assert_eq!(exefs_signature(&root, tid).unwrap(), "");
        assert!(!manage::rebuild_needed(&root, tid));

        // Code cheat for another build (without mods-ref) is also ignored for this build.
        fs::write(
            cheats.join("AAAABBBBCCCCDDDD.txt"),
            "[Other Build 60 FPS]\n04000000 00000030 52800780\n",
        )
        .unwrap();
        manage::set(&root, tid, "mod", "CheatPack", None, true).unwrap();
        assert_eq!(exefs_signature(&root, tid).unwrap(), "");
        assert!(!manage::rebuild_needed(&root, tid));

        // Code cheat matching current main build ID enters exefs_signature.
        let cheat_file = cheats.join("0102030405060708.txt");
        fs::write(&cheat_file, "[60 FPS]\n04000000 00000030 52800780\n").unwrap();
        // Non-.txt files in cheats/ are ignored, matching rewrite_key.
        fs::write(cheats.join("notes.md"), "ignore me").unwrap();

        let sig_enabled = exefs_signature(&root, tid).unwrap();
        assert!(
            sig_enabled.contains("cheat-file\tCheatPack\t0102030405060708.txt\t"),
            "unexpected signature: {sig_enabled}"
        );
        assert!(
            !sig_enabled.contains("AAAABBBBCCCCDDDD.txt"),
            "other-build cheat file must not enter signature: {sig_enabled}"
        );
        assert!(
            !sig_enabled.contains("notes.md"),
            "non-.txt files must not enter signature: {sig_enabled}"
        );
        assert!(manage::rebuild_needed(&root, tid));

        // Once the build records mods.applied, rebuild_needed clears.
        fs::write(gdir.join(crate::APPLIED_NAME), &sig_enabled).unwrap();
        assert!(!manage::rebuild_needed(&root, tid));

        // Toggling an individual cheat ON/OFF happens live and must NOT change the signature or request a rebuild.
        manage::set(&root, tid, "cheat", "CheatPack", Some("60 FPS"), true).unwrap();
        assert_eq!(exefs_signature(&root, tid).unwrap(), sig_enabled);
        assert!(!manage::rebuild_needed(&root, tid));
        manage::set(&root, tid, "cheat", "CheatPack", Some("60 FPS"), false).unwrap();
        assert_eq!(exefs_signature(&root, tid).unwrap(), sig_enabled);
        assert!(!manage::rebuild_needed(&root, tid));

        // Editing the cheat file contents changes its digest -> rebuild needed.
        fs::write(&cheat_file, "[60 FPS]\n04000000 00000030 52800F00\n").unwrap();
        let sig_edited = exefs_signature(&root, tid).unwrap();
        assert_ne!(sig_edited, sig_enabled);
        assert!(manage::rebuild_needed(&root, tid));

        // Disabling the cheat mod drops its cheat files from the signature -> rebuild needed.
        fs::write(gdir.join(crate::APPLIED_NAME), &sig_edited).unwrap();
        assert!(!manage::rebuild_needed(&root, tid));
        manage::set(&root, tid, "mod", "CheatPack", None, false).unwrap();
        assert_eq!(exefs_signature(&root, tid).unwrap(), "");
        assert!(manage::rebuild_needed(&root, tid));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_register_arithmetic_code_is_stepped_over_by_its_own_length() {
        // 9TCRSIs0 with an immediate (2 words) then a static write to main: the value word is not read as an opcode
        let write = "04000000 00000030 52800780\n";
        assert!(cheat_text_has_code_writes(&format!(
            "[a]\n94011100 20000000\n{write}"
        )));
        // the value of an immediate that looks like a static write is not one
        assert!(!cheat_text_has_code_writes(
            "[b]\n94011100 04000000\n94101010\n94101010\n"
        ));
        // the register form is one word, its R being 0 or not
        assert!(cheat_text_has_code_writes(&format!(
            "[c]\n94001010\n{write}"
        )));
        // Glued header directly after an 8-hex-digit word (matches cheat_bake::split_glued_headers)
        assert!(cheat_text_has_code_writes(
            "[Heap]\n04100000 00012340 000F423F[60 FPS]\n04000000 00000030 52800780\n"
        ));
    }
}
