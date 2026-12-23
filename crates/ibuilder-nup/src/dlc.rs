//! DLC (add-on content) for a `.nsp` / `.xci` game: what a container holds, which of it belongs to the game being built, and the images the engine's `aoc` service reads.
//!
//! The engine host (`dm/host/hle_misc.c`, `hle_fs.c`) lists the DLC the player owns from `DM_AOC_DIR`: one **`<index>.img`** per DLC (a RomFS image: DMROMFS1 with its data, or a
//! DirectArchive DMROMFS2 whose `<index>.img.src` is a `DMSRC002` sidecar, [`crate::romfs_nca`]), the index being the DLC's title id minus the NACP's `AddOnContentBaseId`
//! (else the application id + 0x1000), in `1..=2000`.  `ListAddOnContent` reports those indices, `MountAddOnContent(name, index)` mounts the image read-only, and an index with no
//! image answers "target not found" (fs 2-1002), as on a console without that DLC.  This module only makes that folder: `Documents/games/<title id>/aoc/`.
//!
//! * [`inspect`]: every add-on content of one container (title, application, version, Data NCA, ticket, RomFS), through `hc_vfs::extract::add_on_content`.
//! * [`plan`]: pairs the containers the player attached with the game by **title id** (an add-on's meta names its application) and refuses by name a file that holds only
//!   another game's DLC, a DLC whose ticket the file lacks, an index the engine cannot list; the same DLC in two files keeps the higher version.
//! * [`write`]: one image per chosen DLC: a DirectArchive descriptor when asked (the data stays in the container, a few KiB written), the full image otherwise or when
//!   the descriptor is refused; each descriptor is mounted again at once and every file read through it; the IVFC master of a small DLC is recomputed.  An image
//!   whose stamp (`<index>.img.inputs.json`) says the same container, DLC and mode made it, untouched since, is kept as it is.
//! * [`prune`]: the images of DLC no longer attached go.

use crate::error::{Error, Result, bail};
use crate::romfs_nca::{self, DescriptorOptions, ImageOptions, Mount, sidecar_path};
use hc_keys::Keys;
use hc_vfs::extract::{self, AddOn, Opened, Options};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The indices the engine's `aoc` service lists (`hle_misc.c`: 1..=2000).
pub const MAX_INDEX: u64 = 2000;
/// A DLC whose RomFS is bigger than this is not IVFC-verified at stage 1 (it would read it whole).
pub const VERIFY_UP_TO: u64 = 1 << 30;
/// `NACP.AddOnContentBaseId` (`nacp_ids` in `scan.rs` reads the same field of a `.nup`'s).
const NACP_AOC_BASE: usize = 0x3070;

/// What one container holds.
#[derive(Debug, Clone)]
pub struct Inspected {
    /// `"NSP"`, `"XCI"`, `"NSZ"`, `"XCZ"`.
    pub kind: &'static str,
    pub add_ons: Vec<AddOn>,
}

/// Reads the add-on contents of `container` (headers, metas and the first block of each RomFS only).
pub fn inspect(container: &Path, keys: &Keys, say: Option<&dyn Fn(&str)>) -> Result<Inspected> {
    let quiet = Options::default();
    let _ = say;
    let c = Opened::open(container, keys, &quiet)
        .map_err(|e| Error::Msg(format!("{}: {e}", container.display())))?;
    let add_ons = extract::add_on_content(&c, keys, &quiet)
        .map_err(|e| Error::Msg(format!("{}: {e}", container.display())))?;
    Ok(Inspected {
        kind: c.kind(),
        add_ons,
    })
}

/// The add-on content base id of a game: its control.nacp's `AddOnContentBaseId` when the file gives one, else the application id + 0x1000.
pub fn aoc_base(nacp: Option<&[u8]>, application: u64) -> u64 {
    nacp.and_then(|b| b.get(NACP_AOC_BASE..NACP_AOC_BASE + 8))
        .map(|b| u64::from_le_bytes(b.try_into().expect("8 bytes")))
        .filter(|v| *v != 0)
        .unwrap_or(application.wrapping_add(0x1000))
}

fn name_of(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| p.display().to_string())
}

fn version_text(v: Option<u32>) -> String {
    v.map(|v| format!("{}.{}.{}", v >> 16, (v >> 8) & 0xFF, v & 0xFF))
        .unwrap_or_else(|| "?".into())
}

/// One DLC the build takes.
#[derive(Debug, Clone)]
pub struct Chosen {
    /// the engine's index (`aoc/<index>.img`)
    pub index: u32,
    pub container: PathBuf,
    pub add_on: AddOn,
}

