//! Port of upstream `dm/gfx/tools/trinity_steps.py`: moves Pokémon Scarlet / Violet's two indoor
//! movement accumulators in `script/lua/bin/release/main/main.blua` (inside the Trinity
//! `arc/data.trpfs` + `arc/data.trpfd`) from the 30 Hz to the 60 Hz step, and removes that entry
//! from `arc/data.trpfd` so Trinity loads the patched loose script from the RomFS overlay.
//!
//! Triggered during stage 2 when `main.match.tsv` records a matched `Trinity 60 fps refresh rate`
//! patch.

use crate::adapters::RomfsFile;
use crate::ctx::Ctx;
use crate::romfs_defaults::defaults_overlay_dir;
use std::fs;
use std::path::Path;

const DESCRIPTOR: &str = "arc/data.trpfd";
const ARCHIVE: &str = "arc/data.trpfs";
const SCRIPT: &str = "script/lua/bin/release/main/main.blua";
const PACK: &[u8] = b"arc/scriptluabinreleasemainmain.blua.trpak";
const ONEPACK: &[u8; 8] = b"ONEPACK\0";
const MAX_DESCRIPTOR_BYTES: u64 = 64 * 1024 * 1024;
const MAX_SCRIPT_BYTES: u64 = 32 * 1024 * 1024;

const LOOP_0_BEFORE: &[u8] = b"\x04\x8afC0E2CAD0\x03\x00\x00\x00\x00\x00\x00\x00\x00\x13";
const LOOP_0_AFTER: &[u8] = b"\x04\x92FC0150FC2959FFA71";
const LOOP_1_BEFORE: &[u8] = b"\x13";
const LOOP_1_AFTER: &[u8] = b"\x04\x92F19F6CA8D7CAC788A\x04\x92FFF664BA8D793018D";

/// A loose script or a `data.trowc` config in the RomFS: the build script leaves those layouts alone.
const TROWC: &str = "config/trinity_config/data.trowc";

/// Whether stage 2's `main.match.tsv` recorded a matched `Trinity 60 fps refresh rate` patch.
/// Stage 2 writes each module into its own folder (`<patched>/main/main.match.tsv`); a flat
/// `<patched>/main.match.tsv` (the build script's layout) is read as well.
pub fn trinity_refresh_matched(out_dir: &Path) -> bool {
    let text = [
        out_dir.join("main").join("main.match.tsv"),
        out_dir.join("main.match.tsv"),
    ]
    .iter()
    .find_map(|p| fs::read_to_string(p).ok());
    let Some(text) = text else {
        return false;
    };
    for line in text.lines() {
        let mut fields = line.split('\t');
        let f0 = fields.next();
        let f1 = fields.next();
        let f2 = fields.next();
        if f0 == Some("patch")
            && f1 == Some("Trinity 60 fps refresh rate")
            && f2.is_some_and(|s| s.starts_with("0x"))
        {
            return true;
        }
    }
    false
}

fn rd_u32(buf: &[u8], off: usize) -> Result<u32, String> {
    let slice = buf
        .get(off..off + 4)
        .ok_or_else(|| format!("out-of-bounds u32 read at {off:#x}"))?;
    Ok(u32::from_le_bytes(slice.try_into().unwrap()))
}

fn rd_i32(buf: &[u8], off: usize) -> Result<i32, String> {
    let slice = buf
        .get(off..off + 4)
        .ok_or_else(|| format!("out-of-bounds i32 read at {off:#x}"))?;
    Ok(i32::from_le_bytes(slice.try_into().unwrap()))
}

fn rd_u16(buf: &[u8], off: usize) -> Result<u16, String> {
    let slice = buf
        .get(off..off + 2)
        .ok_or_else(|| format!("out-of-bounds u16 read at {off:#x}"))?;
    Ok(u16::from_le_bytes(slice.try_into().unwrap()))
}

fn rd_u64(buf: &[u8], off: usize) -> Result<u64, String> {
    let slice = buf
        .get(off..off + 8)
        .ok_or_else(|| format!("out-of-bounds u64 read at {off:#x}"))?;
    Ok(u64::from_le_bytes(slice.try_into().unwrap()))
}

fn fb_root(buf: &[u8], at: usize) -> Result<usize, String> {
    let rel = rd_u32(buf, at)? as usize;
    at.checked_add(rel)
        .filter(|&p| p < buf.len())
        .ok_or_else(|| format!("invalid FlatBuffers root at {at:#x}"))
}

