//! Installed profile packs (`Documents/profile-packs/<title id>/game.tsv`, hc-ota's `install_trusted`): the build that comes next uses the table a publisher the player trusts signed,
//! before the bundle's (C-5.1: packs went to `Documents/games/<id>/`, where no build ever looked).
//!
//! Every stage and boot, the rewriter included, looks for a game's table in `Documents/profile-derived/<id>/` first (`tsv::game_table_dir`). So the pack's table goes there, right
//! after stage 0 derived or picked the game's own, with the memory keys this device measured kept on top (as `ibuilder_profile::derive` keeps them over a bundled table) and the bundle's
//! other tables of the game beside it: the later stages read one folder. [`forget`] takes it all out before the next stage 0, so a pack that was removed leaves nothing.

use crate::chain::extract_title;
use crate::ctx::Ctx;
use crate::tsv::Game;
use crate::util::{is_file, list_names, read_text, write_atomic};
use std::fs;
use std::path::{Path, PathBuf};

/// `Documents/profile-packs` (the name is hc-ota's `trusted::PROFILES_DIR`; the pipeline does not depend on that crate).
pub const PROFILE_PACKS: &str = "profile-packs";
/// In `profile-derived/<id>/`: its `game.tsv` came from a pack; one line per other file this module put there.
const MARKER: &str = "from-pack.txt";
/// Beside it: the table the app had there, when it had one.
const OWN: &str = "game.own.txt";

/// A table the app guessed (`ibuilder_profile::derive`): its memory keys are its own, not corrections of a publisher's.
const PROVISIONAL: &str = "# Provisional game profile";

fn is_device_note(line: &str) -> bool {
    line.starts_with("# heap check") || line.starts_with("# first boot heap")
}

/// `base` with the keys this device adjusted in `device` (each named by a note there: `# heap check (this device): mem_alias 0x...: why`), and those notes.
fn with_device_keys(base: &str, device: &str) -> String {
    let dev = Game::parse(Path::new(""), device);
    let notes: Vec<&str> = device.lines().filter(|l| is_device_note(l)).collect();
    let mut keys: Vec<(&str, String)> = Vec::new();
    for note in &notes {
        if let Some(k) = note
            .split_once(": ")
            .and_then(|(_, rest)| rest.split_whitespace().next())
            && !keys.iter().any(|(have, _)| *have == k)
            && let Ok(v) = dev.get(k)
        {
            keys.push((k, v));
        }
    }
    let mut lines: Vec<String> = base
        .lines()
        .filter(|l| {
            let key = l.split('\t').next().unwrap_or("").trim();
            !is_device_note(l) && !keys.iter().any(|(k, _)| *k == key)
        })
        .map(str::to_string)
        .collect();
    lines.extend(notes.iter().map(|n| n.to_string()));
    lines.extend(keys.iter().map(|(k, v)| format!("{k}\t{v}")));
    lines.join("\n") + "\n"
}

/// Whether `dir` (`profile-derived/<id>`) holds a pack's table.
pub fn placed_in(dir: &Path) -> bool {
    is_file(&dir.join(MARKER))
}

/// Before stage 0: what an earlier build took from a pack leaves the game's derived folder, which is then what it would be without the pack: the table the app had derived, else (this
/// device measured memory keys) the app's own table of the game with them, else nothing.
pub fn forget(ctx: &Ctx, extract: &Path) {
    let main = extract_title(extract).map(|t| format!("{t:016X}"));
    let siblings = crate::assemble::discover_extracted_siblings(extract, main.as_deref());
    for tid in main
        .into_iter()
        .chain(siblings.into_iter().map(|s| s.title_id))
    {
        take_out(ctx, &tid);
    }
}

fn take_out(ctx: &Ctx, tid: &str) {
    let dir = ctx.docs.derived_dir(tid);
    let Ok(marker) = read_text(&dir.join(MARKER)) else {
        return;
    };
    let table = dir.join("game.tsv");
    let placed = read_text(&table).unwrap_or_default();
    let own = read_text(&dir.join(OWN)).ok().or_else(|| {
        let noted = placed.lines().any(is_device_note);
        app_folder(ctx, tid)
            .filter(|_| noted)
            .and_then(|d| read_text(&d.join("game.tsv")).ok())
    });
    match own {
        Some(own) => {
            // a guessed table comes back as it was: what this device measured on the pack's layout is not its
            let own = if own.starts_with(PROVISIONAL) {
                own
            } else {
                with_device_keys(&own, &placed)
            };
            if write_atomic(&table, own.as_bytes()).is_err() {
                return; // no room: the marker and the kept table stay for the next build
            }
        }
        None => {
            let _ = fs::remove_file(&table);
        }
    }
    for name in marker.lines().filter(|n| !n.contains('/')) {
        let _ = fs::remove_file(dir.join(name));
    }
    let _ = fs::remove_file(dir.join(MARKER)); // a build killed before this starts over, with what the pack replaced still there
    let _ = fs::remove_file(dir.join(OWN));
    let _ = fs::remove_dir(&dir); // only when nothing of this device's is in it
}