/// Pairs the attached `containers` with the game (`application`, its `aoc_base`).  `Err` names the file and the reason when one cannot be used at all.
/// `say` gets one line per decision.
pub fn plan(
    containers: &[PathBuf],
    keys: &Keys,
    application: u64,
    aoc_base: u64,
    say: &dyn Fn(&str),
) -> Result<Vec<Chosen>> {
    let mut chosen: Vec<Chosen> = Vec::new();
    for path in containers {
        let name = name_of(path);
        if !path.is_file() {
            bail!("DLC {name}: no such file ({})", path.display());
        }
        let found = inspect(path, keys, None)?;
        if found.add_ons.is_empty() {
            bail!(
                "DLC {name}: this {} holds no add-on content (no Data NCA with a RomFS): not a DLC file",
                found.kind
            );
        }
        let mine: Vec<&AddOn> = found
            .add_ons
            .iter()
            .filter(|a| a.application == application)
            .collect();
        if mine.is_empty() {
            let others: Vec<String> = found
                .add_ons
                .iter()
                .map(|a| format!("{:016X} of {:016X}", a.title_id, a.application))
                .collect();
            bail!(
                "DLC {name} is not for this game: it holds {} (DLC of another game), the game being built is {application:016X}: refused",
                others.join(", ")
            );
        }
        say(&format!(
            "dlc: {name}: {} ({}), {} add-on content(s), {} of this game",
            found.kind,
            path.display(),
            found.add_ons.len(),
            mine.len()
        ));
        for a in &found.add_ons {
            if a.application != application {
                say(&format!(
                    "dlc: {name}: {:016X} belongs to {:016X}, not to this game ({application:016X}): left out",
                    a.title_id, a.application
                ));
                continue;
            }
            if a.title_id <= aoc_base || a.title_id - aoc_base > MAX_INDEX {
                bail!(
                    "DLC {name}: {:016X} is not a DLC the engine can list (its add-on content ids start after {aoc_base:016X}, at most {MAX_INDEX} of them): refused",
                    a.title_id
                );
            }
            if let Some(why) = &a.romfs_error {
                let hint = if a.rights_id && !a.ticket {
                    format!(
                        " ({name} holds no ticket for its rights id: a DLC .nsp comes with its .tik)"
                    )
                } else {
                    String::new()
                };
                bail!(
                    "DLC {name}: {:016X} cannot be read: {why}{hint}",
                    a.title_id
                );
            }
            let index = (a.title_id - aoc_base) as u32;
            say(&format!(
                "dlc: {name}: {:016X} -> index {index}, version {}, {} bytes of RomFS{}",
                a.title_id,
                version_text(a.version),
                a.romfs.unwrap_or(0),
                if a.rights_id {
                    ", opened with its ticket's title key"
                } else {
                    ""
                }
            ));
            if let Some(at) = chosen.iter().position(|c| c.index == index) {
                let have = &chosen[at];
                let keep_new = a.version.unwrap_or(0) > have.add_on.version.unwrap_or(0);
                say(&format!(
                    "dlc: index {index} is in {} (version {}) and in {name} (version {}): the {} one is kept",
                    name_of(&have.container),
                    version_text(have.add_on.version),
                    version_text(a.version),
                    if keep_new { "newer" } else { "first" }
                ));
                if keep_new {
                    chosen[at] = Chosen {
                        index,
                        container: path.clone(),
                        add_on: a.clone(),
                    };
                }
                continue;
            }
            chosen.push(Chosen {
                index,
                container: path.clone(),
                add_on: a.clone(),
            });
        }
    }
    chosen.sort_by_key(|c| c.index);
    Ok(chosen)
}

