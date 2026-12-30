//! A `.nup`'s cover before any build: the icon of the application's package and its title ID, read from the container's HEAD only (a container is NOT
//! encrypted): the superblock, the table of contents (15 MB for the largest seen), the application package's meta block and the `main.npdm` of each package. No
//! game file, no zstd frame of the content.
//!
//! The icon is chosen by the very function the build uses to write `icon.jpg` (`extract::choose_icon`), in the application package (`extract::app_package`);
//! when that one carries none, in the package the build writes from (`extract::control_meta`, `newest_version` / `package_of`).
//!
//! Never panics on a damaged or truncated head: every length and offset is bounds-checked by [`Nup::from_source`], and the meta block and the NPDMs are refused
//! above a size no real container has.

use crate::error::{Result, bail};
use crate::extract::{app_package, choose_icon, control_meta, newest_version, package_of};
use crate::io::{FileSource, ReadAt};
use crate::nup::{NO_DIR, Nup};
use crate::scan::{Scan, program_id, scan};
use std::path::Path;

/// The largest meta block read. The control data of a game with an icon in every language is under a megabyte; a header that claims more is damaged, and a damaged length must not
/// become an allocation (on an iPhone the process is killed for its memory, not told).
pub const META_MAX: u32 = 32 << 20;

/// The largest `main.npdm` read to name the title (the real one is 1,828 bytes).
const NPDM_MAX: u64 = 1 << 20;

/// TLV type 1 of a package's meta block: the NPDM (the real container's base package carries it, 1,828 bytes).
const T_NPDM: u16 = 1;

/// What the head of a `.nup` says about its cover.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppIcon {
    /// The image bytes `control()` would write to `icon.jpg` for this package; None when the package carries none (the real Ocarina container does not: its base package's meta has
    /// the NPDM and three small records, no NACP and no icon).
    pub icon: Option<Vec<u8>>,
    /// The title ID the build names the game by (the program ID of the program it packs, `scan`'s answer); when `scan` refuses the container, the program ID in the package's own
    /// NPDM record; None when neither can be read.
    pub title_id: Option<u64>,
    /// The package the icon was read from, as the build prints it (`Game.nup (base)`).
    pub package: String,
}

/// The cover of the `.nup` at `path`: [`application_icon_from`] on the file.
pub fn application_icon(path: &Path) -> Result<AppIcon> {
    let src = FileSource::open(path)
        .map_err(|e| crate::Error::Msg(format!("{}: {e}", path.display())))?;
    application_icon_from(Box::new(src), path)
}

/// The cover of a container read through `src` (a counting reader in the tests; `path` is only a name for the messages).
pub fn application_icon_from(src: Box<dyn ReadAt>, path: &Path) -> Result<AppIcon> {
    let n = Nup::from_source(src, path)?;
    icon_of(&n)
}

/// The cover of an opened container.
pub fn icon_of(n: &Nup) -> Result<AppIcon> {
    let k = app_package(n);
    if k.meta_size > META_MAX {
        bail!(
            "{}: the meta block of {} is {} bytes (implausible, a damaged file?)",
            n.path.display(),
            k.name,
            k.meta_size
        );
    }
    let meta = n.meta(k)?;
    // `scan` is the build's own answer; it reads each package's NPDM, so it is asked only when none of them claims a size no real NPDM has
    let sc = if npdms_are_small(n) {
        scan(n, None).ok()
    } else {
        None
    };
    // the application package's own icon (as before); when it carries none, what the build writes to icon.jpg: the package it packs by default (the newest update), its records
    // over the base's when there is no base (a meta block of an implausible size is skipped)
    let mut icon = choose_icon(&meta);
    let mut package = k.name.clone();
    if icon.is_none()
        && let Some(ki) = sc.as_ref().and_then(|s| package_of(s, newest_version(s)))
    {
        let built = &n.packages[ki];
        let fallback = if sc.as_ref().is_some_and(|s| s.base.is_none()) {
            Some(k)
        } else {
            None
        };
        if built.meta_size <= META_MAX {
            icon = choose_icon(&control_meta(n, built, fallback)?);
            if icon.is_some() {
                package = built.name.clone();
            }
        }
    }
    let title_id = sc.map(|sc| named(&sc, bundled_program_of)).or_else(|| {
        meta.iter()
            .find(|(t, _)| *t == T_NPDM)
            .and_then(|(_, b)| program_id(b, "meta").ok())
    });
    Ok(AppIcon {
        icon,
        title_id,
        package,
    })
}

/// Every `exefs/main.npdm` of the container is of a plausible size (a damaged file record must not make `scan` read gigabytes to name a title).
fn npdms_are_small(n: &Nup) -> bool {
    n.packages.iter().all(|k| {
        k.exefs == NO_DIR
            || n.child(k.exefs, b"main.npdm")
                .is_none_or(|i| n.file_size(i) <= NPDM_MAX)
    })
}

/// The program the build names a container's game by: the one `scan` picks, unless that program's profile says the game starts in another program
/// the container holds (`program_of`, `extract_application`): a card named otherwise would not be the game the build makes.
fn named(sc: &Scan, program_of: impl Fn(u64) -> Option<u64>) -> u64 {
    program_of(sc.program_id)
        .filter(|first| sc.siblings.values().any(|s| s.program_id == *first))
        .unwrap_or(sc.program_id)
}

/// `program_of` in the game tables of the app that runs (`dm/games/<id>/game.tsv` beside its executable, as an iOS bundle holds them)
fn bundled_program_of(pid: u64) -> Option<u64> {
    let exe = std::env::current_exe().ok()?;
    program_of_in(exe.parent()?, pid)
}

fn program_of_in(bundle: &Path, pid: u64) -> Option<u64> {
    let table = bundle
        .join("dm/games")
        .join(format!("{pid:016X}"))
        .join("game.tsv");
    let text = std::fs::read_to_string(table).ok()?;
    let value = text.lines().find_map(|l| l.strip_prefix("program_of\t"))?;
    u64::from_str_radix(value.trim(), 16).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::Sibling;

    #[test]
    fn a_program_the_game_does_not_start_in_is_named_by_the_one_it_does() {
        let (first, tv) = (0x0100_9650_1733_8000u64, 0x0400_9650_1733_8001u64);
        let dir = std::env::temp_dir().join(format!("ibuilder-nup-named-{}", std::process::id()));
        let table = dir.join(format!("dm/games/{tv:016X}"));
        std::fs::create_dir_all(&table).unwrap();
        std::fs::write(
            table.join("game.tsv"),
            format!("title_id\t{tv:016X}\nprogram_of\t{first:016X}\n"),
        )
        .unwrap();
        let mut sc = Scan {
            application: first,
            program_id: tv,
            aoc_base: first + 0x1000,
            base: Some(0),
            versions: Default::default(),
            dlc: Default::default(),
            siblings: Default::default(),
            multi_program: false,
            apart: Default::default(),
        };
        // alone in its container, it keeps its own name
        assert_eq!(named(&sc, |p| program_of_in(&dir, p)), tv);
        sc.siblings.insert(
            0,
            Sibling {
                program_id: first,
                base: Some(1),
                updates: Default::default(),
            },
        );
        assert_eq!(named(&sc, |p| program_of_in(&dir, p)), first);
        assert_eq!(program_of_in(&dir, first), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