/// The app's own folder of the game's tables: the bundle's, else the upstream cache's.
fn app_folder(ctx: &Ctx, tid: &str) -> Option<PathBuf> {
    [
        ctx.bundle.join("dm").join("games").join(tid),
        ctx.docs.profiles_cache().join(tid),
    ]
    .into_iter()
    .find(|d| is_file(&d.join("game.tsv")))
}

/// The folder of the table this device's copy of game `tid`'s was made from: the pack's when one is in place, else the app's own. `None` for a table the app guessed.
pub(crate) fn base_table(ctx: &Ctx, tid: &str) -> Option<PathBuf> {
    if placed_in(&ctx.docs.derived_dir(tid)) {
        let d = ctx.docs.root().join(PROFILE_PACKS).join(tid);
        return is_file(&d.join("game.tsv")).then_some(d);
    }
    app_folder(ctx, tid)
}

/// After stage 0: the pack's table of the game (and of each other program of its collection) takes its place in the derived folder, and profile.tsv is rendered from it. A table that
/// does not render is taken out with a red line: the build goes on with the game's own. Returns whether the game's own profile is a pack's: stage 0 may then have failed.
pub fn apply(ctx: &Ctx, extract: &Path) -> bool {
    let Some(tid) = extract_title(extract)
        .map(|t| format!("{t:016X}"))
        .or_else(|| ctx.title_id())
    else {
        return false;
    };
    let siblings = crate::assemble::discover_extracted_siblings(extract, Some(&tid));
    let mut main_done = false;
    for id in std::iter::once(&tid).chain(siblings.iter().map(|s| &s.title_id)) {
        let table = ctx
            .docs
            .root()
            .join(PROFILE_PACKS)
            .join(id)
            .join("game.tsv");
        let Ok(text) = read_text(&table) else {
            continue;
        };
        let g = Game::parse(Path::new(""), &text);
        if !g.get_or("title_id", "").eq_ignore_ascii_case(id) || g.get("modules").is_err() {
            ctx.log(&format!(
                "profile pack: [RED] {} is not a table of {id}: not used",
                table.display()
            ));
            continue;
        }
        let dir = ctx.docs.derived_dir(id);
        let done = place(ctx, id, &dir, &text)
            .map_err(|e| e.to_string())
            .and_then(|()| {
                if *id == tid {
                    crate::profile::render_profile(ctx, &dir, id)
                } else {
                    Ok(()) // the host reads a sibling's table itself
                }
            });
        match done {
            Ok(()) => {
                main_done |= *id == tid;
                ctx.log(&format!(
                    "profile pack: {id} uses the table of an installed pack ({}), not the app's own",
                    table.display()
                ));
            }
            Err(e) => {
                ctx.log(&format!(
                    "profile pack: [RED] the table {} cannot be used ({e}): the app's own is",
                    table.display()
                ));
                take_out(ctx, id);
                if *id == tid
                    && let Err(e) = crate::profile::render_profile(ctx, &dir, id)
                {
                    ctx.log(&format!(
                        "profile: [RED] profile.tsv could not be rendered again: {e}"
                    ));
                }
            }
        }
    }
    main_done
}

/// The pack's table in `dir`, with this device's memory keys; what it replaces is kept beside it ([`OWN`]) for [`take_out`]. Not a guessed table's keys: they correct a layout the pack
/// does not have (a first boot heap block of a game whose own table asks for another could not even be reserved).
fn place(ctx: &Ctx, tid: &str, dir: &Path, text: &str) -> std::io::Result<()> {
    let table = dir.join("game.tsv");
    let before = read_text(&table).ok();
    fs::create_dir_all(dir)?;
    // before the marker: `take_out` removes a marked folder's table when nothing says what it replaced
    if let Some(own) = &before {
        write_atomic(&dir.join(OWN), own.as_bytes())?;
    } else {
        let _ = fs::remove_file(dir.join(OWN)); // left by a build killed in `take_out`: not what this pack replaces
    }
    copy_tables(ctx, tid, dir)?;
    let device = before.filter(|t| !t.starts_with(PROVISIONAL));
    let new = with_device_keys(text, device.as_deref().unwrap_or(""));
    write_atomic(&table, new.as_bytes())
}