/// What [`write`] made for one DLC.
#[derive(Debug, Clone)]
pub struct Written {
    pub index: u32,
    pub title_id: u64,
    pub version: Option<u32>,
    pub image: PathBuf,
    /// a DirectArchive descriptor (DMROMFS2 + DMSRC002), else a full DMROMFS1 image
    pub direct: bool,
    /// why DirectArchive was not used, when it was asked for
    pub refused: Option<String>,
    pub files: usize,
    pub romfs_len: u64,
    pub image_len: u64,
    /// the IVFC master recomputed and equal to the fs-header's (hex), for a DLC up to [`VERIFY_UP_TO`]
    pub ivfc_master: Option<String>,
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Every file of a mounted descriptor read through it: the number of files and bytes (the same bytes the host will be given).
pub fn read_all(mount: &Mount, image: &Path) -> Result<(usize, u64)> {
    read_all_cancellable(mount, image, &|| false)
}

/// Like [`read_all`], polling `cancelled` between chunks so cancelling a large DLC returns
/// [`Error::Cancelled`] immediately instead of reading the entire image first (C2-G-5.9).
pub fn read_all_cancellable(
    mount: &Mount,
    image: &Path,
    cancelled: &dyn Fn() -> bool,
) -> Result<(usize, u64)> {
    let index = romfs_nca::image_index(image)?;
    let mut buf = vec![0u8; 1 << 20];
    let (mut files, mut bytes) = (0usize, 0u64);
    for (path, dir, at, size) in index {
        if dir {
            continue;
        }
        let mut done = 0u64;
        while done < size {
            if cancelled() {
                return Err(Error::Cancelled);
            }
            let n = ((size - done) as usize).min(buf.len());
            let got = mount.read_image_at(at + done, &mut buf[..n])?;
            if got != n {
                bail!(
                    "{}: {path}: {got} bytes read at +{done}, {n} wanted",
                    image.display()
                );
            }
            done += n as u64;
        }
        files += 1;
        bytes += size;
    }
    Ok((files, bytes))
}

fn remove_image_files(image: &Path) {
    let src = sidecar_path(image);
    for p in [
        image.to_path_buf(),
        src.clone(),
        part(image),
        part(&src),
        stamp_path(image),
    ] {
        let _ = std::fs::remove_file(p);
    }
}

/// `<index>.img.inputs.json`: what an image was made from, and what [`write`] reported for it, so a repeat build with the same DLC keeps it.
fn stamp_path(image: &Path) -> PathBuf {
    let mut s = image.as_os_str().to_owned();
    s.push(".inputs.json");
    PathBuf::from(s)
}

/// The inputs an image depends on: the container (its path and identity), the add-on content, and whether DirectArchive was asked
/// (against which Documents root).
fn stamp_inputs(c: &Chosen, direct: Option<&Path>) -> Option<serde_json::Value> {
    let id = crate::sys::file_identity(&c.container).ok()?;
    Some(serde_json::json!({
        "container": c.container.to_string_lossy(),
        "container_id": id,
        "title_id": c.add_on.title_id,
        "version": c.add_on.version,
        "direct_root": direct.map(|d| d.to_string_lossy().into_owned()),
    }))
}

/// The files of an image as they are now: the image's identity, and its sidecar's when it has one.
fn image_ids(image: &Path, direct: bool) -> Option<serde_json::Value> {
    let img = crate::sys::file_identity(image).ok()?;
    let src = if direct {
        Some(crate::sys::file_identity(&sidecar_path(image)).ok()?)
    } else {
        None
    };
    Some(serde_json::json!({"image": img, "sidecar": src}))
}

/// What an earlier build wrote for `c` at `image`, when its inputs are the same and the image (and sidecar) were not touched since.
fn kept(c: &Chosen, image: &Path, direct: Option<&Path>) -> Option<Written> {
    let text = std::fs::read_to_string(stamp_path(image)).ok()?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    if v.get("inputs")? != &stamp_inputs(c, direct)? {
        return None;
    }
    let was_direct = v.get("direct")?.as_bool()?;
    if v.get("files_on_disk")? != &image_ids(image, was_direct)? {
        return None;
    }
    if crate::image_data::sidecar_of(image).ok()?.is_some() != was_direct {
        return None;
    }
    Some(Written {
        index: c.index,
        title_id: c.add_on.title_id,
        version: c.add_on.version,
        image: image.to_path_buf(),
        direct: was_direct,
        refused: v.get("refused").and_then(|r| r.as_str()).map(str::to_owned),
        files: v.get("files")?.as_u64()? as usize,
        romfs_len: c.add_on.romfs.unwrap_or(0),
        image_len: v.get("image_len")?.as_u64()?,
        ivfc_master: v
            .get("ivfc_master")
            .and_then(|m| m.as_str())
            .map(str::to_owned),
    })
}

/// Records what `w` was made from (a failure only costs the next build a rewrite).
fn stamp(c: &Chosen, w: &Written, direct: Option<&Path>) {
    let (Some(inputs), Some(ids)) = (stamp_inputs(c, direct), image_ids(&w.image, w.direct)) else {
        return;
    };
    let body = serde_json::json!({
        "inputs": inputs,
        "files_on_disk": ids,
        "direct": w.direct,
        "refused": w.refused,
        "files": w.files,
        "image_len": w.image_len,
        "ivfc_master": w.ivfc_master,
    })
    .to_string();
    let _ = hc_core::util::write_atomic(&stamp_path(&w.image), body.as_bytes());
}

fn part(p: &Path) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(".part");
    PathBuf::from(s)
}