fn fb_field(buf: &[u8], table: usize, field: usize) -> Result<Option<usize>, String> {
    let vrel = rd_i32(buf, table)?;
    // a vtable before the start of the buffer is refused here, not wrapped into a huge offset
    let vtable = (table as i64)
        .checked_sub(i64::from(vrel))
        .and_then(|v| usize::try_from(v).ok())
        .filter(|&v| v < buf.len())
        .ok_or_else(|| format!("FlatBuffers vtable out of bounds for the table at {table:#x}"))?;
    let vlen = rd_u16(buf, vtable)? as usize;
    let slot = 4 + 2 * field;
    if slot + 2 > vlen {
        return Ok(None);
    }
    let foff = rd_u16(buf, vtable + slot)? as usize;
    if foff == 0 {
        return Ok(None);
    }
    let pos = table
        .checked_add(foff)
        .filter(|&p| p < buf.len())
        .ok_or_else(|| format!("FlatBuffers field {field} out of bounds"))?;
    Ok(Some(pos))
}

fn fb_vec(buf: &[u8], table: usize, field: usize) -> Result<(usize, usize), String> {
    let Some(pos) = fb_field(buf, table, field)? else {
        return Ok((0, 0));
    };
    let rel = rd_u32(buf, pos)? as usize;
    let vstart = pos
        .checked_add(rel)
        .ok_or_else(|| "FlatBuffers vector offset overflow".to_string())?;
    let count = rd_u32(buf, vstart)? as usize;
    let data_start = vstart
        .checked_add(4)
        .filter(|&p| p <= buf.len())
        .ok_or_else(|| "FlatBuffers vector start out of bounds".to_string())?;
    Ok((data_start, count))
}

fn fb_refs(buf: &[u8], table: usize, field: usize) -> Result<Vec<usize>, String> {
    let (start, count) = fb_vec(buf, table, field)?;
    // the count comes from the game's file: one that cannot fit is refused before anything is allocated for it
    if count > (buf.len() - start) / 4 {
        return Err(format!("FlatBuffers vector count {count} out of bounds"));
    }
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let elem = start + 4 * i;
        let rel = rd_u32(buf, elem)? as usize;
        let target = elem
            .checked_add(rel)
            .filter(|&p| p < buf.len())
            .ok_or_else(|| format!("FlatBuffers ref {i} out of bounds"))?;
        out.push(target);
    }
    Ok(out)
}

/// Patch the two indoor movement accumulators in a Lua 5.4 `main.blua` chunk from `1/30` to `1/60`.
/// Returns `Ok(None)` if neither accumulator matches (already patched or unrelated script).
pub fn patch_script(data: &[u8]) -> Result<Option<Vec<u8>>, String> {
    if !data.starts_with(b"\x1bLuaT\x00") {
        return Err("the main script is not a Lua 5.4 chunk".to_string());
    }
    let old_step = (1.0_f64 / 30.0).to_le_bytes();
    let new_step = (1.0_f64 / 60.0).to_le_bytes();
    let loops = [(LOOP_0_BEFORE, LOOP_0_AFTER), (LOOP_1_BEFORE, LOOP_1_AFTER)];
    let mut needles: Vec<Vec<u8>> = Vec::with_capacity(2);
    let mut positions: Vec<Vec<usize>> = Vec::with_capacity(2);
    for (before, after) in loops {
        let mut needle = Vec::with_capacity(before.len() + 8 + after.len());
        needle.extend_from_slice(before);
        needle.extend_from_slice(&old_step);
        needle.extend_from_slice(after);
        let mut hits = Vec::new();
        let mut start = 0;
        while start + needle.len() <= data.len() {
            if let Some(rel) = find_subslice(&data[start..], &needle) {
                let at = start + rel;
                hits.push(at);
                start = at + needle.len();
            } else {
                break;
            }
        }
        needles.push(needle);
        positions.push(hits);
    }
    let counts = [positions[0].len(), positions[1].len()];
    if counts == [0, 0] {
        return Ok(None);
    }
    if counts != [1, 1] {
        return Err(format!(
            "expected one match for each indoor movement accumulator, found {:?}",
            counts
        ));
    }
    let mut out = data.to_vec();
    for (idx, (before, _)) in loops.iter().enumerate() {
        let off = positions[idx][0] + before.len();
        out[off..off + 8].copy_from_slice(&new_step);
    }
    Ok(Some(out))
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Remove the file hash and its parallel file-info offset from `arc/data.trpfd` so Trinity
/// falls back to loading the patched loose `main.blua` from the RomFS overlay.
pub fn remove_file(descriptor: &[u8], index: usize) -> Result<Vec<u8>, String> {
    let mut result = descriptor.to_vec();
    let root = fb_root(descriptor, 0)?;
    let (hashes, count) = fb_vec(descriptor, root, 0)?;
    let (files, files_count) = fb_vec(descriptor, root, 2)?;
    if index >= count || files_count != count {
        return Err("Trinity descriptor index out of bounds".to_string());
    }
    // the slices below take the whole of both vectors
    if count > (descriptor.len() - hashes) / 8 || count > (descriptor.len() - files) / 4 {
        return Err(format!("Trinity descriptor count {count} out of bounds"));
    }
    for i in index..count - 1 {
        let offset = rd_u32(descriptor, files + 4 * (i + 1))?;
        let adjusted = offset
            .checked_add(4)
            .ok_or_else(|| "Trinity descriptor offset overflow".to_string())?;
        result[files + 4 * i..files + 4 * i + 4].copy_from_slice(&adjusted.to_le_bytes());
    }
    let src_h = hashes + 8 * (index + 1);
    let dst_h = hashes + 8 * index;
    let tail_h = 8 * (count - 1 - index);
    result[dst_h..dst_h + tail_h].copy_from_slice(&descriptor[src_h..src_h + tail_h]);
    let new_count = ((count - 1) as u32).to_le_bytes();
    result[hashes - 4..hashes].copy_from_slice(&new_count);
    result[files - 4..files].copy_from_slice(&new_count);
    Ok(result)
}

// ---- Windowed reader over `arc/data.trpfs` (never loads the multi-GB archive into RAM) ----

struct FileReader<'a> {
    file: &'a RomfsFile,
}