/// The game's other tables (the shader build's inputs, the seed list) from the bundle's folder, or the upstream cache's: the stages look for them beside the `game.tsv` they found. A file
/// the derived folder has of its own is kept, and the RomFS defaults are left where they are (`romfs_defaults::defaults_dir` looks in every folder). The marker is written first: a
/// build killed here still finds what to take out.
fn copy_tables(ctx: &Ctx, tid: &str, dir: &Path) -> std::io::Result<()> {
    let own = app_folder(ctx, tid);
    let names: Vec<String> = own
        .iter()
        .flat_map(|d| list_names(d))
        .filter(|n| {
            [".tsv", ".json", ".gz"].iter().any(|e| n.ends_with(e))
                && n != "game.tsv"
                && !n.ends_with("_defaults.tsv")
                && !dir.join(n).exists()
        })
        .collect();
    write_atomic(
        &dir.join(MARKER),
        names
            .iter()
            .map(|n| format!("{n}\n"))
            .collect::<String>()
            .as_bytes(),
    )?;
    for n in &names {
        if let Some(d) = &own
            && is_file(&d.join(n))
        {
            fs::copy(d.join(n), dir.join(n))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::MockProfile;
    use crate::testutil::{TempDir, write};
    use std::sync::Arc;

    const TID: &str = "0100DFA027504000";

    struct NoRender;
    impl crate::adapters::ProfileDeriver for NoRender {
        fn derive(&self, _: &crate::ctx::View<'_>) -> crate::error::Result<PathBuf> {
            Err(crate::error::PipelineError::failed("no derive"))
        }
        fn render(&self, _: &crate::ctx::View<'_>, _: &str, _: &Path) -> crate::error::Result<()> {
            Err(crate::error::PipelineError::failed("bad row"))
        }
    }

    /// C-5.1: the pack's table is the one every stage finds, with the bundle's other tables and this device's memory keys; without the pack nothing of it is left.
    #[test]
    fn an_installed_pack_is_read_before_the_bundle_and_leaves_with_it() {
        let d = TempDir::new("profile-pack");
        let (docs, bundle) = (d.join("Documents"), d.join("app"));
        let own = bundle.join("dm/games").join(TID);
        write(
            own.join("game.tsv"),
            format!("title_id\t{TID}\nmodules\tmain\n"),
        );
        write(own.join("bf_want.tsv"), "want\n");
        write(own.join("json_defaults.tsv"), "rule\n");
        let pack = docs.join(PROFILE_PACKS).join(TID).join("game.tsv");
        let packed = format!("title_id\t{TID}\nmodules\tmain sdk\nmem_alias\t0x1\ngraphics\tnvn\n");
        write(&pack, &packed);
        let extract = docs.join("extract");
        write(
            extract.join("RomFS.img.id"),
            format!(r#"{{"title": "{TID}"}}"#),
        );
        write(docs.join("profile.tsv"), format!("title_id\t{TID}\n"));
        let mut ctx = Ctx::builder(&docs).bundle(&bundle).build();
        ctx.cfg
            .set("profile", docs.join("profile.tsv").to_string_lossy());
        ctx.adapters.profile = Arc::new(MockProfile::new(TID, "main"));
        let derived = ctx.docs.derived_dir(TID);
        let table = |c: &Ctx| crate::profile::table_dir(c, TID).unwrap();
        assert_eq!(table(&ctx), own);

        apply(&ctx, &extract);
        assert_eq!(table(&ctx), derived);
        assert_eq!(
            crate::profile::profile_modules(&ctx).as_deref(),
            Some("main sdk")
        );
        assert!(derived.join("bf_want.tsv").is_file());
        assert!(!derived.join("json_defaults.tsv").exists());
        assert!(
            read_text(&docs.join("profile.tsv"))
                .unwrap()
                .contains("rendered again")
        );

        // the heap check of a boot, then a rebuild with a corrected pack: its rows, this device's key
        let note = "# heap check (this device): mem_alias 0x40000000: the game asked";
        write(
            derived.join("game.tsv"),
            format!(
                "{}{note}\n",
                packed.replace("mem_alias\t0x1", "mem_alias\t0x40000000")
            ),
        );
        write(&pack, packed.replace("main sdk", "main subsdk0 sdk"));
        forget(&ctx, &extract);
        assert!(!derived.join("bf_want.tsv").exists());
        apply(&ctx, &extract);
        let t = read_text(&derived.join("game.tsv")).unwrap();
        let g = Game::parse(&derived, &t);
        assert_eq!(g.get("modules").unwrap(), "main subsdk0 sdk");
        assert_eq!(g.get("mem_alias").unwrap(), "0x40000000");
        assert!(t.contains(note), "{t}");

        // the player deleted the pack, on a device that measured nothing
        fs::remove_dir_all(&derived).unwrap();
        apply(&ctx, &extract);
        assert_eq!(table(&ctx), derived);
        fs::remove_dir_all(docs.join(PROFILE_PACKS)).unwrap();
        forget(&ctx, &extract);
        apply(&ctx, &extract);
        assert_eq!(table(&ctx), own);
        assert!(!derived.exists());

        // a kept table left alone by a build killed while it took a pack out: a pack that replaces nothing does not bring it back
        write(derived.join(OWN), "modules\tstale\n");
        apply(&ctx, &extract); // no pack: nothing is placed
        write(&pack, &packed);
        apply(&ctx, &extract);
        assert!(!derived.join(OWN).exists());
        fs::remove_dir_all(docs.join(PROFILE_PACKS)).unwrap();
        forget(&ctx, &extract);
        assert_eq!(table(&ctx), own);
        assert!(!derived.exists());

        // removed after a heap check: the app's own table with this device's key, as a build without packs leaves it; the orphan check leaves a placed table alone
        write(&pack, &packed);
        apply(&ctx, &extract);
        write(&pack, read_text(&own.join("game.tsv")).unwrap());
        forget(&ctx, &extract);
        apply(&ctx, &extract);
        assert!(!crate::profile::prune_orphan_derived_table(&ctx));
        let t = read_text(&derived.join("game.tsv")).unwrap();
        write(
            derived.join("game.tsv"),
            format!("{t}{note}\nmem_alias\t0x40000000\n"),
        );
        fs::remove_dir_all(docs.join(PROFILE_PACKS)).unwrap();
        forget(&ctx, &extract);
        assert_eq!(list_names(&derived), ["game.tsv"]);
        let g = Game::load(&derived).unwrap();
        assert_eq!(g.get("modules").unwrap(), "main");
        assert_eq!(g.get("mem_alias").unwrap(), "0x40000000");

        // a game the app has no table of: the provisional one it derived comes back
        fs::remove_dir_all(&own).unwrap();
        let provisional = format!("# Provisional game profile\ntitle_id\t{TID}\nmodules\tmain\n");
        write(derived.join("game.tsv"), &provisional);
        write(&pack, &packed);
        assert!(apply(&ctx, &extract));
        assert!(
            !read_text(&derived.join("game.tsv"))
                .unwrap()
                .contains("Provisional")
        );
        fs::remove_dir_all(docs.join(PROFILE_PACKS)).unwrap();
        forget(&ctx, &extract);
        assert_eq!(read_text(&derived.join("game.tsv")).unwrap(), provisional);
        assert_eq!(list_names(&derived), ["game.tsv"]);

        // the same after a first boot with it: the memory it was given is not the pack's, and it comes back whole
        let booted = format!(
            "{provisional}mem_alias\t0x50000000\n# first boot heap (this device): mem_alias 0x50000000: main sets a heap\n"
        );
        write(derived.join("game.tsv"), &booted);
        write(&pack, &packed);
        assert!(apply(&ctx, &extract));
        assert_eq!(read_text(&derived.join("game.tsv")).unwrap(), packed);
        fs::remove_dir_all(docs.join(PROFILE_PACKS)).unwrap();
        forget(&ctx, &extract);
        assert_eq!(read_text(&derived.join("game.tsv")).unwrap(), booted);

        // a table that does not render: nothing of the pack stays
        fs::remove_dir_all(&derived).unwrap();
        ctx.adapters.profile = Arc::new(NoRender);
        write(&pack, &packed);
        assert!(!apply(&ctx, &extract));
        assert!(!derived.exists());
        write(
            own.join("game.tsv"),
            format!("title_id\t{TID}\nmodules\tmain\n"),
        );

        // a table that is not this game's is not used
        write(&pack, "title_id\t0100000000000001\nmodules\tmain\n");
        apply(&ctx, &extract);
        assert_eq!(table(&ctx), own);
    }
}