/// Writes `aoc/<index>.img` for each chosen DLC.  `direct`: `Some(documents root)` tries a DirectArchive descriptor first (the container must be under that root, and readable by
/// the descriptor's rules); a refusal, or `None`, writes the full image.  Nothing here prunes: see [`prune`].
pub fn write(
    chosen: &[Chosen],
    aoc: &Path,
    keys: &Arc<Keys>,
    direct: Option<&Path>,
    say: &dyn Fn(&str),
    cancelled: &dyn Fn() -> bool,
) -> Result<Vec<Written>> {
    std::fs::create_dir_all(aoc)?;
    let mut out = Vec::new();
    for c in chosen {
        if cancelled() {
            return Err(Error::Cancelled);
        }
        let image = aoc.join(format!("{}.img", c.index));
        let name = name_of(&c.container);
        if let Some(w) = kept(c, &image, direct) {
            say(&format!(
                "dlc: index {}: {} kept ({} from {name}, unchanged since the last build)",
                c.index,
                image.display(),
                if w.direct {
                    "DirectArchive descriptor"
                } else {
                    "full image"
                }
            ));
            out.push(w);
            continue;
        }
        let _ = std::fs::remove_file(stamp_path(&image));
        let romfs_len = c.add_on.romfs.unwrap_or(0);
        // the strong proof first, for a DLC that is cheap to read whole: the IVFC chain of its section, from the title key and the section layout down to the master hash
        let ivfc_master = if romfs_len <= VERIFY_UP_TO {
            let quiet = Options::default();
            let o = Opened::open(&c.container, keys, &quiet)
                .map_err(|e| Error::Msg(format!("{name}: {e}")))?;
            let r = extract::verify_aoc_ivfc(&o, keys, &quiet, c.add_on.title_id)
                .map_err(|e| Error::Msg(format!("DLC {name}: {:016X}: the RomFS does not verify against its IVFC master hash: {e}", c.add_on.title_id)))?;
            Some(hex(&r.master))
        } else {
            say(&format!(
                "dlc: {name}: {:016X}: {romfs_len} bytes of RomFS, not IVFC-verified here (over {VERIFY_UP_TO} bytes)",
                c.add_on.title_id
            ));
            None
        };
        let mut refused = None;
        let mut done = None;
        if let Some(root) = direct {
            let d = DescriptorOptions {
                allow_solid_ncz: false,
                say: None,
                title: None,
            };
            let mut replaced = false;
            match romfs_nca::write_aoc_descriptor(
                root,
                &c.container,
                c.add_on.title_id,
                keys,
                &image,
                &d,
            )
            .and_then(|r| {
                replaced = true;
                // mounted again as the host will: a descriptor that does not serve its files fails now, with the full image left to write
                let m = Mount::open(
                    root,
                    &r.sidecar,
                    keys.clone(),
                    hc_vfs::direct::Config::default(),
                )
                .map_err(|e| Error::Msg(format!("the descriptor does not mount: {e}")))?;
                let (files, bytes) = read_all_cancellable(&m, &image, cancelled)?;
                if bytes > r.identity.len {
                    bail!(
                        "the files read through the mount hold {bytes} bytes, the RomFS has {}",
                        r.identity.len
                    );
                }
                Ok((r, files))
            }) {
                Ok((r, files)) => {
                    say(&format!(
                        "dlc: index {}: DirectArchive descriptor {} ({} files, {} bytes of RomFS left in {name}; image {} bytes, sidecar {} bytes), mounted and read back",
                        c.index,
                        image.display(),
                        files,
                        r.identity.len,
                        r.image_len,
                        r.sidecar_len
                    ));
                    done = Some((true, files, r.image_len));
                }
                Err(Error::Cancelled) => {
                    // If `write_aoc_descriptor` already replaced `&image`, keep the new descriptor in place (its stamp
                    // was removed above so the next build re-verifies/rebuilds it); only clean up unfinished `.part` files.
                    let _ = std::fs::remove_file(part(&image));
                    let _ = std::fs::remove_file(part(&sidecar_path(&image)));
                    return Err(Error::Cancelled);
                }
                Err(e) => {
                    say(&format!(
                        "dlc: index {}: DirectArchive refused, the full image is written instead: {e}",
                        c.index
                    ));
                    refused = Some(e.to_string());
                    if replaced {
                        remove_image_files(&image);
                    } else {
                        let _ = std::fs::remove_file(part(&image));
                        let _ = std::fs::remove_file(part(&sidecar_path(&image)));
                    }
                }
            }
        }
        let (direct_done, files, image_len) = match done {
            Some(x) => x,
            None => {
                // the old image stays until the new one is renamed over it (`write_aoc_image` writes a `.part`)
                let _ = std::fs::remove_file(part(&image));
                let o = ImageOptions {
                    threads: 0,
                    allow_untested_ncz_envelope: false,
                    say: None,
                    cancelled: Some(cancelled),
                    title: None,
                };
                let r = romfs_nca::write_aoc_image(
                    &c.container,
                    c.add_on.title_id,
                    keys.clone(),
                    &image,
                    &o,
                )?;
                // a descriptor left by an earlier build: its sidecar goes with it
                let src = sidecar_path(&image);
                let _ = std::fs::remove_file(part(&src));
                let _ = std::fs::remove_file(&src);
                say(&format!(
                    "dlc: index {}: full image {} ({} files, {} bytes) from {name}",
                    c.index,
                    image.display(),
                    r.files,
                    r.image_len
                ));
                (false, r.files, r.image_len)
            }
        };
        let w = Written {
            index: c.index,
            title_id: c.add_on.title_id,
            version: c.add_on.version,
            image,
            direct: direct_done,
            refused,
            files,
            romfs_len,
            image_len,
            ivfc_master,
        };
        stamp(c, &w, direct);
        out.push(w);
    }
    Ok(out)
}