impl<'a> FileReader<'a> {
    fn read_exact(&self, off: u64, n: usize) -> Result<Vec<u8>, String> {
        if off
            .checked_add(n as u64)
            .is_none_or(|end| end > self.file.len)
        {
            return Err(format!(
                "read past the end of {ARCHIVE} at {off:#x} ({n} bytes)"
            ));
        }
        let buf = self
            .file
            .read(off, n)
            .map_err(|e| format!("read {ARCHIVE} at {off:#x}: {e}"))?;
        if buf.len() != n {
            return Err(format!(
                "short read in {ARCHIVE} at {off:#x}: got {} of {n}",
                buf.len()
            ));
        }
        Ok(buf)
    }

    fn rd_u16(&self, off: u64) -> Result<u16, String> {
        Ok(u16::from_le_bytes(
            self.read_exact(off, 2)?.try_into().unwrap(),
        ))
    }

    fn rd_u32(&self, off: u64) -> Result<u32, String> {
        Ok(u32::from_le_bytes(
            self.read_exact(off, 4)?.try_into().unwrap(),
        ))
    }

    fn rd_i32(&self, off: u64) -> Result<i32, String> {
        Ok(i32::from_le_bytes(
            self.read_exact(off, 4)?.try_into().unwrap(),
        ))
    }

    fn rd_u64(&self, off: u64) -> Result<u64, String> {
        Ok(u64::from_le_bytes(
            self.read_exact(off, 8)?.try_into().unwrap(),
        ))
    }

    fn fb_root(&self, at: u64) -> Result<u64, String> {
        let rel = self.rd_u32(at)? as u64;
        at.checked_add(rel)
            .filter(|&p| p < self.file.len)
            .ok_or_else(|| format!("invalid FlatBuffers root in {ARCHIVE} at {at:#x}"))
    }

    fn fb_field(&self, table: u64, field: u64) -> Result<Option<u64>, String> {
        let vrel = self.rd_i32(table)?;
        let vtable = table
            .checked_add_signed(-i64::from(vrel))
            .filter(|&v| v < self.file.len)
            .ok_or_else(|| {
                format!("FlatBuffers vtable out of bounds in {ARCHIVE} for the table at {table:#x}")
            })?;
        let vlen = self.rd_u16(vtable)? as u64;
        let slot = 4 + 2 * field;
        if slot + 2 > vlen {
            return Ok(None);
        }
        let foff = self.rd_u16(vtable + slot)? as u64;
        if foff == 0 {
            return Ok(None);
        }
        let pos = table
            .checked_add(foff)
            .filter(|&p| p < self.file.len)
            .ok_or_else(|| format!("FlatBuffers field {field} out of bounds in {ARCHIVE}"))?;
        Ok(Some(pos))
    }

    fn fb_vec(&self, table: u64, field: u64) -> Result<(u64, usize), String> {
        let Some(pos) = self.fb_field(table, field)? else {
            return Ok((0, 0));
        };
        let rel = self.rd_u32(pos)? as u64;
        let vstart = pos
            .checked_add(rel)
            .ok_or_else(|| "FlatBuffers vector offset overflow".to_string())?;
        // a count that was read ends inside the file, so the start of the data does too
        let count = self.rd_u32(vstart)? as usize;
        Ok((vstart + 4, count))
    }