/// Removes what an earlier build left in `aoc` for an index that is not in `wanted`: `<index>.img`, its sidecar, its stamp, and the `.part` of either.  Other names are left
/// alone.
/// Returns the indices removed.
pub fn prune(aoc: &Path, wanted: &[u32]) -> Vec<u32> {
    let mut gone = Vec::new();
    let Ok(rd) = std::fs::read_dir(aoc) else {
        return gone;
    };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let s = name.strip_suffix(".part").unwrap_or(&name);
        let s = s.strip_suffix(".inputs.json").unwrap_or(s);
        let s = s.strip_suffix(".src").unwrap_or(s);
        let Some(num) = s.strip_suffix(".img") else {
            continue;
        };
        let Ok(index) = num.parse::<u32>() else {
            continue;
        };
        if wanted.contains(&index) {
            continue;
        }
        if std::fs::remove_file(e.path()).is_ok() && !gone.contains(&index) {
            gone.push(index);
        }
    }
    gone.sort_unstable();
    gone
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_base_comes_from_the_nacp_else_from_the_application() {
        let mut nacp = vec![0u8; 0x4000];
        assert_eq!(
            aoc_base(Some(&nacp), 0x0100_1520_0002_2000),
            0x0100_1520_0002_3000
        );
        assert_eq!(aoc_base(None, 0x0100_1520_0002_2000), 0x0100_1520_0002_3000);
        nacp[NACP_AOC_BASE..NACP_AOC_BASE + 8]
            .copy_from_slice(&0x0100_1520_0003_0000u64.to_le_bytes());
        assert_eq!(
            aoc_base(Some(&nacp), 0x0100_1520_0002_2000),
            0x0100_1520_0003_0000
        );
        assert_eq!(
            aoc_base(Some(&[0u8; 8]), 0x0100_1520_0002_2000),
            0x0100_1520_0002_3000
        );
    }

    #[test]
    fn prune_keeps_the_wanted_indices_and_names_it_does_not_own() {
        let d = std::env::temp_dir().join(format!("ibuilder-dlc-prune-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        for n in [
            "1.img",
            "1.img.src",
            "2.img",
            "2.img.src",
            "2.img.part",
            "3.img.src.part",
            "4.img.inputs.json",
            "12.img",
            "12.img.inputs.json",
            "notes.txt",
            "x.img",
            "7.inputs.json",
        ] {
            std::fs::write(d.join(n), b"x").unwrap();
        }
        let gone = prune(&d, &[1, 12]);
        assert_eq!(gone, vec![2, 3, 4]);
        let mut left: Vec<String> = std::fs::read_dir(&d)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(
            left,
            vec![
                "1.img",
                "1.img.src",
                "12.img",
                "12.img.inputs.json",
                "7.inputs.json",
                "notes.txt",
                "x.img"
            ]
        );
        std::fs::remove_dir_all(&d).unwrap();
    }
}