    fn fb_refs(&self, table: u64, field: u64) -> Result<Vec<u64>, String> {
        let (start, count) = self.fb_vec(table, field)?;
        if count as u64 > self.file.len.saturating_sub(start) / 4 {
            return Err(format!(
                "FlatBuffers vector count {count} out of bounds in {ARCHIVE}"
            ));
        }
        // the archive is several GB: a count that fits in it can still be more than memory holds
        let mut out = Vec::new();
        out.try_reserve_exact(count)
            .map_err(|e| format!("FlatBuffers vector count {count} in {ARCHIVE}: {e}"))?;
        for i in 0..count {
            let elem = start + 4 * i as u64;
            let rel = self.rd_u32(elem)? as u64;
            let target = elem
                .checked_add(rel)
                .filter(|&p| p < self.file.len)
                .ok_or_else(|| format!("FlatBuffers ref {i} out of bounds in {ARCHIVE}"))?;
            out.push(target);
        }
        Ok(out)
    }
}

/// Extract `(descriptor_bytes, file_index, decoded_main_blua)` from the game's RomFS files.
pub fn read_archive(romfs_files: &[RomfsFile]) -> Result<(Vec<u8>, usize, Vec<u8>), String> {
    let desc_file = romfs_files
        .iter()
        .find(|f| f.path == DESCRIPTOR)
        .ok_or_else(|| format!("missing {DESCRIPTOR} in RomFS"))?;
    let arch_file = romfs_files
        .iter()
        .find(|f| f.path == ARCHIVE)
        .ok_or_else(|| format!("missing {ARCHIVE} in RomFS"))?;
    if desc_file.len > MAX_DESCRIPTOR_BYTES {
        return Err(format!("{DESCRIPTOR} too large ({} bytes)", desc_file.len));
    }
    let descriptor = desc_file
        .read(0, desc_file.len as usize)
        .map_err(|e| format!("read {DESCRIPTOR}: {e}"))?;
    let root = fb_root(&descriptor, 0)?;

    let pack_names = fb_refs(&descriptor, root, 1)?;
    let mut pack_matches = Vec::new();
    for (i, &name_off) in pack_names.iter().enumerate() {
        let slen = rd_u32(&descriptor, name_off)? as usize;
        let sbytes = descriptor
            .get(name_off + 4..)
            .and_then(|s| s.get(..slen))
            .ok_or_else(|| format!("pack name {i} out of bounds"))?;
        if sbytes == PACK {
            pack_matches.push(i as u64);
        }
    }
    if pack_matches.len() != 1 {
        return Err("expected one standalone Trinity Lua pack".to_string());
    }
    let pack_index = pack_matches[0];

    let (hashes, count) = fb_vec(&descriptor, root, 0)?;
    let files = fb_refs(&descriptor, root, 2)?;
    if files.len() != count {
        return Err("the Trinity descriptor file and hash counts differ".to_string());
    }
    let mut file_matches = Vec::new();
    for (i, &table) in files.iter().enumerate() {
        if let Some(field) = fb_field(&descriptor, table, 0)?
            && rd_u64(&descriptor, field)? == pack_index
        {
            file_matches.push(i);
        }
    }
    if file_matches.len() != 1 {
        return Err("expected one file in the Trinity Lua pack".to_string());
    }
    let index = file_matches[0];
    let file_hash = rd_u64(&descriptor, hashes + 8 * index)?;

    let arch = FileReader { file: arch_file };
    if arch.read_exact(0, 8)?.as_slice() != ONEPACK {
        return Err("invalid Trinity archive signature".to_string());
    }
    let header_at = arch.rd_u64(8)?;
    let header = arch.fb_root(header_at)?;
    let (offsets_start, pack_count) = arch.fb_vec(header, 1)?;
    // read whole below: each pack is also named in the descriptor, so there are never more offsets than its size limit
    if pack_count as u64 > arch.file.len.min(MAX_DESCRIPTOR_BYTES) / 8 {
        return Err(format!(
            "Trinity archive pack table too large ({pack_count} entries)"
        ));
    }
    let offsets_raw = arch.read_exact(offsets_start, pack_count * 8)?;
    let mut matching_packs = Vec::new();
    for &chunk in offsets_raw.as_chunks::<8>().0 {
        let offset = u64::from_le_bytes(chunk);
        let pack = arch.fb_root(offset)?;
        let (ph, pcount) = arch.fb_vec(pack, 0)?;
        if pcount == 1 && arch.rd_u64(ph)? == file_hash {
            matching_packs.push(pack);
        }
    }
    if matching_packs.len() != 1 {
        return Err("expected one archived pack with the main script hash".to_string());
    }
    let pack_files = arch.fb_refs(matching_packs[0], 1)?;
    if pack_files.len() != 1 {
        return Err("expected one file entry in archived Trinity Lua pack".to_string());
    }
    let file_tbl = pack_files[0];
    let method = match arch.fb_field(file_tbl, 1)? {
        Some(pos) => arch.read_exact(pos, 1)?[0],
        None => 0,
    };
    let size = match arch.fb_field(file_tbl, 3)? {
        Some(pos) => arch.rd_u64(pos)?,
        None => 0,
    };
    if size > MAX_SCRIPT_BYTES {
        return Err(format!("Trinity main script too large ({size} bytes)"));
    }
    let (data_start, stored) = arch.fb_vec(file_tbl, 4)?;
    if stored as u64 > MAX_SCRIPT_BYTES || stored as u64 > arch.file.len {
        return Err(format!(
            "Trinity main script stored size too large ({stored} bytes)"
        ));
    }
    let stored_bytes = arch.read_exact(data_start, stored)?;
    let data = if method == 3 {
        let mut out = vec![0u8; size as usize];
        let mut ext = oozextract::Extractor::new();
        let got = ext
            .read_from_slice(&stored_bytes, &mut out)
            .map_err(|e| format!("Oodle decode of Trinity main script failed: {e}"))?;
        if got != size as usize {
            return Err(format!(
                "Oodle decode of Trinity main script returned {got} of {size} bytes"
            ));
        }
        out
    } else if method == 0 && stored as u64 == size {
        stored_bytes
    } else {
        return Err(format!(
            "unsupported main script compression {method} ({stored} to {size} bytes)"
        ));
    };

    Ok((descriptor, index, data))
}

/// Stage the patched `main.blua` and updated `arc/data.trpfd` into the game's
/// `romfs-defaults` overlay directory when `main.match.tsv` matched Trinity 60 fps.
pub fn stage_for_ctx(ctx: &mut Ctx, out_dir: &Path, romfs_files: &[RomfsFile]) {
    if !trinity_refresh_matched(out_dir) {
        return;
    }
    if ctx.title_id().is_none() {
        return;
    }
    let overlay = defaults_overlay_dir(ctx);
    match stage_into(romfs_files, &overlay) {
        Ok(true) => ctx.log(
            "stage 2 trinity_steps: patched indoor movement accumulators (30 Hz -> 60 Hz) into romfs-defaults overlay",
        ),
        Ok(false) => ctx.log(
            "stage 2 trinity_steps: main.blua already patched or accumulators absent — skipped",
        ),
        Err(e) => ctx.log(&format!("stage 2 trinity_steps: warning: {e}")),
    }
}

fn stage_into(romfs_files: &[RomfsFile], overlay: &Path) -> Result<bool, String> {
    if romfs_files
        .iter()
        .any(|f| f.path == SCRIPT || f.path == TROWC)
    {
        return Ok(false);
    }
    let (descriptor, index, script) = read_archive(romfs_files)?;
    let Some(patched) = patch_script(&script)? else {
        return Ok(false);
    };
    let updated_desc = remove_file(&descriptor, index)?;
    let written = [
        (SCRIPT, patched.as_slice()),
        (DESCRIPTOR, updated_desc.as_slice()),
    ]
    .iter()
    .try_for_each(|(rel, data)| {
        let dst = overlay.join(rel);
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
        }
        fs::write(&dst, data).map_err(|e| format!("write {}: {e}", dst.display()))
    });
    if let Err(e) = written {
        // half an overlay (a loose script with the original descriptor, or the reverse) is not left behind
        let _ = fs::remove_file(overlay.join(SCRIPT));
        let _ = fs::remove_file(overlay.join(DESCRIPTOR));
        return Err(e);
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::RomfsRead;
    use std::sync::Arc;

    struct MemRead(Vec<u8>);
    impl RomfsRead for MemRead {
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

    fn make_lua_chunk(step: f64) -> Vec<u8> {
        let mut v = b"\x1bLuaT\x00padding".to_vec();
        v.extend_from_slice(LOOP_0_BEFORE);
        v.extend_from_slice(&step.to_le_bytes());
        v.extend_from_slice(LOOP_0_AFTER);
        v.extend_from_slice(b"middle");
        v.extend_from_slice(LOOP_1_BEFORE);
        v.extend_from_slice(&step.to_le_bytes());
        v.extend_from_slice(LOOP_1_AFTER);
        v.extend_from_slice(b"tail");
        v
    }

    /// Build a minimal valid FlatBuffers descriptor (`arc/data.trpfd`) with 2 files
    /// (index 0 = target Lua pack, index 1 = another file) and a matching `arc/data.trpfs`.
    fn build_synthetic_trinity(script: &[u8]) -> (Vec<u8>, Vec<u8>) {
        // ---- Build trpfd ----
        // Layout:
        // [0..4] root u32 offset -> 4
        // [4..24] root table: i32 vrel, u32 hashes_off, u32 names_off, u32 files_off
        // [24..36] vtable (size=12, tbl=16, f0=4, f1=8, f2=12)
        // ...
        let mut d = Vec::new();
        let push_u32 = |v: &mut Vec<u8>, x: u32| v.extend_from_slice(&x.to_le_bytes());
        let push_u64 = |v: &mut Vec<u8>, x: u64| v.extend_from_slice(&x.to_le_bytes());
        let push_u16 = |v: &mut Vec<u8>, x: u16| v.extend_from_slice(&x.to_le_bytes());

        // Root offset at 0 -> table at 16
        push_u32(&mut d, 16);
        // Vtable at 4 (12 bytes): vlen=10, tlen=16, f0=4, f1=8, f2=12
        push_u16(&mut d, 10);
        push_u16(&mut d, 16);
        push_u16(&mut d, 4);
        push_u16(&mut d, 8);
        push_u16(&mut d, 12);
        d.resize(16, 0);
        // Root table at 16: vrel = 16 - 4 = 12
        push_u32(&mut d, 12);
        let hashes_field = d.len();
        push_u32(&mut d, 0); // placeholder
        let names_field = d.len();
        push_u32(&mut d, 0); // placeholder
        let files_field = d.len();
        push_u32(&mut d, 0); // placeholder

        // Vector 0: hashes (2 u64s)
        let hashes_vec = d.len();
        push_u32(&mut d, 2);
        let target_hash: u64 = 0x1122_3344_5566_7788;
        let other_hash: u64 = 0x99aa_bbcc_ddee_ff00;
        push_u64(&mut d, target_hash);
        push_u64(&mut d, other_hash);

        // Vector 1: pack names (1 string ref)
        let names_vec = d.len();
        push_u32(&mut d, 1);
        let name0_slot = d.len();
        push_u32(&mut d, 0);
        let name0_pos = d.len();
        push_u32(&mut d, PACK.len() as u32);
        d.extend_from_slice(PACK);
        while d.len() % 4 != 0 {
            d.push(0);
        }

        // Vector 2: files (2 table refs, forward u32 offsets)
        let files_vec = d.len();
        push_u32(&mut d, 2);
        let f0_slot = d.len();
        push_u32(&mut d, 0);
        let f1_slot = d.len();
        push_u32(&mut d, 0);

        // File info vtable (1 field: pack_index u64 at +4)
        let fi_vt = d.len();
        push_u16(&mut d, 6);
        push_u16(&mut d, 12);
        push_u16(&mut d, 4);
        while d.len() % 4 != 0 {
            d.push(0);
        }
        // File info table 0 (pack_index = 0)
        let fi0 = d.len();
        push_u32(&mut d, (fi0 - fi_vt) as u32);
        push_u64(&mut d, 0);
        // File info table 1 (pack_index = 1)
        let fi1 = d.len();
        push_u32(&mut d, (fi1 - fi_vt) as u32);
        push_u64(&mut d, 1);

        // Patch offsets
        d[hashes_field..hashes_field + 4]
            .copy_from_slice(&((hashes_vec - hashes_field) as u32).to_le_bytes());
        d[names_field..names_field + 4]
            .copy_from_slice(&((names_vec - names_field) as u32).to_le_bytes());
        d[files_field..files_field + 4]
            .copy_from_slice(&((files_vec - files_field) as u32).to_le_bytes());
        d[name0_slot..name0_slot + 4]
            .copy_from_slice(&((name0_pos - name0_slot) as u32).to_le_bytes());
        d[f0_slot..f0_slot + 4].copy_from_slice(&((fi0 - f0_slot) as u32).to_le_bytes());
        d[f1_slot..f1_slot + 4].copy_from_slice(&((fi1 - f1_slot) as u32).to_le_bytes());

        // ---- Build trpfs ----
        let mut a = Vec::new();
        a.extend_from_slice(ONEPACK);
        let header_at_slot = a.len();
        push_u64(&mut a, 0); // header_at

        // Header root at 16
        let header_at = a.len();
        push_u32(&mut a, 12); // root table at header_at + 12 = 28
        let hdr_vt = a.len(); // 20
        push_u16(&mut a, 8);
        push_u16(&mut a, 8);
        push_u16(&mut a, 0); // f0 absent
        push_u16(&mut a, 4); // f1 = pack offsets
        // Header table at 28
        let hdr_tbl = a.len();
        push_u32(&mut a, (hdr_tbl - hdr_vt) as u32);
        let hdr_f1 = a.len();
        push_u32(&mut a, 0); // placeholder
        let offsets_vec = a.len();
        push_u32(&mut a, 1);
        let pack0_off_slot = a.len();
        push_u64(&mut a, 0);

        // Pack 0 root
        let pack0_root = a.len();
        push_u32(&mut a, 12); // pack table at pack0_root + 12
        let pk_vt = a.len();
        push_u16(&mut a, 8);
        push_u16(&mut a, 12);
        push_u16(&mut a, 4); // f0 = hashes
        push_u16(&mut a, 8); // f1 = files
        let pk_tbl = a.len();
        push_u32(&mut a, (pk_tbl - pk_vt) as u32);
        let pk_f0 = a.len();
        push_u32(&mut a, 0);
        let pk_f1 = a.len();
        push_u32(&mut a, 0);

        let pk_hashes = a.len();
        push_u32(&mut a, 1);
        push_u64(&mut a, target_hash);

        let pk_files = a.len();
        push_u32(&mut a, 1);
        let pk_file0_slot = a.len();
        push_u32(&mut a, 0);

        // File entry table (f1=method u8, f3=size u64, f4=data [u8])
        let fe_vt = a.len();
        push_u16(&mut a, 14);
        push_u16(&mut a, 20);
        push_u16(&mut a, 0); // f0
        push_u16(&mut a, 4); // f1 method (u8)
        push_u16(&mut a, 0); // f2
        push_u16(&mut a, 8); // f3 size (u64)
        push_u16(&mut a, 16); // f4 data ([u8])
        while a.len() % 4 != 0 {
            a.push(0);
        }
        let fe_tbl = a.len();
        push_u32(&mut a, (fe_tbl - fe_vt) as u32);
        a.extend_from_slice(&[0u8, 0, 0, 0]); // f1 method = 0 (stored)
        push_u64(&mut a, script.len() as u64); // f3 size
        let fe_f4 = a.len();
        push_u32(&mut a, 0); // placeholder for data vec
        let data_vec = a.len();
        push_u32(&mut a, script.len() as u32);
        a.extend_from_slice(script);
        while a.len() % 4 != 0 {
            a.push(0);
        }

        a[pk_file0_slot..pk_file0_slot + 4]
            .copy_from_slice(&((fe_tbl - pk_file0_slot) as u32).to_le_bytes());

        a[header_at_slot..header_at_slot + 8].copy_from_slice(&(header_at as u64).to_le_bytes());
        a[hdr_f1..hdr_f1 + 4].copy_from_slice(&((offsets_vec - hdr_f1) as u32).to_le_bytes());
        a[pack0_off_slot..pack0_off_slot + 8].copy_from_slice(&(pack0_root as u64).to_le_bytes());
        a[pk_f0..pk_f0 + 4].copy_from_slice(&((pk_hashes - pk_f0) as u32).to_le_bytes());
        a[pk_f1..pk_f1 + 4].copy_from_slice(&((pk_files - pk_f1) as u32).to_le_bytes());
        a[fe_f4..fe_f4 + 4].copy_from_slice(&((data_vec - fe_f4) as u32).to_le_bytes());

        (d, a)
    }

    #[test]
    fn patch_script_rewrites_both_accumulators_and_is_idempotent() {
        let raw = make_lua_chunk(1.0 / 30.0);
        let patched = patch_script(&raw).unwrap().expect("should patch");
        assert_eq!(patched, make_lua_chunk(1.0 / 60.0));
        // Already patched -> Ok(None)
        assert_eq!(patch_script(&patched).unwrap(), None);
    }

    #[test]
    fn stage_into_patches_script_and_removes_descriptor_entry() {
        let raw = make_lua_chunk(1.0 / 30.0);
        let (trpfd, trpfs) = build_synthetic_trinity(&raw);
        let files = vec![
            RomfsFile {
                path: DESCRIPTOR.to_string(),
                len: trpfd.len() as u64,
                data: Arc::new(MemRead(trpfd)),
            },
            RomfsFile {
                path: ARCHIVE.to_string(),
                len: trpfs.len() as u64,
                data: Arc::new(MemRead(trpfs)),
            },
        ];
        let tmp = std::env::temp_dir().join(format!(
            "ibuilder-trinity-steps-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp);
        assert!(stage_into(&files, &tmp).unwrap());

        let out_script = fs::read(tmp.join(SCRIPT)).unwrap();
        assert_eq!(out_script, make_lua_chunk(1.0 / 60.0));

        let out_desc = fs::read(tmp.join(DESCRIPTOR)).unwrap();
        let root = fb_root(&out_desc, 0).unwrap();
        let (hashes, count) = fb_vec(&out_desc, root, 0).unwrap();
        assert_eq!(count, 1);
        assert_eq!(rd_u64(&out_desc, hashes).unwrap(), 0x99aa_bbcc_ddee_ff00);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn stage_into_leaves_loose_script_and_trowc_layouts_alone() {
        let raw = make_lua_chunk(1.0 / 30.0);
        let (trpfd, trpfs) = build_synthetic_trinity(&raw);
        for extra in [SCRIPT, TROWC] {
            let files = vec![
                RomfsFile {
                    path: DESCRIPTOR.to_string(),
                    len: trpfd.len() as u64,
                    data: Arc::new(MemRead(trpfd.clone())),
                },
                RomfsFile {
                    path: ARCHIVE.to_string(),
                    len: trpfs.len() as u64,
                    data: Arc::new(MemRead(trpfs.clone())),
                },
                RomfsFile {
                    path: extra.to_string(),
                    len: 1,
                    data: Arc::new(MemRead(vec![0])),
                },
            ];
            let tmp = std::env::temp_dir()
                .join(format!("ibuilder-trinity-skip-test-{}", std::process::id()));
            let _ = fs::remove_dir_all(&tmp);
            assert!(!stage_into(&files, &tmp).unwrap(), "{extra}");
            assert!(!tmp.exists(), "{extra}: nothing written");
        }
    }

    /// A table at 8 (vtable at 0) whose field 0 is a vector at 16 that claims `count` elements; `vrel` is the table's vtable offset (8 for the right one).
    fn one_vector(vrel: i32, count: u32) -> Vec<u8> {
        let mut b = Vec::new();
        for x in [6u16, 8, 4, 0] {
            b.extend_from_slice(&x.to_le_bytes());
        }
        b.extend_from_slice(&vrel.to_le_bytes());
        b.extend_from_slice(&4u32.to_le_bytes());
        b.extend_from_slice(&count.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        b
    }

    fn mem_file(bytes: Vec<u8>) -> RomfsFile {
        RomfsFile {
            path: ARCHIVE.to_string(),
            len: bytes.len() as u64,
            data: Arc::new(MemRead(bytes)),
        }
    }

    #[test]
    fn a_count_that_cannot_fit_is_refused_before_it_is_allocated() {
        for count in [2, u32::MAX] {
            let buf = one_vector(8, count);
            let e = fb_refs(&buf, 8, 0).unwrap_err();
            assert!(e.contains("count"), "{e}");
            let file = mem_file(buf);
            let e = FileReader { file: &file }.fb_refs(8, 0).unwrap_err();
            assert!(e.contains("count"), "{e}");
        }
        let buf = one_vector(8, 1);
        assert_eq!(fb_refs(&buf, 8, 0).unwrap(), [20]);
        let file = mem_file(buf);
        assert_eq!(FileReader { file: &file }.fb_refs(8, 0).unwrap(), [20]);

        // a hash vector that claims more than the descriptor holds, beside a files vector that fits
        let (mut trpfd, _) = build_synthetic_trinity(&make_lua_chunk(1.0 / 30.0));
        let root = fb_root(&trpfd, 0).unwrap();
        let (hashes, _) = fb_vec(&trpfd, root, 0).unwrap();
        let mut tail = trpfd.len() as u32;
        let slot = fb_field(&trpfd, root, 0).unwrap().unwrap();
        tail -= slot as u32;
        trpfd[slot..slot + 4].copy_from_slice(&tail.to_le_bytes());
        trpfd.extend_from_within(hashes - 4..hashes);
        let e = remove_file(&trpfd, 0).unwrap_err();
        assert!(e.contains("count"), "{e}");
    }

    #[test]
    fn a_vtable_before_the_start_is_an_error() {
        for vrel in [9, i32::MAX, i32::MIN] {
            let buf = one_vector(vrel, 0);
            let e = fb_field(&buf, 8, 0).unwrap_err();
            assert!(e.contains("vtable"), "{e}");
            let file = mem_file(buf);
            let e = FileReader { file: &file }.fb_field(8, 0).unwrap_err();
            assert!(e.contains("vtable"), "{e}");
        }
    }

    #[test]
    fn trinity_refresh_matched_reads_main_match_tsv() {
        let tmp = std::env::temp_dir().join(format!(
            "ibuilder-trinity-match-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        assert!(!trinity_refresh_matched(&tmp));
        // stage 2's layout: one folder per module
        fs::create_dir_all(tmp.join("main")).unwrap();
        fs::write(
            tmp.join("main").join("main.match.tsv"),
            "patch\tTrinity 60 fps refresh rate\t0x123456\n",
        )
        .unwrap();
        assert!(trinity_refresh_matched(&tmp));
        fs::remove_dir_all(tmp.join("main")).unwrap();
        assert!(!trinity_refresh_matched(&tmp));
        fs::write(
            tmp.join("main.match.tsv"),
            "patch\tTrinity 60 fps refresh rate\t0x123456\n",
        )
        .unwrap();
        assert!(trinity_refresh_matched(&tmp));
        let _ = fs::remove_dir_all(&tmp);
    }
}
