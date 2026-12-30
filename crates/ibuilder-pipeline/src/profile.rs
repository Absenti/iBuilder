//! A game's runtime profile and address space around the stage workers: the modules the profile loads, the first-boot heap (`presize_heap`), the heap check
//! done by the last boot (`apply_heap_check`), the alias region (`set_alias_size`), the save, temp and font folders, the pipeline prewarm's share before the
//! first frame, the previous build's leftovers and the game's name and icon.

use crate::ctx::Ctx;
use crate::tsv::{Game, game_table_dir, last_guest_run, profile_hex, table_int};
use crate::util::{
    GIB, folder_bytes, is_dir, is_file, list_names, parse_int0, read_text, rmtree, round_up,
    write_atomic,
};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// The Switch's application pool in the default memory mode (what the host logs as `pool`).
pub const APP_POOL_DEFAULT: i128 = 0xcd50_0000;
pub const ALIAS_TARGET: i128 = 48 << 30;
pub const ALIAS_MARGIN: i128 = 12 << 30;
/// `HEAP_CHECK_STDALLOC` in `profile_guess.py`: a starting point, not a measured minimum.
pub const HEAP_CHECK_STDALLOC: i128 = 0x4000_0000;

/// `game_table_dir` for this run's game.
pub fn table_dir(ctx: &Ctx, tid: &str) -> Option<PathBuf> {
    game_table_dir(&ctx.docs.profile_derived(), &ctx.bundle, tid)
}

/// The profile of the program that starts: `DM_PROFILE` (`boot::set_programs_env`: another program of a collection), else the config's.
pub fn active_profile(ctx: &Ctx) -> PathBuf {
    ctx.env
        .get("DM_PROFILE")
        .filter(|v| !v.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(ctx.cfg.get_or("profile", "")))
}

/// The system resource a profile gives its game (0: no virtual address memory): 32 MB without the row, as the engine reads it (`DM_GAME_SYS_RESOURCE`, game.py).
pub fn sys_resource(profile: &str) -> i128 {
    table_int(profile, "sys_resource", 0x200_0000)
}

/// `profile_modules`: the modules the game's profile loads (its `modules` row), or `None`: the config's `modules` was a fixed "main subsdk0 sdk" for every game,
/// while the engine's profile drops a module the game does not use and adds subsdk1.. or NRO-driven ones.
pub fn profile_modules(ctx: &Ctx) -> Option<String> {
    let tid = ctx.title_id()?;
    let d = table_dir(ctx, &tid)?;
    let text = read_text(&d.join("game.tsv")).ok()?;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("modules\t") {
            let mods: Vec<&str> = rest
                .split('#')
                .next()
                .unwrap_or("")
                .split_whitespace()
                .collect();
            return if mods.is_empty() {
                None
            } else {
                Some(mods.join(" "))
            };
        }
    }
    None
}

/// `profile_modules` for the version whose modules are in `dir` (an ExeFS, or a build's `flat/`). A game's versions may differ in modules, and the `modules` row lists those of
/// all of them: Mario Kart 8 Deluxe 1.0.0 has subsdk1 to subsdk4, its updates do not. When `dir` holds exactly the modules of one `build` row, they are the list (in the
/// `modules` row's order, like the engine's `build_modules`); anything else keeps the whole row, so a module that is really missing is still reported.
pub fn profile_modules_in(ctx: &Ctx, dir: &Path) -> Option<String> {
    // a list made for a version the table was not brought up on stands as it is, one of its modules missing from `dir` included
    if let Some(fitted) = ctx
        .cfg
        .get("profile")
        .zip(ctx.title_id())
        .and_then(|(p, tid)| fitted_modules(Path::new(p), &tid))
    {
        return Some(fitted);
    }
    let all = profile_modules(ctx)?;
    let text = read_text(&table_dir(ctx, &ctx.title_id()?)?.join("game.tsv")).ok()?;
    Some(version_modules(&text, &all, |m| {
        is_file(&dir.join(m)) || is_file(&dir.join(format!("{m}.fixups.tsv")))
    }))
}

/// The note a profile.tsv carries above its `modules` row when stage 0 made that list for the version it read, one the game's table was not brought up on
/// (`ibuilder_profile::derive`).  The boot and a re-assembly read it there: the table's own row still lists what this version does not ship.
pub const FITTED_MODULES_NOTE: &str = "# the modules of this version, not the table's list:";

/// The `modules` row of `profile` when it is title `tid`'s and carries [`FITTED_MODULES_NOTE`].
fn fitted_modules(profile: &Path, tid: &str) -> Option<String> {
    let text = read_text(profile).ok()?;
    let row = |key: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(key)?.strip_prefix('\t'))
            .map(str::trim)
    };
    (text.lines().any(|l| l == FITTED_MODULES_NOTE) && row("title_id")?.eq_ignore_ascii_case(tid))
        .then(|| row("modules").map(str::to_string))?
}

/// `profile` (a rendered profile.tsv) with `modules` as its `modules` row, under [`FITTED_MODULES_NOTE`].
pub fn with_fitted_modules(profile: &str, modules: &str) -> String {
    profile
        .lines()
        .filter(|l| *l != FITTED_MODULES_NOTE)
        .map(|l| {
            if l.starts_with("modules\t") {
                format!("{FITTED_MODULES_NOTE}\nmodules\t{modules}\n")
            } else {
                format!("{l}\n")
            }
        })
        .collect()
}

fn version_modules(game_tsv: &str, all: &str, present: impl Fn(&str) -> bool) -> String {
    let here: Vec<&str> = all.split_whitespace().filter(|m| present(m)).collect();
    let a_version = game_tsv
        .lines()
        .filter_map(|l| l.strip_prefix("build\t"))
        .any(|row| {
            let named: Vec<&str> = row
                .split('\t')
                .skip(2)
                .filter_map(|c| Some(c.trim().split_once('=')?.0))
                .filter(|k| all.split_whitespace().any(|m| m == *k))
                .collect();
            here.contains(&"main")
                && named.len() == here.len()
                && here.iter().all(|m| named.contains(m))
        });
    if a_version {
        here.join(" ")
    } else {
        all.to_string()
    }
}

// ---- the engine's heap check (dm/games/profile_guess.py) ------------------------------------------------------------------------------------

/// `profile_guess.heap_signals(log, g)`: `{key: (value, reason)}` from a heap-check run's host log (hle_svc.c SetHeapSize); `g` is the profile the run used.
/// `Err` is the KeyError Python raised for a table without `mem_reserve` / `mem_stack` / `mem_alias` / `app_pool`.
pub fn heap_signals(log: &str, g: &Game) -> Result<BTreeMap<String, (String, String)>, String> {
    let mut out = BTreeMap::new();
    if let Some(maxreq) = refused_heap(log, g.int_or("app_pool", "0")?) {
        let reserve = g.int("mem_reserve")?;
        let stack = g.int("mem_stack")?;
        let heap = round_up(maxreq, 0x800_0000);
        let alias = reserve - 0x1000_0000 - stack - heap;
        let gb = maxreq as f64 / GIB as f64;
        if alias >= 0x4000_0000 {
            out.insert(
                "mem_alias".to_string(),
                (
                    format!("{alias:#x}"),
                    format!(
                        "the game asked for a {gb:.2} GB heap: a {:.3} GB heap region",
                        heap as f64 / GIB as f64
                    ),
                ),
            );
        } else {
            // not even 1 GB left for the alias region: the block grows around the alias region the profile has (at least 1 GB), which mem_reserve alone leaves as it
            // is, so the heap region gets the whole request (Ocarina of Time, issue #1361)
            let keep = g.int("mem_alias")?.max(0x4000_0000);
            out.insert(
                "mem_reserve".to_string(),
                (
                    format!("{:#x}", 0x1000_0000 + keep + stack + heap),
                    format!("the game asked for a {gb:.2} GB heap"),
                ),
            );
        }
    }
    // the region the run had, not the profile's: `set_alias_size` gives a boot up to 48 GB where the profile says 4.375, and 12 GB used of 48 is not a full region
    // (Pokémon Violet: capped to 1 GB after a good boot, the next one crashed on a pool with no storage)
    let profile_gb = g.int("mem_alias")? as f64 / GIB as f64;
    let full = find_alias_tops(log)
        .into_iter()
        .map(|(top, region)| (top, region.unwrap_or(profile_gb)))
        .filter(|(top, region)| *top > region - 0.25)
        .max_by(|a, b| a.0.total_cmp(&b.0));
    if !log.contains("SetHeapSize OOM")
        && !log.contains("[mem] heap ")
        && g.int_or("sys_resource", "0")? != 0
        && let Some((tmax, alias_gb)) = full
        && g.int("app_pool")? > HEAP_CHECK_STDALLOC
        && g.int_or("stdalloc_cap", "0")? == 0
    {
        out.insert(
            "stdalloc_cap".to_string(),
            (
                format!("{HEAP_CHECK_STDALLOC:#x}"),
                format!(
                    "no heap set and the alias region used up to +{tmax:.2} GB of {alias_gb:.2} GB in the heap check: 1 GB of address space for StandardAllocator, so its region leaves the game room for its own, while the pool the game reads as its memory stays the hardware's"
                ),
            ),
        );
    }
    Ok(out)
}

/// The largest heap a run's log shows refused for want of room. Not one above the game's memory `pool` (0: not known): the console refuses it too (Tropical
/// Freeze and Metroid Prime Remastered search their heap up to 6 GB). Nor one the game got over, with a later heap of half of it at least.
fn refused_heap(log: &str, pool: i128) -> Option<i128> {
    let mut refused: Vec<i128> = Vec::new();
    for line in log.lines() {
        refused.extend(
            find_hex_after(line, "SetHeapSize OOM: req 0x")
                .into_iter()
                .filter(|r| pool == 0 || *r <= pool),
        );
        if let Some((_, r)) = line.split_once("[mem] heap ")
            && let Ok(set) = leading_number(r).parse::<f64>()
        {
            refused.retain(|r| set * 2.0 * (GIB as f64) < *r as f64);
        }
    }
    refused.into_iter().max()
}

/// The note `presize_heap` leaves above the alias region it made smaller.
const PRESIZED_ALIAS: &str = "# first boot heap (this device): mem_alias ";
/// The heap region of a provisional profile with virtual address memory (guess.rs): what a game that sets no heap is left.
const SMALLEST_HEAP: i128 = 0x800_0000;

/// The way back from [`presize_heap`]: a game whose `main` only MAY set a heap got the whole pool as heap region, out of the alias region; Dying Light sets
/// none and died at every boot on the alias region left. `(mem_alias, why)` when such a boot crashed or ran past its alias region with room to spare in the
/// heap region. Once only: after a `heap check` note the split follows what the game asked for.
fn spare_heap(run: &str, table: &str) -> Option<(String, String)> {
    let checked = "# heap check (this device): mem_alias ";
    if !table.lines().any(|l| l.starts_with(PRESIZED_ALIAS))
        || table.lines().any(|l| l.starts_with(checked))
        || table_int(table, "sys_resource", 0) == 0
        || run.contains("SetHeapSize OOM")
    {
        return None;
    }
    let alias = table_int(table, "mem_alias", 0);
    let room = table_int(table, "mem_reserve", 0)
        - 0x1000_0000
        - table_int(table, "mem_stack", 0x1000_0000);
    // the split the boot had is this one, not a larger alias region (`set_alias_size`) nor an earlier table's
    if alias == 0 || run.lines().find_map(guest_as_alias) != Some(alias) {
        return None;
    }
    let past = run.contains("exceeded backed alias region");
    if !past && !run.contains("[dm] CRASH sig=") && !run.contains("[dm] FATAL") {
        return None;
    }
    let set = run
        .split("[mem] heap ")
        .skip(1)
        .filter_map(|r| leading_number(r).parse::<f64>().ok())
        .fold(0.0, f64::max);
    // the line has two decimals: half a unit more, then whole 128 MB as everywhere here
    let heap = match set {
        0.0 => SMALLEST_HEAP,
        v => round_up(((v + 0.005) * GIB as f64) as i128, 0x800_0000),
    };
    if room - heap < alias + 0x1000_0000 {
        return None;
    }
    let gb = |v: i128| v as f64 / GIB as f64;
    Some((
        format!("{:#x}", room - heap),
        format!(
            "the last boot {} with a {:.2} GB alias region and {} of its {:.2} GB heap region: {:.2} GB of it goes back to the alias region",
            if past {
                "ran past its memory"
            } else {
                "crashed"
            },
            gb(alias),
            if set == 0.0 {
                "used nothing".to_string()
            } else {
                format!("set {set:.2} GB")
            },
            gb(room - alias),
            gb(room - heap - alias)
        ),
    ))
}

/// `profile_guess.depth_signal(log, g)`: `{'depth_mode': (value, reason)}` when a check boot's host log shows the game setting a depth mode the profile does not
/// say. Only the game's own calls count (the last `[nvn] depth mode near=` one). No call means unknown, not GL.
pub fn depth_signal(log: &str, g: &Game) -> BTreeMap<String, (String, String)> {
    let mut out = BTreeMap::new();
    const P: &str = "[nvn] depth mode near=";
    let mut last: Option<&str> = None;
    let mut from = 0;
    while let Some(i) = log[from..].find(P) {
        let s = from + i + P.len();
        let rest = &log[s..];
        let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_' || c == b'-';
        if rest.starts_with('0') && !rest.as_bytes().get(1).map(|c| word(*c)).unwrap_or(false) {
            last = Some("0");
        } else if rest.starts_with("-w")
            && !rest.as_bytes().get(2).map(|c| word(*c)).unwrap_or(false)
        {
            last = Some("-w");
        }
        from = s;
    }
    let Some(last) = last else { return out };
    let seen = if last == "0" { "zero" } else { "gl" };
    if seen == g.get_or("depth_mode", "gl") {
        return out;
    }
    out.insert(
        "depth_mode".to_string(),
        (
            seen.to_string(),
            format!(
                "the game calls nvnDeviceSetDepthMode with near = {} in the check boot: the pipeline bases made before it runs are made for that mode",
                if seen == "zero" { "0" } else { "-w" }
            ),
        ),
    );
    out
}

/// every `<prefix><hex digits>` (lower-case) in `log`
fn find_hex_after(log: &str, prefix: &str) -> Vec<i128> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(i) = log[from..].find(prefix) {
        let s = from + i + prefix.len();
        let digits: String = log[s..]
            .chars()
            .take_while(|c| c.is_ascii_digit() || ('a'..='f').contains(c))
            .collect();
        if !digits.is_empty()
            && let Ok(v) = i128::from_str_radix(&digits, 16)
        {
            out.push(v);
        }
        from = s;
    }
    out
}

/// every `[mem] alias region mapped up to +<n.n> GB (alias region <n.n> GB)`: the top, and the size of the region that run had (`None` when the line does not say)
fn find_alias_tops(log: &str) -> Vec<(f64, Option<f64>)> {
    const P: &str = "[mem] alias region mapped up to +";
    const R: &str = " GB (alias region ";
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(i) = log[from..].find(P) {
        let s = from + i + P.len();
        let num = leading_number(&log[s..]);
        let rest = &log[s + num.len()..];
        if rest.starts_with(" GB")
            && let Ok(v) = num.parse::<f64>()
        {
            let region = rest
                .strip_prefix(R)
                .and_then(|r| leading_number(r).parse::<f64>().ok());
            out.push((v, region));
        }
        from = s;
    }
    out
}

/// the digits and dots `s` starts with
fn leading_number(s: &str) -> &str {
    let end = s
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(s.len());
    &s[..end]
}

const STDALLOC_NOTE: &str = "# heap check (this device): stdalloc_cap ";

/// What a `stdalloc_cap` note says it compared: (used up to, size of the region), in GB.
fn cap_note_sizes(note: &str) -> Option<(f64, f64)> {
    let (_, rest) = note.split_once("the alias region used up to +")?;
    let top = leading_number(rest);
    let region = leading_number(rest[top.len()..].strip_prefix(" GB of ")?);
    Some((top.parse().ok()?, region.parse().ok()?))
}

/// Takes back a 1 GB `stdalloc_cap` that the heap check of versions up to 0.2.4 set by comparing a run with the wrong alias region. Only the value the heap
/// check itself wrote goes, with its note: a cap from the game's table or set by hand stays, and one still needed comes back with the next run that fills its
/// region. True when it went.
fn drop_mistaken_stdalloc_cap(ctx: &Ctx, tid: &str, run: &str) -> bool {
    let pdir = ctx.docs.derived_dir(tid);
    let gtsv = pdir.join("game.tsv");
    let Ok(text) = read_text(&gtsv) else {
        return false;
    };
    let notes: Vec<&str> = text
        .lines()
        .filter(|l| l.starts_with(STDALLOC_NOTE))
        .collect();
    let is_row = |l: &str| l.split('\t').next().unwrap_or("").trim() == "stdalloc_cap";
    if notes.is_empty() {
        return false;
    }
    let Ok(g) = Game::load(&pdir) else {
        return false;
    };
    if g.int_or("stdalloc_cap", "0") != Ok(HEAP_CHECK_STDALLOC) {
        return false;
    }
    let had = find_alias_tops(run)
        .iter()
        .filter_map(|(_, region)| *region)
        .fold(0.0, f64::max);
    let mistaken = notes
        .iter()
        .filter_map(|n| cap_note_sizes(n))
        .any(|(top, region)| top > region || had > region + 0.25);
    if !mistaken {
        return false;
    }
    let kept: Vec<&str> = text
        .lines()
        .filter(|l| !l.starts_with(STDALLOC_NOTE) && !is_row(l))
        .collect();
    if !put_table(ctx, &pdir, tid, &text, &kept, "stdalloc_cap") {
        return false;
    }
    ctx.log("heap check: stdalloc_cap 0x40000000 removed: an earlier check set it by mistake (it compared the run with the profile's alias region, not the larger one the run had)");
    true
}

/// Writes `lines` in place of this device's table `before` and renders the profile again; true when both went. `what`: the key taken back.
fn put_table(ctx: &Ctx, pdir: &Path, tid: &str, before: &str, lines: &[&str], what: &str) -> bool {
    let gtsv = pdir.join("game.tsv");
    if let Err(e) = write_atomic(&gtsv, (lines.join("\n") + "\n").as_bytes()) {
        ctx.log(&format!(
            "heap check: [RED] could not write {}: {e}",
            gtsv.display()
        ));
        return false;
    }
    if let Err(e) = render_profile(ctx, pdir, tid) {
        // the table goes back as it was, so the next boot tries again: without its note nothing would
        let back = write_atomic(&gtsv, before.as_bytes());
        ctx.log(&format!(
            "heap check: [RED] the profile could not be rendered without its {what}: {e}{}",
            if back.is_ok() {
                ""
            } else {
                "; [RED] the table could not be put back"
            }
        ));
        return false;
    }
    true
}

/// Takes back a heap region the heap check made for a request above the game's memory pool (versions up to 0.2.6, see [`refused_heap`]): it reserved about 6 GB
/// of addresses instead of 4, more than an iPhone without the memory entitlements has. The row takes the value it had: an earlier note's, else the table's it
/// was copied from. True when something went.
fn drop_mistaken_heap_region(ctx: &Ctx, tid: &str) -> bool {
    let pdir = ctx.docs.derived_dir(tid);
    let mut done = false;
    for key in ["mem_reserve", "mem_alias"] {
        let (Ok(text), Ok(g)) = (read_text(&pdir.join("game.tsv")), Game::load(&pdir)) else {
            return done;
        };
        let pool = g.int_or("app_pool", "0").unwrap_or(0) as f64 / GIB as f64;
        let note = format!("# heap check (this device): {key} ");
        // the notes have two decimals: a request of the whole pool prints a little more than it is
        let mistaken = |l: &str| {
            l.starts_with(&note)
                && pool > 0.0
                && l.split_once("the game asked for a ")
                    .and_then(|(_, r)| leading_number(r).parse::<f64>().ok())
                    .is_some_and(|gb| gb > pool + 0.01)
        };
        let noted = |l: &str, head: &str| {
            let v = l.strip_prefix(head)?.split([':', ' ']).next()?;
            parse_int0(v).map(|_| v.to_string())
        };
        // the row is the last note's own value, else somebody set it since
        let Some(last) = text.lines().rfind(|l| l.starts_with(&note)) else {
            continue;
        };
        if !mistaken(last) || !noted(last, &note).is_some_and(|v| same(&v, &g.get_or(key, ""))) {
            continue;
        }
        let first_boot = format!("# first boot heap (this device): {key} ");
        let guessed = format!("# {key} "); // a provisional table says each value it guessed
        let last_of = |head: &str| {
            text.lines()
                .filter(|l| !mistaken(l))
                .filter_map(|l| noted(l, head))
                .next_back()
        };
        let Some(own) = last_of(&note)
            .or_else(|| last_of(&first_boot))
            .or_else(|| {
                let d = crate::profilepack::base_table(ctx, tid)?;
                Game::load(&d).ok()?.get(key).ok()
            })
            .or_else(|| last_of(&guessed))
        else {
            continue;
        };
        let row = format!("{key}\t{own}");
        let kept: Vec<&str> = text
            .lines()
            .filter(|l| !mistaken(l))
            .map(|l| {
                if l.split('\t').next().unwrap_or("").trim() == key {
                    row.as_str()
                } else {
                    l
                }
            })
            .collect();
        if !put_table(ctx, &pdir, tid, &text, &kept, key) {
            return done;
        }
        ctx.log(&format!("heap check: {key} back to {own}: an earlier check changed it by mistake (the game asked for more than its memory pool, which it is refused on a Switch too)"));
        done = true;
    }
    done
}

fn same(a: &str, b: &str) -> bool {
    match (parse_int0(a), parse_int0(b)) {
        (Some(x), Some(y)) => x == y,
        _ => a == b,
    }
}

/// Render `profile.tsv` again after the game table changed (`pd.render` with `DM_GAMES_DIR` naming the derived folder's parent).
pub(crate) fn render_profile(ctx: &Ctx, pdir: &Path, tid: &str) -> Result<(), String> {
    ctx.env.set(
        "DM_GAMES_DIR",
        &pdir.parent().unwrap_or(Path::new("")).to_string_lossy(),
    );
    let profile = ctx
        .cfg
        .get("profile")
        .map(PathBuf::from)
        .ok_or("no profile in the config")?;
    // the list made for this version goes with it through a corrected table (the heap check's), not into a pack's, which is its publisher's
    let fitted = fitted_modules(&profile, tid).filter(|_| !crate::profilepack::placed_in(pdir));
    ctx.adapters
        .profile
        .render(&ctx.view(), tid, &profile)
        .map_err(|e| e.to_string())?;
    if let Some(modules) = fitted {
        let text = read_text(&profile).map_err(|e| e.to_string())?;
        write_atomic(&profile, with_fitted_modules(&text, &modules).as_bytes())
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Before a game's FIRST boot on this device, its heap region is sized for the largest heap it can ask for: its application pool. With the provisional 128 MB,
/// a game that sets a big heap (South Park: 3.14 GB) stops on `SetHeapSize OOM`. With room in the address space the block grows around the alias region (a game
/// that maps its memory, Unity, keeps all of it); without, only a game whose survey found `main sets a heap` gets the heap region out of the alias region
/// (`spare_heap` gives it back when unused).
/// Only for a provisional profile, with no boot of the game seen and no heap check run (trap 46). Returns {key: value} set.
pub fn presize_heap(ctx: &Ctx) -> BTreeMap<String, i128> {
    let none = BTreeMap::new();
    let Some(tid) = ctx.title_id() else {
        return none;
    };
    let pdir = ctx.docs.derived_dir(&tid);
    let gtsv = pdir.join("game.tsv");
    // an installed pack's table is a publisher's, not a provisional one: a note written here would outlive the pack
    if !is_file(&gtsv)
        || crate::profilepack::placed_in(&pdir)
        || !last_guest_run(&ctx.docs.guest_log(), &tid).is_empty()
    {
        return none;
    }
    let Ok(text) = read_text(&gtsv) else {
        return none;
    };
    if text.contains("# heap check") || text.contains("# first boot heap") {
        return none;
    }
    let reserve = table_int(&text, "mem_reserve", 0);
    let alias = table_int(&text, "mem_alias", 0);
    let stack = table_int(&text, "mem_stack", 0x1000_0000);
    if reserve == 0 || alias == 0 {
        return none;
    }
    let pool = match table_int(&text, "app_pool", 0) {
        0 => APP_POOL_DEFAULT,
        p => p,
    };
    let heap_now = reserve - 0x1000_0000 - stack - alias;
    let heap = round_up(pool, 0x800_0000);
    if heap_now >= heap {
        return none;
    }
    let grown = 0x1000_0000 + alias + stack + heap;
    let largest = ctx
        .mem
        .address_space()
        .map(|a| a.largest as i128)
        .unwrap_or(0);
    let gb = |v: i128| v as f64 / GIB as f64;
    let mut sets: Vec<(&str, i128, String)> = Vec::new();
    if largest >= grown + (8i128 << 30) {
        // Metal and the rest still need addresses beside the block (hle_svc.c: "Metal etc. still need address space")
        sets.push((
            "mem_reserve",
            grown,
            format!("a {:.2} GB heap region (the {:.2} GB pool) beside the {:.3} GB alias region; {:.1} GB free in one piece", gb(heap), gb(pool), gb(alias), gb(largest)),
        ));
    } else if text.contains("main sets a heap") // not « main never sets a heap » (guess.rs)
        && reserve - 0x1000_0000 - stack - heap >= 0x4000_0000
    {
        sets.push((
            "mem_alias",
            reserve - 0x1000_0000 - stack - heap,
            format!("main sets a heap: a {:.2} GB heap region (the pool), the rest of the {:.2} GB block for the alias region", gb(heap), gb(reserve)),
        ));
    }
    if sets.is_empty() {
        return none;
    }
    let mut lines: Vec<String> = text.lines().map(String::from).collect();
    for (name, value, why) in &sets {
        for line in lines.iter_mut() {
            if line.split('\t').next().unwrap_or("").trim() == *name && !line.starts_with('#') {
                *line = format!("{name}\t{value:#x}");
            }
        }
        lines.push(format!(
            "# first boot heap (this device): {name} {value:#x}: {why}"
        ));
        ctx.log(&format!("first boot heap: {name} {value:#x} -- {why}"));
    }
    if let Err(e) = write_atomic(&gtsv, (lines.join("\n") + "\n").as_bytes()) {
        ctx.log(&format!(
            "game table: could not write {}: {e}",
            gtsv.display()
        ));
    }
    if let Err(e) = render_profile(ctx, &pdir, &tid) {
        // as apply_heap_check: the table keeps the keys, the boot after the next render takes them
        ctx.log(&format!(
            "first boot heap: [RED] the profile could not be rendered again: {e}"
        ));
    }
    sets.into_iter()
        .map(|(k, v, _)| (k.to_string(), v))
        .collect()
}

/// Removes a `Documents/profile-derived/<tid>/game.tsv` that an older build copied from the bundle without any heap-check signal: only when it is
/// byte-for-byte the bundled table and carries no `# heap check` note.
pub fn prune_orphan_derived_table(ctx: &Ctx) -> bool {
    let Some(tid) = ctx.title_id() else {
        return false;
    };
    let pdir = ctx.docs.derived_dir(&tid);
    if crate::profilepack::placed_in(&pdir) {
        return false; // an installed pack's table, not a leftover: `profilepack` takes it out with the files beside it
    }
    let derived = pdir.join("game.tsv");
    let bundled = ctx
        .bundle
        .join("dm")
        .join("games")
        .join(&tid)
        .join("game.tsv");
    let (Ok(derived_bytes), Ok(bundled_bytes)) = (fs::read(&derived), fs::read(&bundled)) else {
        return false;
    };
    if derived_bytes != bundled_bytes
        || derived_bytes
            .windows(b"# heap check".len())
            .any(|w| w == b"# heap check")
    {
        return false;
    }
    if fs::remove_file(&derived).is_err() {
        return false;
    }
    // Only remove the folder if it is now empty (keep shader_map.tsv, pso_manifest.tsv, etc.).
    let _ = fs::remove_dir(&pdir);
    ctx.log("game table: removed orphan profile-derived copy identical to bundled table");
    true
}

/// The engine's heap check, done by the boots themselves (docs/GAME-APP.md §8.9): if the last boot's guest log has a signal the profile does not follow yet
/// (the heap did not fit, a Unity game with no heap, the depth mode), the derived profile (`Documents/profile-derived/<id>/game.tsv`) takes the keys under a `#
/// heap check` note and profile.tsv is rendered again. Returns the keys it changed ({} for none).
pub fn apply_heap_check(ctx: &Ctx) -> BTreeMap<String, String> {
    let none = BTreeMap::new();
    let Some(tid) = ctx.title_id() else {
        return none;
    };
    let run = last_guest_run(&ctx.docs.guest_log(), &tid);
    drop_mistaken_stdalloc_cap(ctx, &tid, &run);
    drop_mistaken_heap_region(ctx, &tid);
    prune_orphan_derived_table(ctx);
    let src = table_dir(ctx, &tid);
    let (false, Some(src)) = (run.is_empty(), src) else {
        return none;
    };
    let sig: BTreeMap<String, (String, String)> = {
        let g = match Game::load(&src) {
            Ok(g) => g,
            Err(e) => {
                ctx.log(&format!(
                    "heap check: [RED] could not read the last boot against the profile: {e}"
                ));
                return none;
            }
        };
        match heap_signals(&run, &g) {
            Ok(h) => {
                let mut sig: BTreeMap<String, (String, String)> = h
                    .into_iter()
                    .filter(|(k, v)| !same(&g.get_or(k, ""), &v.0))
                    .collect();
                for (k, v) in depth_signal(&run, &g) {
                    if g.get_or(&k, "") != v.0 {
                        sig.insert(k, v);
                    }
                }
                let table = read_text(&src.join("game.tsv")).unwrap_or_default();
                if let Some(v) = spare_heap(&run, &table) {
                    sig.remove("stdalloc_cap"); // it was judged on the alias region that grows now
                    sig.insert("mem_alias".to_string(), v);
                }
                sig
            }
            Err(e) => {
                ctx.log(&format!(
                    "heap check: [RED] could not read the last boot against the profile: {e}"
                ));
                return none;
            }
        }
    };
    let pdir = ctx.docs.derived_dir(&tid);
    let real = |p: &Path| fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    if sig.is_empty() {
        // Self-heal if profile.tsv was overwritten (e.g. by a rebuild) while profile-derived/<tid>/game.tsv already carries this device's memory adjustments.
        if real(&src) == real(&pdir)
            && let Some(prof_path) = ctx.cfg.get("profile").map(PathBuf::from)
            && let Ok(g) = Game::load(&pdir)
        {
            let drifted = ["mem_reserve", "mem_alias", "app_pool", "stdalloc_cap"]
                .iter()
                .any(|k| match g.get_or(k, "") {
                    s if s.is_empty() => false,
                    want => match parse_int0(&want) {
                        Some(w) => w != profile_hex(&prof_path, k),
                        None => false,
                    },
                });
            if drifted {
                if let Err(e) = render_profile(ctx, &pdir, &tid) {
                    ctx.log(&format!(
                        "heap check: [RED] could not resync profile.tsv from device-adjusted table: {e}"
                    ));
                } else {
                    ctx.log("heap check: profile.tsv was out of sync with profile-derived/<id>/game.tsv: rendered again");
                }
            }
        }
        return none;
    }
    if real(&src) != real(&pdir) {
        // a registered game: only copy its table into profile-derived/ once a real signal needs to be persisted
        if let Err(e) = fs::create_dir_all(&pdir)
            .and_then(|()| fs::copy(src.join("game.tsv"), pdir.join("game.tsv")).map(|_| ()))
        {
            ctx.log(&format!(
                "game table: could not copy {} to {}: {e}",
                src.join("game.tsv").display(),
                pdir.join("game.tsv").display()
            ));
            return none;
        }
    }
    let gtsv = pdir.join("game.tsv");
    let Ok(text) = read_text(&gtsv) else {
        return none;
    };
    let mut lines: Vec<String> = text.lines().map(String::from).collect();
    let mut done = std::collections::BTreeSet::new();
    for line in lines.iter_mut() {
        let key = line.split('\t').next().unwrap_or("").trim().to_string();
        if let Some((v, _)) = sig.get(&key)
            && !line.starts_with('#')
        {
            *line = format!("{key}\t{v}");
            done.insert(key);
        }
    }
    for (key, (value, why)) in &sig {
        lines.push(format!("# heap check (this device): {key} {value}: {why}"));
        if !done.contains(key) {
            lines.push(format!("{key}\t{value}"));
        }
    }
    if let Err(e) = write_atomic(&gtsv, (lines.join("\n") + "\n").as_bytes()) {
        ctx.log(&format!(
            "game table: could not write {}: {e}",
            gtsv.display()
        ));
    }
    for (key, (value, why)) in &sig {
        ctx.log(&format!("heap check: {key} {value} -- {why}"));
    }
    match render_profile(ctx, &pdir, &tid) {
        Ok(()) => ctx.log("heap check: profile.tsv rendered again from the corrected profile: the next boot has the layout the game asked for"),
        Err(e) => ctx.log(&format!("heap check: [RED] the corrected profile could not be rendered: {e}")),
    }
    sig.into_iter().map(|(k, (v, _))| (k, v)).collect()
}

// ---- the address space -----------------------------------------------------------------------------------------------------------------

/// The alias region sized from the address space this launch has, not only from the profile (trap 47): it is 64 GB on a Switch, and a game that reserves more
/// than the profile's gets nothing back and writes through the failure (South Park: The Fractured but Whole). On iOS 27 an app has ~64 GB in one hole:
/// DM_ALIAS_SIZE takes up to 48 GB of it, keeping 12 GB beside the block. Addresses only: the memory pool still bounds what is mapped. A region the hole cannot
/// hold whole is made smaller.
/// Not when the block was taken at launch (DM_AS_AT: fixed size) or the switch is set, nor for a game without virtual address memory: it maps nothing there,
/// and its stack region would lose the room it grows into (GRID Autosport).
pub fn set_alias_size(ctx: &Ctx) -> Option<i128> {
    if ctx.env.truthy("DM_AS_AT") || ctx.env.truthy("DM_ALIAS_SIZE") {
        return None;
    }
    let profile = active_profile(ctx);
    let reserve = profile_hex(&profile, "mem_reserve");
    let alias = profile_hex(&profile, "mem_alias");
    if reserve == 0 || alias == 0 || alias >= reserve || boots_arm32(ctx) {
        return None;
    }
    if sys_resource(&read_text(&profile).unwrap_or_default()) == 0 {
        ctx.log("alias region: the profile's: this game has no virtual address memory (sys_resource 0) and maps nothing there");
        return None;
    }
    let kept = crate::tsv::profile_title_id(&profile)
        .or_else(|| ctx.title_id())
        .and_then(|tid| learn_alias(ctx, &tid, alias));
    let largest = ctx.mem.address_space()?.largest as i128;
    let g = |v: i128| v as f64 / GIB as f64;
    let align = profile_hex(&profile, "mem_alias_align");
    let room = alias_for_hole(reserve, alias, align, true, largest);
    let (want, why) = match (kept, room) {
        // set even at the profile's size: without the switch the engine takes 16 GB when it finds them
        (Some(k), r) if k <= alias => (
            r.map_or(alias, |r| r.min(alias)),
            "not a larger one: this game needs its address space for GPU buffers (sparse textures), not for its alias region",
        ),
        (_, None) => {
            ctx.log(&format!("alias region: the profile's {:.3} GB ({:.1} GB free in one piece leaves no room for more)", g(alias), g(largest)));
            return None;
        }
        // what the game used, when a larger region left its GPU buffers no addresses; never more than fits
        (k, Some(r)) => (
            k.map_or(r, |k| k.min(r)),
            if r > alias {
                "a game that reserves address space as on a Switch gets it"
            } else {
                "the whole region does not fit; the game is told the console's size"
            },
        ),
    };
    ctx.env.set("DM_ALIAS_SIZE", &format!("{want:#x}"));
    ctx.log(&format!(
        "alias region: {:.3} GB, the profile's is {:.3} GB (DM_ALIAS_SIZE {want:#x}; {:.1} GB free in one piece): {why}",
        g(want),
        g(alias),
        g(largest)
    ));
    Some(want)
}

/// The rewritten modules of the program that starts, as [`active_profile`].
pub(crate) fn active_flat(ctx: &Ctx) -> PathBuf {
    let extract = ctx
        .cfg
        .get_nonempty("extract_out")
        .map(PathBuf::from)
        .unwrap_or_else(|| ctx.docs.extract());
    let program = ctx
        .env
        .get(crate::boot::DM_PROGRAM_ENV)
        .and_then(|v| v.trim().parse::<u16>().ok())
        .filter(|n| *n > 0);
    match program {
        Some(n) => extract
            .join("flat_multi")
            .join(crate::assemble::program_tag(n)),
        None => extract.join("flat"),
    }
}

/// Whether the modules about to boot are a 32-bit game's: the engine then maps its own window of 4 GB (`sys::vm::ARM32_BLOCK`), whatever the profile's memory rows say.
fn boots_arm32(ctx: &Ctx) -> bool {
    crate::sys::vm::flat_is_arm32(&active_flat(ctx))
}

/// Titles whose alias region stays at the profile's size from their first boot. Mario Kart World (0400C3F00006E000) uses ~2.5 GB of it but makes
/// placement-sparse textures of several GB each: with a 43 GB region the process runs out of addresses after ~30 s. Any other such game is found by its own
/// crash ([`RunEnd`]) and remembered in `Documents/games/<id>/alias-keep`.
pub const KEEP_PROFILE_ALIAS: &[&str] = &["0400C3F00006E000"];

/// The per-game file that keeps a game at a smaller alias region (`Documents/games/<id>/alias-keep`): [`ALIAS_SIZE_KEY`] and the size, or the profile's for any other text.
pub const ALIAS_KEEP_FILE: &str = "alias-keep";
/// The line of [`ALIAS_KEEP_FILE`] that gives the size, in bytes.
pub const ALIAS_SIZE_KEY: &str = "alias_size\t";
/// How the file began up to 0.2.5, which kept the profile's region whatever the game had used: Resident Evil 4 (0400569027BF4000), which asks for a 32 GB region at
/// startup, crashed at every later boot (GitHub issue #56). Such a file is decided again.
const ALIAS_KEEP_OLD: &str = "the last boot ran out of addresses with an alias region larger";
/// The alias region the engine takes by itself with no `DM_ALIAS_SIZE` (hle_svc.c `IOS_PROBE_ALIAS`).
const ALIAS_ENGINE: i128 = 16 << 30;
/// Left above the highest address a game was seen to use: the engine logs it once per 256 MB.
const ALIAS_REACH_MARGIN: i128 = 512 << 20;

/// The alias region game `title` is kept at, with the profile's `profile_alias`: it is in [`KEEP_PROFILE_ALIAS`], or an earlier boot left its `alias-keep` file.
/// `None`: nothing is kept, the region follows the address space.
pub fn kept_alias(docs: &crate::layout::Docs, title: &str, profile_alias: i128) -> Option<i128> {
    let t = title.trim();
    if KEEP_PROFILE_ALIAS.iter().any(|k| k.eq_ignore_ascii_case(t)) {
        return Some(profile_alias);
    }
    if t.is_empty() {
        return None;
    }
    let text = read_text(&docs.game_dir(t).join(ALIAS_KEEP_FILE)).ok()?;
    if let Some(v) = text.lines().find_map(|l| l.strip_prefix(ALIAS_SIZE_KEY)) {
        return parse_int0(v).map(|v| v.max(profile_alias));
    }
    (!text.starts_with(ALIAS_KEEP_OLD)).then_some(profile_alias)
}

/// [`kept_alias`] for the boot being prepared, after what the last boot showed: out of addresses, the region shrinks to what the game has used of it and no further
/// (a region the game cannot start with would lock it out); a crash with addresses left forgets a remembered size, which may be what the game missed.
fn learn_alias(ctx: &Ctx, tid: &str, profile_alias: i128) -> Option<i128> {
    let mark = ctx.docs.game_dir(tid).join(ALIAS_KEEP_FILE);
    let kept = kept_alias(&ctx.docs, tid, profile_alias);
    if KEEP_PROFILE_ALIAS
        .iter()
        .any(|k| k.eq_ignore_ascii_case(tid.trim()))
    {
        return kept;
    }
    let text = read_text(&mark).unwrap_or_default();
    let old = text.starts_with(ALIAS_KEEP_OLD);
    let ours = old || text.contains(ALIAS_SIZE_KEY);
    if kept.is_some() && !ours {
        return kept; // a file the player wrote
    }
    let end = run_end(&last_guest_run(&ctx.docs.guest_log(), tid));
    let g = |v: i128| v as f64 / GIB as f64;
    let forget = |why: &str| {
        if ours {
            let gone = fs::remove_file(&mark).is_ok();
            ctx.log(&format!(
                "alias region: {why}{}",
                if gone {
                    ""
                } else {
                    "; [RED] the remembered size could not be removed"
                }
            ));
        }
        None
    };
    let out = end.crashed && end.gone && end.alias > profile_alias;
    if !out && !old {
        if end.crashed && !end.gone {
            return forget(
                "the last boot crashed with addresses left: the remembered size is forgotten, this boot tries the larger region",
            );
        }
        return kept;
    }
    // every boot of this game still in the log: the last one may have stopped before it used what the others did
    let (reach, largest) = alias_reach(&ctx.docs.guest_log(), tid);
    // only boots with the region that version left (the engine makes it 16 GB when it can): they do not show what the game uses when it has more
    if old && !out && largest <= ALIAS_ENGINE.max(profile_alias) {
        return forget("the size an earlier version remembered is dropped, the game decides again");
    }
    let had = if out { end.alias } else { largest };
    let need = crate::util::round_up(reach + ALIAS_REACH_MARGIN, GIB as i128).max(profile_alias);
    if kept == Some(need) {
        return kept; // already at what the game uses: nothing more to give back
    }
    if need >= had {
        ctx.log(&format!(
            "alias region: [RED] the last boot ran out of addresses, and the game used {:.2} GB of its {:.2} GB alias region: no room to give back",
            g(reach),
            g(had)
        ));
        return forget("the remembered size is forgotten").or(Some(had));
    }
    let note = format!(
        "{ALIAS_SIZE_KEY}{need:#x}\na boot ran out of addresses with a larger alias region, of which the game had used {:.2} GB (delete this file to try the larger one again)\n",
        g(reach)
    );
    let saved = fs::create_dir_all(ctx.docs.game_dir(tid))
        .and_then(|_| write_atomic(&mark, note.as_bytes()));
    ctx.log(&format!(
        "alias region: {:.2} GB from now on instead of {:.2} GB: a boot crashed out of addresses (GPU buffers had no room) and the game had used {:.2} GB of it{}",
        g(need),
        g(had),
        g(reach),
        if saved.is_ok() { "; remembered for the next boots" } else { "; [RED] could not be remembered, the next boot decides again" }
    ));
    Some(need)
}

/// The size in a `[dm] guest AS ... alias 0x... +0x<size>` line.
fn guest_as_alias(line: &str) -> Option<i128> {
    let rest = &line[line.find("[dm] guest AS ")?..];
    let rest = &rest[rest.find(" alias 0x")? + " alias 0x".len()..];
    let hex = rest.split_whitespace().nth(1)?.strip_prefix("+0x")?;
    i128::from_str_radix(hex, 16).ok()
}

/// The end of the alias region's part a line shows in use: `[mem] alias region mapped up to +39.07 GB`, `[mem] address region 32.00 GB at alias +0.07 GB`.
fn line_reach(line: &str) -> Option<i128> {
    let gb = |s: &str| -> Option<f64> {
        let v = s.split_whitespace().next()?.parse::<f64>().ok()?;
        (v.is_finite() && (0.0..1024.0).contains(&v)).then_some(v)
    };
    let v = if let Some((_, r)) = line.split_once("[mem] alias region mapped up to +") {
        gb(r)?
    } else {
        let (_, r) = line.split_once("[mem] address region ")?;
        gb(r)? + gb(r.split_once(" at alias +")?.1)?
    };
    Some((v * GIB as f64) as i128)
}

/// Over every boot of game `tid` in the guest log: how far it used its alias region, and the largest region it had (0, 0 when it has none there).
fn alias_reach(guest_log: &Path, tid: &str) -> (i128, i128) {
    use std::io::BufRead;
    let Ok(f) = fs::File::open(guest_log) else {
        return (0, 0);
    };
    let needle = format!("profile {tid}");
    let (mut mine, mut reach, mut largest) = (false, 0, 0);
    let mut lines = std::io::BufReader::new(f);
    let mut raw = Vec::new();
    while lines.read_until(b'\n', &mut raw).is_ok_and(|n| n > 0) {
        let line = String::from_utf8_lossy(&raw);
        if line.contains("[dm] build: ") {
            mine = line.contains(&needle);
        } else if line.contains(crate::markers::GUEST_RUN_BANNER) {
            mine = false;
        } else if mine {
            reach = line_reach(&line).unwrap_or(0).max(reach);
            largest = guest_as_alias(&line).unwrap_or(0).max(largest);
        }
        drop(line);
        raw.clear();
    }
    (reach, largest)
}

/// Below this, the largest free piece of the address space a crash report gives is "out of addresses" (a Metal buffer of 8 MB and more has no room).
pub const ADDRESSES_GONE: f64 = 256.0 * 1024.0 * 1024.0;

/// How a boot ended, from its guest log.
#[derive(Clone, Copy, Debug, Default)]
struct RunEnd {
    /// the alias region it had, in bytes (0: not in the log)
    alias: i128,
    /// it crashed (`CRASH sig=`)
    crashed: bool,
    /// the crash report's `address space:` line has less than [`ADDRESSES_GONE`] free in one piece
    gone: bool,
}

fn run_end(run: &str) -> RunEnd {
    let mut alias = 0i128;
    let mut crashed = false;
    let mut gone = false;
    // `run` reaches the end of the guest log, which also holds the later boots of other games: stop at the next one, their crash is not this game's
    for (n, line) in run.lines().enumerate() {
        if n > 0
            && (line.contains("[dm] build: ") || line.contains(crate::markers::GUEST_RUN_BANNER))
        {
            break;
        }
        if let Some(v) = guest_as_alias(line) {
            alias = v;
        } else if line.contains("[dm] CRASH sig=") {
            crashed = true;
        } else if crashed && let Some(i) = line.find("largest free ") {
            let mut w = line[i + "largest free ".len()..].split_whitespace();
            let (Some(n), Some(unit)) = (w.next(), w.next()) else {
                continue;
            };
            let Ok(n) = n.parse::<f64>() else { continue };
            let mult = match unit.trim_end_matches(',') {
                "B" => 1.0,
                "KB" => 1024.0,
                "MB" => 1024.0 * 1024.0,
                "GB" => GIB as f64,
                _ => continue,
            };
            gone |= n * mult < ADDRESSES_GONE;
        }
    }
    RunEnd {
        alias,
        crashed,
        gone,
    }
}

/// `set_alias_size`'s arithmetic, pure (`memfit` predicts the next boot with it): the alias region a launch gets from a `largest`-byte hole for a profile of
/// `reserve` / `alias` bytes (whole GB, up to `ALIAS_TARGET`, keeping `ALIAS_MARGIN` beside the block). `None` keeps the profile's: no more fits, or no virtual
/// address memory (`vam`: `sys_resource` is not 0). Less than the profile's when the block does not fit whole (some games ask for 64.6 GB, no hole of an iPhone
/// is over 64), but never for a region with an alignment (`align`, `mem_alias_align`): Spelunky 2 needs all of it.
pub fn alias_for_hole(
    reserve: i128,
    alias: i128,
    align: i128,
    vam: bool,
    largest: i128,
) -> Option<i128> {
    if reserve == 0 || alias == 0 || alias >= reserve || !vam {
        return None;
    }
    let rest = crate::memfit::guest_block(reserve, alias, 0, align);
    let want = std::cmp::min(ALIAS_TARGET, largest - rest - ALIAS_MARGIN) & !((1i128 << 30) - 1);
    let too_large = rest + alias > largest && align == 0;
    (want > alias || (want > 0 && too_large)).then_some(want)
}

/// What `check_address_space` found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpaceCheck {
    pub extended: bool,
    pub free: u64,
    pub largest: u64,
    pub reserve: i128,
}

/// `check_address_space`: the guest's block (the profile's `mem_reserve`) against the address space this process has (trap 44). Without Extended Virtual Addressing an
/// iPhone leaves an app about 4 GB of free addresses, in pieces; a game whose profile reserves more (Ocarina of Time: 12.5 GB) stops at startup ("reserve guest AS").
/// Says so in plain words before the boot instead of after it. `None` off the device.
pub fn check_address_space(ctx: &Ctx) -> Option<SpaceCheck> {
    let a = ctx.mem.address_space()?;
    let profile = active_profile(ctx);
    let mut reserve = profile_hex(&profile, "mem_reserve");
    if boots_arm32(ctx) {
        reserve = crate::sys::vm::ARM32_BLOCK as i128;
    } else if reserve != 0 {
        // hle_svc.c mem_init_once: one mmap of mem_reserve - mem_alias + the alias in use (DM_ALIAS_SIZE or the profile's), plus the alignment padding of mem_alias_align
        let alias = profile_hex(&profile, "mem_alias");
        let in_use = if ctx.env.truthy("DM_ALIAS_SIZE") {
            ctx.env
                .get("DM_ALIAS_SIZE")
                .and_then(|s| parse_int0(&s))
                .unwrap_or(alias)
        } else {
            alias
        };
        reserve = crate::memfit::guest_block(
            reserve,
            alias,
            in_use,
            profile_hex(&profile, "mem_alias_align"),
        );
    }
    let g = |v: f64| v / GIB as f64;
    ctx.log(&format!(
        "address space: {}, {:.2} GB free, the largest hole {:.2} GB; the profile reserves {:.2} GB{}",
        if a.extended { "EXTENDED (Extended Virtual Addressing in this app's signature)" } else { "standard" },
        g(a.free as f64),
        g(a.largest as f64),
        g(reserve as f64),
        if ctx.env.truthy("DM_AS_AT") { " (taken at launch: DM_AS_AT)" } else { "" }
    ));
    if reserve != 0 && !ctx.env.truthy("DM_AS_AT") && reserve > a.largest as i128 {
        if a.extended {
            ctx.log(&format!(
                "address space: [RED] even the extended address space has no {:.2} GB hole now ({:.2} GB): the boot may stop on \"reserve guest AS\"",
                g(reserve as f64),
                g(a.largest as f64)
            ));
        } else {
            ctx.log(&format!(
                "address space: [RED] this game reserves {:.2} GB of addresses and this app has {:.2} GB in one piece: it will most likely stop at startup (\"reserve guest AS\"). It needs the extended-addressing build of GameApp (GameApp-…-with-eva.ipa), installed with a certificate that allows Extended Virtual Addressing (a paid developer account; a free Apple ID cannot)",
                g(reserve as f64),
                g(a.largest as f64)
            ));
        }
    }
    Some(SpaceCheck {
        extended: a.extended,
        free: a.free,
        largest: a.largest,
        reserve,
    })
}

/// Whether game `tid`'s profile captures its Vulkan shaders: `vk_capture.tsv` beside `profile`, or in any of the game's table folders. The derived one may hold only a `game.tsv` (the heap
/// check's copy), and hid the table a fetched profile has in the cache.
pub(crate) fn has_vk_capture(ctx: &Ctx, tid: Option<&str>, profile: Option<&Path>) -> bool {
    let tables = tid.map_or_else(Vec::new, |t| {
        crate::tsv::game_table_sources(&ctx.docs.profile_derived(), &ctx.bundle, t)
    });
    profile
        .and_then(Path::parent)
        .into_iter()
        .chain(tables.iter().map(PathBuf::as_path))
        .any(|d| is_file(&d.join("vk_capture.tsv")))
}

/// The folders the engine's own iOS front makes before the guest runs: DM_SAVE and DM_TEMP, under `Documents/games/<title id>/` (Documents/ itself when the
/// profile names no title). Without DM_SAVE the host dies the moment the game mounts its save; the engine makes a missing save folder only for the read-only
/// mount, so they are created here. A value already in the environment wins.
pub fn set_game_env(ctx: &Ctx) {
    let profile = ctx.cfg.get_or("profile", "");
    let tid = if profile.is_empty() {
        None
    } else {
        crate::tsv::profile_title_id(Path::new(profile))
    };
    let base = match &tid {
        Some(t) => ctx.docs.game_dir(t),
        None => ctx.docs.root().to_path_buf(),
    };
    // A Switch 2 game's DLC (extract_nup): aoc/<index>.img, the host's add-on content folder (hle_fs.c DM_AOC_DIR).
    let aoc = base.join("aoc");
    if !ctx.env.truthy("DM_AOC_DIR") && is_dir(&aoc) {
        let n = list_names(&aoc)
            .iter()
            .filter(|n| n.ends_with(".img"))
            .count();
        if n > 0 {
            ctx.env.set("DM_AOC_DIR", &aoc.to_string_lossy());
            ctx.log(&format!(
                "game env: DM_AOC_DIR={} ({n} add-on content image(s))",
                aoc.display()
            ));
        }
    }
    // The shared-font stand-ins, carried in the bundle's dm/font/ (scripts/build-app.sh): without them a game that waits for the shared font never gets past
    // its boot (Mario Kart 8 Deluxe: black screen). A DM_FONT_DIR already set wins.
    let fonts = ctx.bundle.join("dm").join("font");
    if !ctx.env.truthy("DM_FONT_DIR") && is_dir(&fonts) && is_file(&fonts.join("standard.ttf")) {
        ctx.env.set("DM_FONT_DIR", &fonts.to_string_lossy());
        ctx.log(&format!(
            "game env: DM_FONT_DIR={} (the shared-font stand-ins)",
            fonts.display()
        ));
    }
    crate::diag::host_env(ctx);
    // By default the host SKIPS the draws whose library or pipeline is still being built, which leaves a whole 3D scene black on a first visit (Mario Kart 8
    // Deluxe). A game that hitches for a few seconds is better than one that cannot be seen: DM_PSO_NOWAIT=0 makes the draw wait. `pso_nowait=1` in the config,
    // or a DM_PSO_NOWAIT already set, keeps the host's own choice.
    set_pso_nowait(ctx);
    apply_pso_mtl4_auto(ctx);
    set_pso_prepare_percent(ctx);
    for (var, leaf) in [("DM_SAVE", "save"), ("DM_TEMP", "temp")] {
        if let Some(have) = ctx.env.get(var).filter(|s| !s.is_empty()) {
            ctx.log(&format!("game env: {var} was already set to {have}"));
            continue;
        }
        let path = base.join(leaf);
        if let Err(e) = fs::create_dir_all(&path) {
            ctx.log(&format!("game env: could not create {} for {var} ({e}) -- the guest will abort when it mounts its save", path.display()));
            continue;
        }
        ctx.env.set(var, &path.to_string_lossy());
        ctx.log(&format!("game env: {var}={}", path.display()));
    }
    if let Some(save) = ctx.env.get("DM_SAVE").filter(|s| !s.is_empty())
        && let Some(user_str) = ctx.env.get("DM_USER").filter(|s| !s.is_empty())
        && let Some(slot) = AccountUsersRegistry::parse_slot(&user_str)
        && slot > 1
    {
        let save_path = Path::new(&save);
        match AccountUsersRegistry::ensure_user_registered(save_path, slot) {
            Ok(true) => ctx.log(&format!(
                "game env: registered user {slot} in {}",
                AccountUsersRegistry::registry_path(save_path).display()
            )),
            Ok(false) => {}
            Err(e) => ctx.log(&format!(
                "game env: could not update user registry for DM_USER={slot} ({e}) -- leaving existing file intact"
            )),
        }
        if let Some(user_save) = AccountUsersRegistry::save_dir_for_user(save_path, slot) {
            if let Err(e) = fs::create_dir_all(&user_save) {
                ctx.log(&format!(
                    "game env: could not create {} for DM_USER={slot} ({e})",
                    user_save.display()
                ));
            } else {
                ctx.log(&format!(
                    "game env: user {slot} save dir {}",
                    user_save.display()
                ));
            }
        }
    }
    // Virtual SD card mount (nn::fs::MountSdCard -> DM_SDCARD, default Documents/sdmc on iOS).
    // Created lazily by hle_fs.c on first mount so Documents/ stays clean when unused.
    if !ctx.env.truthy("DM_SDCARD") {
        let sdmc = ctx.docs.root().join("sdmc");
        ctx.env.set("DM_SDCARD", &sdmc.to_string_lossy());
        ctx.log(&format!("game env: DM_SDCARD={}", sdmc.display()));
    }
    // Single-program oe::RestartProgram launch-parameter handoff (DM_RESTART_OUT -> DM_LAUNCH_PARAM).
    let restart_out = base.join("restart_param.bin");
    let launch_param = base.join("launch_param.bin");
    if !ctx.env.truthy("DM_LAUNCH_PARAM") {
        if is_file(&restart_out) && fs::rename(&restart_out, &launch_param).is_ok() {
            ctx.env
                .set("DM_LAUNCH_PARAM", &launch_param.to_string_lossy());
            ctx.log(&format!(
                "game env: DM_LAUNCH_PARAM={} (from previous RestartProgram)",
                launch_param.display()
            ));
        } else {
            let _ = fs::remove_file(&launch_param);
        }
    }
    if !ctx.env.truthy("DM_RESTART_OUT") {
        let _ = fs::create_dir_all(&base);
        ctx.env
            .set("DM_RESTART_OUT", &restart_out.to_string_lossy());
    }
    // Runtime GLSLC capture (DM_GLSLC_CAPTURE): the folder is made now when the profile declares
    // glslc_capture_route or it already exists. Every other game gets the switch without the folder: only a game
    // that compiles GLSL at run time (KTGL) writes there, and the hook makes the folder on its first capture, so an
    // empty folder never changes the split's inputs (`captures_fingerprint`).
    if !ctx.env.truthy("DM_GLSLC_CAPTURE") {
        let cap_dir = base.join("glslc_capture");
        let wants_cap = is_dir(&cap_dir)
            || (!profile.is_empty()
                && fs::read_to_string(profile).is_ok_and(|t| {
                    t.lines().any(|l| {
                        l.starts_with("glslc_capture_route\t")
                            || l.starts_with("glslc_capture_route ")
                    })
                }));
        if wants_cap && fs::create_dir_all(&cap_dir).is_ok() {
            ctx.env.set("DM_GLSLC_CAPTURE", &cap_dir.to_string_lossy());
            ctx.log(&format!("game env: DM_GLSLC_CAPTURE={}", cap_dir.display()));
        } else if is_dir(&base) {
            ctx.env.set("DM_GLSLC_CAPTURE", &cap_dir.to_string_lossy());
        }
    }
    // Console system data & Mii database (hle_mii.c / hle_fs.c DM_SYSTEM_DIR:
    // <dir>/sysdata/<16-hex>/, <dir>/save/8000000000000030/MiiDatabase.dat, and
    // <dir>/host/MiiDatabase.dat written lazily on AppendMii; matches dm/ios/Sources/main.m).
    if !ctx.env.truthy("DM_SYSTEM_DIR") {
        let sys_dir = ctx.docs.root().join("system");
        ctx.env.set("DM_SYSTEM_DIR", &sys_dir.to_string_lossy());
        ctx.log(&format!("game env: DM_SYSTEM_DIR={}", sys_dir.display()));
    }
    // Offline HTML manuals (hle_web.c DM_HTML: <extract_out>/html or <base>/html).
    if !ctx.env.truthy("DM_HTML") {
        let extract_out = ctx
            .cfg
            .get_nonempty("extract_out")
            .map(PathBuf::from)
            .unwrap_or_else(|| ctx.docs.extract());
        let html_extract = extract_out.join("html");
        let html_game = base.join("html");
        let chosen = if is_dir(&html_extract) && !list_names(&html_extract).is_empty() {
            Some(html_extract)
        } else if is_dir(&html_game) && !list_names(&html_game).is_empty() {
            Some(html_game)
        } else {
            None
        };
        if let Some(dir) = chosen {
            ctx.env.set("DM_HTML", &dir.to_string_lossy());
            ctx.log(&format!("game env: DM_HTML={}", dir.display()));
        }
    }
    // Local screenshot album (nn::album::SaveScreenshot -> DM_ALBUM_DIR, default Documents/album on iOS).
    // Created lazily by hle_album.c on first screenshot.
    if !ctx.env.truthy("DM_ALBUM_DIR") {
        let album = ctx.docs.root().join("album");
        ctx.env.set("DM_ALBUM_DIR", &album.to_string_lossy());
    }
    // Structured NDJSON session lifecycle events (session_events.c DM_EVENTS).
    if !ctx.env.truthy("DM_EVENTS") {
        let events = ctx.docs.root().join("gameapp.events.ndjson");
        ctx.env.set("DM_EVENTS", &events.to_string_lossy());
    }
    // Runtime Vulkan SPIR-V capture (hle_vk.m DM_VK_CAPTURE): enabled when the game folder
    // already has vk_capture/ or when the game's profile directory ships vk_capture.tsv.
    if !ctx.env.truthy("DM_VK_CAPTURE") {
        let vk_cap_dir = base.join("vk_capture");
        let own = (!profile.is_empty()).then(|| Path::new(profile));
        if (is_dir(&vk_cap_dir) || has_vk_capture(ctx, tid.as_deref(), own))
            && fs::create_dir_all(&vk_cap_dir).is_ok()
        {
            ctx.env.set("DM_VK_CAPTURE", &vk_cap_dir.to_string_lossy());
            ctx.log(&format!("game env: DM_VK_CAPTURE={}", vk_cap_dir.display()));
        }
    }
    // Offline Metal 4 pipeline archive bundle (pso_offline.py / nvn_mtl.m DM_PSO_BUNDLE):
    // <game_dir>/pso containing prebuilt.tsv or at least one .mtl4a archive.
    if !ctx.env.truthy("DM_PSO_BUNDLE") {
        let pso_dir = base.join("pso");
        let has_pso = is_dir(&pso_dir)
            && (pso_dir.join("prebuilt.tsv").is_file()
                || list_names(&pso_dir).iter().any(|n| n.ends_with(".mtl4a")));
        if has_pso {
            ctx.env.set("DM_PSO_BUNDLE", &pso_dir.to_string_lossy());
            ctx.log(&format!("game env: DM_PSO_BUNDLE={}", pso_dir.display()));
        }
    }
}

/// Local multi-account user registry (`<DM_SAVE>.users`) and per-account save directory layout
/// (`<DM_SAVE>` for slot 1, `<DM_SAVE>_user<N>` for slots 2..=8), matching `nxnative`
/// (`dm/host/hle_account_users.c`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountUsersRegistry {
    /// Bitmask of registered slots (bit `i` = slot `i + 1`). Bit 0 (user 1) is always set.
    pub mask: u8,
    /// Optional custom UTF-8 nicknames per 0-based slot (max 32 UTF-8 bytes, matching `DM_NICK_MAX`).
    pub nicknames: [Option<String>; 8],
}

impl Default for AccountUsersRegistry {
    fn default() -> Self {
        Self {
            mask: 1,
            nicknames: Default::default(),
        }
    }
}

impl AccountUsersRegistry {
    pub const MAX_USERS: u8 = 8;
    pub const MAX_NICK_BYTES: usize = 32;

    /// Parses a `DM_USER` string (`"1"`..=`"8"`), matching `dm_account_parse_user_env`.
    pub fn parse_slot(raw: &str) -> Option<u8> {
        let b = raw.as_bytes();
        if b.len() == 1 && (b'1'..=b'8').contains(&b[0]) {
            Some(b[0] - b'0')
        } else {
            None
        }
    }

    /// Validates a UTF-8 nickname against `dm_account_nick_valid` (`hle_account_users.c`):
    /// non-empty, <= 32 UTF-8 bytes, no leading/trailing ASCII space, no ASCII control characters.
    pub fn is_valid_nick(nick: &str) -> bool {
        let b = nick.as_bytes();
        if b.is_empty() || b.len() > Self::MAX_NICK_BYTES {
            return false;
        }
        if b[0] == b' ' || b[b.len() - 1] == b' ' {
            return false;
        }
        !b.iter().any(|&c| c < 0x20 || c == 0x7f)
    }

    /// Path to `<DM_SAVE>.users`, trimming trailing slashes just like `users_resolve_path`.
    pub fn registry_path(save_dir: &Path) -> PathBuf {
        let s = save_dir.to_string_lossy();
        let trimmed = trim_trailing_slashes(&s);
        PathBuf::from(format!("{trimmed}.users"))
    }

    /// Per-account save directory (`<DM_SAVE>` for slot 1, `<DM_SAVE>_user<N>` for slots 2..=8),
    /// matching `dm_account_save_dir`.
    pub fn save_dir_for_user(save_dir: &Path, slot: u8) -> Option<PathBuf> {
        if !(1..=Self::MAX_USERS).contains(&slot) {
            return None;
        }
        let s = save_dir.to_string_lossy();
        let trimmed = trim_trailing_slashes(&s);
        if trimmed.is_empty() {
            return None;
        }
        if slot == 1 {
            Some(PathBuf::from(trimmed))
        } else {
            Some(PathBuf::from(format!("{trimmed}_user{slot}")))
        }
    }

    /// Parses `<DM_SAVE>.users` (`nxnative-users-1` or `nxnative-users-2` + `name <1..8> <utf8>`),
    /// matching `users_parse_buf`.
    pub fn parse(text: &str) -> Option<Self> {
        if text.is_empty() || text.as_bytes().contains(&0) {
            return None;
        }
        let mut lines = text.split('\n');
        let first = lines.next()?.trim_end_matches('\r');
        if first.is_empty() || first.len() >= 256 {
            return None;
        }
        let (version, rest) = if let Some(r) = first.strip_prefix("nxnative-users-1 ") {
            (1u8, r)
        } else {
            let r = first.strip_prefix("nxnative-users-2 ")?;
            (2u8, r)
        };
        let hex_tok = rest.trim();
        if hex_tok.is_empty() || hex_tok.contains(char::is_whitespace) {
            return None;
        }
        let mask_u32 = u32::from_str_radix(hex_tok, 16).ok()?;
        if (mask_u32 & 1) == 0 || mask_u32 >= (1u32 << Self::MAX_USERS) {
            return None;
        }
        let mask = mask_u32 as u8;
        let mut nicknames: [Option<String>; 8] = Default::default();
        let mut seen_name = 0u8;
        // Reject internal blank lines identically to host `hle_account_users.c::users_parse_buf`;
        // only a single trailing newline at EOF is ignored.
        let mut tail: Vec<&str> = lines.collect();
        if tail.last() == Some(&"") {
            tail.pop();
        }
        for raw_line in tail {
            let line = raw_line.trim_end_matches('\r');
            if line.is_empty() || version < 2 || line.len() >= 256 {
                return None;
            }
            let rest = line.strip_prefix("name ")?;
            let b = rest.as_bytes();
            if b.len() < 3 || !(b'1'..=b'8').contains(&b[0]) || b[1] != b' ' {
                return None;
            }
            let idx = (b[0] - b'1') as usize;
            if (mask & (1u8 << idx)) == 0 || (seen_name & (1u8 << idx)) != 0 {
                return None;
            }
            let nick = &rest[2..];
            if !Self::is_valid_nick(nick) {
                return None;
            }
            nicknames[idx] = Some(nick.to_string());
            seen_name |= 1u8 << idx;
        }
        Some(Self { mask, nicknames })
    }

    /// Formats the registry identically to `users_persist_locked` (v1 when no custom nicknames,
    /// v2 with `name <slot> <nick>` lines otherwise).
    pub fn format(&self) -> String {
        let mask = self.mask | 1;
        let has_names = (0..8).any(|i| (mask & (1u8 << i)) != 0 && self.nicknames[i].is_some());
        let mut out = format!(
            "nxnative-users-{} {:02x}\n",
            if has_names { 2 } else { 1 },
            mask
        );
        if has_names {
            for (i, nick_opt) in self.nicknames.iter().enumerate() {
                if (mask & (1u8 << i)) != 0
                    && let Some(nick) = nick_opt
                {
                    out.push_str(&format!("name {} {}\n", i + 1, nick));
                }
            }
        }
        out
    }

    /// Ensures `slot` (`1..=8`) is registered in `<save_dir>.users`.
    /// Creates the file if missing, preserves existing users/nicknames if present, and refuses to
    /// overwrite a corrupt registry. Returns `Ok(true)` if the file was written.
    pub fn ensure_user_registered(save_dir: &Path, slot: u8) -> Result<bool, String> {
        if !(1..=Self::MAX_USERS).contains(&slot) {
            return Err(format!("invalid user slot {slot}"));
        }
        if slot == 1 {
            return Ok(false);
        }
        let path = Self::registry_path(save_dir);
        let mut reg = match fs::read_to_string(&path) {
            Ok(text) => Self::parse(&text)
                .ok_or_else(|| format!("corrupt user registry {}", path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(e) => return Err(format!("read {}: {e}", path.display())),
        };
        let bit = 1u8 << (slot - 1);
        if (reg.mask & bit) != 0 {
            return Ok(false);
        }
        reg.mask |= bit;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
        }
        write_atomic(&path, reg.format().as_bytes())
            .map_err(|e| format!("write {}: {e}", path.display()))?;
        Ok(true)
    }
}

fn trim_trailing_slashes(s: &str) -> &str {
    let mut end = s.len();
    while end > 1 && s.as_bytes()[end - 1] == b'/' {
        end -= 1;
    }
    &s[..end]
}

/// A start whose pipelines are not all built (the player skipped the prepare step, or chose a share of the lists) builds the rest at the draws: draws that WAIT for thousands of them
/// froze the game for minutes (Ocarina of Time, 25,163 lines: one frame waited 161 s). Such a game keeps the host's own policy (`DM_PSO_NOWAIT=1`: a frame's
/// draws wait at most `DM_PSO_NOWAIT_MS`, 50 ms, in all, then are skipped until built), but for [`PSO_NOWAIT_WAIT_TITLES`].
pub const PSO_NOWAIT_BIG_LIST_LINES: u64 = 10_000;

/// Games whose draws always wait for their pipeline by default, whatever the length of their seed list: passes drawn once (the race's environment cube map, its
/// lighting) are never drawn again when skipped, and the 3D scene stays black. Mario Kart 8 Deluxe and its Switch 2 edition. The player's row and
/// `pso_nowait=1` in the config still choose.
pub const PSO_NOWAIT_WAIT_TITLES: &[&str] = &["0100152000022000", "0400152000022000"];

pub(crate) fn pso_nowait_wait_title(tid: &str) -> bool {
    PSO_NOWAIT_WAIT_TITLES
        .iter()
        .any(|t| t.eq_ignore_ascii_case(tid.trim()))
}

/// `DM_PSO_NOWAIT`: a draw waits for its pipeline (`0`) unless the player, the config or a long seed list chose otherwise. An `env.txt` / harness `1` or `pso_nowait=1` in the config leaves the
/// host's policy; an explicit `0` (environment or `pso_nowait=0`) is kept whatever the list; otherwise a seed list over [`PSO_NOWAIT_BIG_LIST_LINES`] leaves the host's policy and any other game waits.
fn set_pso_nowait(ctx: &Ctx) {
    const VAR: &str = "DM_PSO_NOWAIT";
    let config = pso_nowait_config(ctx);
    if ctx.env.truthy(VAR) || config == Some("1") {
        return;
    }
    let explicit = ctx.env.get(VAR).filter(|s| !s.is_empty()).is_some() || config == Some("0");
    let wait_title = ctx.title_id().is_some_and(|t| pso_nowait_wait_title(&t));
    if !explicit
        && !wait_title
        && let Some(lines) = pso_seed_list_path(ctx)
            .ok()
            .and_then(|p| seed_list_lines(&p).ok())
            .filter(|&n| n > PSO_NOWAIT_BIG_LIST_LINES)
    {
        ctx.log(&format!(
            "game env: {VAR} left to the host (the seed list holds {lines} lines, more than {PSO_NOWAIT_BIG_LIST_LINES}: a draw waits at most 50 ms a frame for its pipeline and is skipped until it is built, instead of freezing the game; pso_nowait=0 in the config makes it wait)"
        ));
        return;
    }
    ctx.env.set(VAR, "0");
    if wait_title && !explicit {
        ctx.log("game env: DM_PSO_NOWAIT=0 for this game whatever its seed list (PSO_NOWAIT_WAIT_TITLES: a skipped draw leaves its 3D scene black)");
    } else {
        ctx.log("game env: DM_PSO_NOWAIT=0 (a draw waits for its pipeline instead of being skipped: a scene is never left black while it compiles)");
    }
}

/// What [`set_pso_nowait`] will choose for game `tid` when neither the player's row, `env.txt` nor the environment chose: `"1"` (the host's policy) for
/// `pso_nowait=1` in the config or a seed list over [`PSO_NOWAIT_BIG_LIST_LINES`] (not for [`PSO_NOWAIT_WAIT_TITLES`]), else `"0"` (a draw waits). The settings
/// sheet shows it as the row's default, so the seed list is the one the next boot will read (`shaderpack::predicted_seed_lines`): the sheet and the boot cannot
/// disagree (tests/contract_equivalence.rs).
pub fn pso_nowait_default(ctx: &Ctx, tid: &str) -> &'static str {
    if let Some(v) = pso_nowait_config(ctx) {
        return v;
    }
    if pso_nowait_wait_title(tid) {
        return "0";
    }
    let lines = crate::shaderpack::predicted_seed_lines(ctx, tid).unwrap_or(0);
    if lines > PSO_NOWAIT_BIG_LIST_LINES {
        "1"
    } else {
        "0"
    }
}

/// `pso_nowait=1` / `pso_nowait=0` in the config (trimmed), the one reading [`set_pso_nowait`] and [`pso_nowait_default`] share: any other value leaves the choice to the seed list.
fn pso_nowait_config(ctx: &Ctx) -> Option<&'static str> {
    match ctx.cfg.get_nonempty("pso_nowait").map(str::trim) {
        Some("1") => Some("1"),
        Some("0") => Some("0"),
        _ => None,
    }
}

// ---- the pipeline prewarm's share before the first frame -------------------------------------------------------------------------------------

/// The lines of the boot head the app's own library work counts when the seed list is longer (`prepare::boot_head_names`: the libraries checked again before a
/// game starts, and the order of « Préparer les shaders »). The engine's own prepare step builds every line by default ([`set_pso_prepare_percent`]).
pub const PSO_PREPARE_HEAD_LINES: u64 = 500;

/// The share of a seed list of `lines` data lines that makes its boot head: about [`PSO_PREPARE_HEAD_LINES`] lines. `None`
/// (all of it) when the list is not longer than that, else `ceil(500 * 100 / lines)` within 1..=99. A whole percent, so a list above 50,000
/// lines cannot go under 1%.
pub fn pso_head_percent(lines: u64) -> Option<u32> {
    if lines <= PSO_PREPARE_HEAD_LINES {
        return None;
    }
    let p = (PSO_PREPARE_HEAD_LINES * 100).div_ceil(lines);
    Some(p.clamp(1, 99) as u32)
}

/// The data lines of a prewarm list, counted as the host does (nvn_mtl.m `warm_parse`): a line ends in `\n` (or is the file's last piece) and counts unless it
/// is empty or starts with `#`. Streamed through a fixed 32 KiB buffer, as bytes, so nothing grows with the file and it need not be UTF-8. A gzip list
/// ([`crate::seedlist`]) is counted inflated. `Err` for a file that cannot be read (a damaged gzip stream included) and for a path that is not a file.
pub fn seed_list_lines(path: &Path) -> std::io::Result<u64> {
    if !fs::metadata(path)?.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "it is not a regular file",
        ));
    }
    crate::seedlist::count_rows(path).map(|r| r.data)
}

/// `DM_PSO_MANIFEST` in the environment: `Some(Ok(file))` the list the host reads instead of the one beside the shader map, `Some(Err)` for `off` (no list is read at all),
/// `None` when it names nothing (the list beside the map). Shared by [`pso_seed_list_path`] and the prediction (`shaderpack::predicted_seed_lines`).
pub(crate) fn pso_manifest_override(ctx: &Ctx) -> Option<Result<PathBuf, String>> {
    match ctx.env.get("DM_PSO_MANIFEST").filter(|s| !s.is_empty()) {
        Some(v) if v == "off" => Some(Err(
            "DM_PSO_MANIFEST=off: the host reads no prewarm list".to_string()
        )),
        Some(v) => Some(Ok(PathBuf::from(v))),
        None => None,
    }
}

/// The seed list the host reads, by its own rule (`warm_paths`): `DM_PSO_MANIFEST=<file>` alone, else `pso_manifest.tsv.gz` / `pso_manifest.tsv` BESIDE THE
/// SHADER MAP (`DM_NVN_SHMAP`, set by now), or in the game's pack folder without a map in the environment. `Err` carries the reason there is nothing to count
/// (`DM_PSO_MANIFEST=off`; no title).
fn pso_seed_list_path(ctx: &Ctx) -> Result<PathBuf, String> {
    if let Some(r) = pso_manifest_override(ctx) {
        return r;
    }
    if let Some(map) = ctx.env.get("DM_NVN_SHMAP").filter(|s| !s.is_empty()) {
        return Ok(crate::seedlist::seed_in(
            Path::new(&map).parent().unwrap_or(Path::new("")),
        ));
    }
    let tid = ctx.title_id().ok_or_else(|| "no shader map is set and the profile names no title id: there is no pack folder to look in".to_string())?;
    Ok(crate::seedlist::seed_in(&ctx.shader_packs.join(tid)))
}

/// "half" for 50, else "<n>%": the log's words for a share.
fn share_words(percent: u32) -> String {
    if percent == 50 {
        "half".to_string()
    } else {
        format!("{percent}%")
    }
}

/// Key in `Documents/gameapp.settings.tsv` for the app-wide « Préparation des pipelines » setting.
pub const PIPELINE_PREPARE_MODE_KEY: &str = "pipeline_prepare_mode";

/// App-wide « Préparation des pipelines » choice (`none` = Rien, `base` = Base, `all` = Tout).
/// Default is `Base` (including for missing/unknown values and upgrades from 0.2.8).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PipelinePrepareMode {
    None,
    Base,
    All,
}

impl PipelinePrepareMode {
    pub fn parse(raw: Option<&str>) -> Self {
        match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
            Some("none") => Self::None,
            Some("all") => Self::All,
            _ => Self::Base,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Base => "base",
            Self::All => "all",
        }
    }
}

/// Reads the app-wide `pipeline_prepare_mode` from `Documents/gameapp.settings.tsv` (default `Base`).
pub fn pipeline_prepare_mode(ctx: &Ctx) -> PipelinePrepareMode {
    PipelinePrepareMode::parse(
        crate::shaders::app_setting(ctx, PIPELINE_PREPARE_MODE_KEY).as_deref(),
    )
}

/// Whether Metal 4 hybrid pipelines are active in the resolved launch environment.
/// False when Metal 4 is off (`DM_PSO_MTL4=0`) or hybrids are off (`DM_PSO_HYBRID=0`).
pub fn pso_hybrids_active(ctx: &Ctx) -> bool {
    let mtl4_off = ctx.env.get("DM_PSO_MTL4").is_some_and(|v| v.trim() == "0");
    let hybrid_off = ctx
        .env
        .get("DM_PSO_HYBRID")
        .is_some_and(|v| v.trim() == "0");
    !mtl4_off && !hybrid_off
}

/// When `pso_mtl4` is on « Auto » (neither `DM_PSO_MTL4` nor `DM_PSO_HYBRID` explicitly chosen,
/// and `DM_PSO_PREBUILD` not explicitly forced to `1`) and the game's shader pack holds any text
/// pulling library (`*_bp.metal`), behave exactly like « Bases » (`DM_PSO_MTL4=1`,
/// `DM_PSO_HYBRID=0`, `DM_PSO_PREBUILD=0`): Metal 4 bases and archive stay on, hybrid pipelines
/// and speculative `pull_load` are disabled to avoid runtime Metal compiler freezes/OOM.
///
/// General rule deduced solely from the shader pack, never from a title ID.
/// Returns `true` when Auto switched to Bases.
pub fn apply_pso_mtl4_auto(ctx: &Ctx) -> bool {
    if ctx
        .env
        .get("DM_PSO_MTL4")
        .is_some_and(|v| !v.trim().is_empty())
        || ctx
            .env
            .get("DM_PSO_HYBRID")
            .is_some_and(|v| !v.trim().is_empty())
        || ctx
            .env
            .get("DM_PSO_PREBUILD")
            .is_some_and(|v| v.trim() == "1")
    {
        return false;
    }
    let pack = ctx
        .env
        .get("DM_MSL_DIR")
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .or_else(|| ctx.title_id().map(|t| ctx.shader_packs.join(t)));
    let Some(pack) = pack else {
        return false;
    };
    let chain = ctx.cfg.get_or("shader_chain", "");
    if !crate::shaderpack::pack_has_text_bp(&pack, chain) {
        return false;
    }
    ctx.env.set("DM_PSO_MTL4", "1");
    ctx.env.set("DM_PSO_HYBRID", "0");
    if ctx
        .env
        .get("DM_PSO_PREBUILD")
        .is_none_or(|v| v.trim().is_empty())
    {
        ctx.env.set("DM_PSO_PREBUILD", "0");
    }
    ctx.log(&format!(
        "game env: DM_PSO_MTL4=1 DM_PSO_HYBRID=0 DM_PSO_PREBUILD=0 (pso_mtl4=auto with text _bp.metal libraries in {}: using Bases mode to avoid runtime Metal compiler freezes)",
        pack.display()
    ));
    true
}

/// What the host prepares before the first frame, honoring priorities:
///   1. explicit environment (`env.txt`, per-game settings like `pso_head`, armed GPU archive
///      pre-compile, or harness): `DM_PSO_PREPARE` / `DM_PSO_PREPARE_PERCENT` already set;
///   2. `pso_prepare_percent=<n>` in the config (1..=100);
///   3. app-wide « Préparation des pipelines » (`pipeline_prepare_mode` in `gameapp.settings.tsv`,
///      default `base`):
///      - `none` (Rien): `DM_PSO_PREPARE=0` (game does not wait before frame 0);
///      - `base` (Base): head of the prewarm lists (~[`PSO_PREPARE_HEAD_LINES`] lines via
///        [`pso_head_percent`]) and no shader pairs before the first frame
///        (`DM_PSO_PREBUILD_HEAD=0` unless already set; remaining pairs still build behind the
///        game when hybrids are active and `DM_PSO_PREBUILD != 0`);
///      - `all` (Tout): all prewarm lists (`DM_PSO_PREPARE_PERCENT` unset) and all shader pairs
///        (`DM_PSO_PREBUILD_HEAD=all`) ONLY when Metal 4 hybrids are active and `DM_PSO_PREBUILD`
///        is not `0`. Never re-enables heavy text `_bp.metal` shaders.
///
/// Returns the percent it set.
pub fn set_pso_prepare_percent(ctx: &Ctx) -> Option<u32> {
    const PREPARE: &str = "DM_PSO_PREPARE";
    const VAR: &str = "DM_PSO_PREPARE_PERCENT";
    const HEAD: &str = "DM_PSO_PREBUILD_HEAD";
    const PREBUILD: &str = "DM_PSO_PREBUILD";

    let maybe_set_all_pairs = |ctx: &Ctx, reason: &str| {
        if !pso_hybrids_active(ctx)
            || ctx.env.get(PREBUILD).is_some_and(|v| v.trim() == "0")
            || ctx.env.get(HEAD).is_some_and(|v| !v.trim().is_empty())
        {
            return;
        }
        ctx.env.set(HEAD, "all");
        ctx.log(&format!("game env: {HEAD}=all ({reason})"));
    };

    let prepare_env = ctx
        .env
        .get(PREPARE)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if prepare_env.as_deref() == Some("0") {
        ctx.log(&format!(
            "game env: {PREPARE} left alone: it is already 0 (an env.txt line or harness chose it)"
        ));
        return None;
    }

    if let Some(have) = ctx.env.get(VAR).filter(|s| !s.trim().is_empty()) {
        ctx.log(&format!("game env: {VAR} left alone: it is already {have} (an env.txt line, the settings or a harness chose it)"));
        let short = have
            .trim()
            .parse::<u32>()
            .ok()
            .is_some_and(|p| (1..100).contains(&p));
        if !short {
            maybe_set_all_pairs(ctx, "every shader pair is prepared before the first frame");
        }
        return None;
    }

    if let Some(raw) = ctx.cfg.get_nonempty("pso_prepare_percent") {
        match raw.trim().parse::<u32>() {
            Ok(100) => {
                ctx.log(&format!("game env: {VAR} left alone: pso_prepare_percent=100 in the config (all of the prewarm lists is built before the first frame)"));
                maybe_set_all_pairs(
                    ctx,
                    "pso_prepare_percent=100: every shader pair is prepared before the first frame",
                );
                return None;
            }
            Ok(n) if (1..100).contains(&n) => {
                ctx.env.set(VAR, &n.to_string());
                ctx.log(&format!(
                    "game env: {VAR}={n} (pso_prepare_percent={n} in the config: only the first {} of the prewarm lists is built before the first frame, the rest in the background)",
                    share_words(n)
                ));
                return Some(n);
            }
            _ => ctx.log(&format!("game env: pso_prepare_percent={raw} in the config is not a whole number from 1 to 100: ignored")),
        }
    }

    match pipeline_prepare_mode(ctx) {
        PipelinePrepareMode::None => {
            if prepare_env.is_some() {
                ctx.log(&format!(
                    "game env: {PREPARE} left alone: it is already {} (overrides pipeline_prepare_mode=none)",
                    prepare_env.as_deref().unwrap_or("")
                ));
                return None;
            }
            ctx.env.set(PREPARE, "0");
            ctx.log(&format!(
                "game env: {PREPARE}=0 (pipeline_prepare_mode=none: the game does not wait before the first frame; the rest is prepared in the background)"
            ));
            None
        }
        PipelinePrepareMode::All => {
            ctx.log(&format!(
                "game env: {VAR} left alone: pipeline_prepare_mode=all (all of the prewarm lists is built before the first frame)"
            ));
            maybe_set_all_pairs(
                ctx,
                "pipeline_prepare_mode=all: every shader pair is prepared before the first frame",
            );
            None
        }
        PipelinePrepareMode::Base => {
            if pso_hybrids_active(ctx)
                && ctx.env.get(PREBUILD).is_none_or(|v| v.trim() != "0")
                && ctx.env.get(HEAD).is_none_or(|v| v.trim().is_empty())
            {
                ctx.env.set(HEAD, "0");
                ctx.log(&format!(
                    "game env: {HEAD}=0 (pipeline_prepare_mode=base: no shader pairs before the first frame; built behind the game if hybrids are active)"
                ));
            }
            let path = match pso_seed_list_path(ctx) {
                Ok(p) => p,
                Err(why) => {
                    ctx.log(&format!("game env: {VAR} left alone: {why}"));
                    return None;
                }
            };
            let lines = match seed_list_lines(&path) {
                Ok(n) => n,
                Err(e) => {
                    let what = if e.kind() == std::io::ErrorKind::NotFound {
                        "does not exist".to_string()
                    } else {
                        format!("could not be read ({e})")
                    };
                    ctx.log(&format!("game env: {VAR} left alone: the seed list {} {what}, so there is nothing to count and the host's default stays", path.display()));
                    return None;
                }
            };
            let Some(pct) = pso_head_percent(lines) else {
                ctx.log(&format!(
                    "game env: {VAR} left alone (pipeline_prepare_mode=base; the seed list holds {lines} lines, not more than {PSO_PREPARE_HEAD_LINES}: all of it is built before the first frame)"
                ));
                return None;
            };
            ctx.env.set(VAR, &pct.to_string());
            ctx.log(&format!(
                "game env: {VAR}={pct} (pipeline_prepare_mode=base; the seed list holds {lines} lines: about the first {PSO_PREPARE_HEAD_LINES} ({}) are built before the first frame, the rest in the background while the game runs)",
                share_words(pct)
            ));
            Some(pct)
        }
    }
}

// ---- leftovers -----------------------------------------------------------------------------------------------------------------------------

/// A new chain starts: nothing the previous one built may survive into this one (DECISIONS trap 39). The framework stamp goes first, so a chain that fails
/// half-way never offers to boot the OLD game's framework over the NEW game's files; then the rewritten modules, the flat folders, the multi-program / sibling
/// RomFS artifacts and the NSZ conversions a killed launch left.
pub fn invalidate_previous_build(ctx: &Ctx) {
    invalidate_previous_build_impl(ctx, false);
}

/// Same as [`invalidate_previous_build`], but preserves stage-1 sibling extraction directories
/// (`extract/program`, `extract/programs.txt`, `extract/romfs_programs`, `extract/programs`) when
/// resuming a paused build at stage >= 2 whose `extract/` matches the current game.
pub(crate) fn invalidate_previous_build_keeping_stage1(ctx: &Ctx) {
    invalidate_previous_build_impl(ctx, true);
}

fn invalidate_previous_build_impl(ctx: &Ctx, keep_stage1: bool) {
    if fs::remove_file(ctx.docs.framework_stamp()).is_ok() {
        ctx.log("chain start: framework stamp removed (a new build is under way)");
    }
    let extract = ctx
        .cfg
        .get("extract_out")
        .map(PathBuf::from)
        .unwrap_or_else(|| ctx.docs.extract());
    let patched = ctx
        .cfg
        .get("patched_dir")
        .map(PathBuf::from)
        .unwrap_or_else(|| extract.join("rewrite"));
    let mut dirs = vec![
        patched,
        extract.join("flat"),
        extract.join("flat_multi"),
        extract.join(crate::romfs_defaults::OVERLAY),
    ];
    let mut files = vec![extract.join("programs.tsv")];
    if !keep_stage1 {
        dirs.push(extract.join("program"));
        dirs.push(extract.join(crate::shaders::ROMFS_PROGRAMS));
        dirs.push(extract.join("programs"));
        dirs.push(extract.join("html"));
        files.push(extract.join(crate::assemble::PROGRAMS_TXT));
    }
    for sub in dirs {
        if is_dir(&sub) {
            rmtree(&sub);
            ctx.log(&format!(
                "chain start: {} removed (the previous game's output)",
                sub.display()
            ));
        }
    }
    for f in files {
        if fs::remove_file(&f).is_ok() {
            ctx.log(&format!(
                "chain start: {} removed (the previous game's output)",
                f.display()
            ));
        }
    }
    let nsz = ctx.docs.nsz_dir();
    if is_dir(&nsz) {
        for name in list_names(&nsz) {
            if fs::remove_file(nsz.join(&name)).is_ok() {
                ctx.log(&format!(
                    "chain start: leftover {name} removed from Documents/.nsz"
                ));
            }
        }
    }
}

/// `save_game_icon`: the game's icon (the extraction writes `Documents/extract/icon.jpg` from the control data) kept as `Documents/games/<id>/icon.jpg`: extract/ belongs
/// to the last game extracted, the library shows every game's.
pub fn save_game_icon(ctx: &Ctx) -> Option<PathBuf> {
    let tid = ctx.title_id()?;
    let src = Path::new(ctx.cfg.get_or("extract_out", "")).join("icon.jpg");
    if !is_file(&src) {
        return None;
    }
    let dir = ctx.docs.game_dir(&tid);
    let go = || -> std::io::Result<PathBuf> {
        fs::create_dir_all(&dir)?;
        crate::util::copy_atomic(&src, &dir.join("icon.jpg"))?; // this writer's own temporary name, not a shared `icon.jpg.tmp` (review r4 §4.1)
        let _ = fs::remove_file(dir.join("icon.none"));
        Ok(dir.join("icon.jpg"))
    };
    match go() {
        Ok(p) => {
            ctx.log(&format!("game icon: {}/icon.jpg", dir.display()));
            Some(p)
        }
        Err(e) => {
            ctx.log(&format!("game icon: not kept: {e}"));
            None
        }
    }
}

/// The title the app wrote in `name.txt`, on the first line, then the game's titles in the other languages. While both files say the same name, the name follows the app's language; once
/// they differ, somebody chose the name and it stays. The other titles are what the app finds the game by when a file is only known by its name (`GameEntry.otherNames`).
pub const AUTO_NAME_FILE: &str = "name.auto";

/// `title_langs` of the config, and what the app gives [`refresh_game_name`]: BCP-47 codes, the preferred one first, between commas.
fn languages(list: &str) -> Vec<&str> {
    list.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect()
}

/// Whether the app wrote the name `now` (trimmed), and not somebody. `auto`: the name `name.auto` says it wrote; without that file (0.2.7 made none) it is the title it would write today, or
/// the one 0.2.7 read. Another title of the game is then somebody's choice. `own`: this `control.nacp` is surely this game's (it was just built, or it is its slot's); otherwise a name that is
/// none of its titles is left alone.
fn is_ours(now: &str, auto: Option<&str>, title: &str, nacp: &[u8], own: bool) -> bool {
    let before = || hc_core::nacp::title_before_0_2_8(nacp).as_deref() == Some(now);
    if now.is_empty() || hc_core::nacp::looks_corrupt_title(now) {
        return own || before();
    }
    match auto {
        Some(a) => a == now && (own || hc_core::nacp::display_titles(nacp).iter().any(|t| t == a)),
        None => now == title || before(),
    }
}

/// The text of `name.txt`: empty without the file, `None` when it is not UTF-8. The app only ever wrote UTF-8, so somebody made that one (saved by a PC in its own encoding).
fn name_text(path: &Path) -> std::io::Result<Option<String>> {
    match fs::read(path) {
        Ok(b) => Ok(String::from_utf8(b).ok()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Some(String::new())),
        Err(e) => Err(e),
    }
}

/// Writes the game's title in the app's language in `dir` (`Documents/games/<id>`), with its other titles in `name.auto`, when `name.txt` is one the app wrote ([`is_ours`], `own` too).
/// Returns the new name, `None` when it stays: it says it already, somebody chose it, or this `control.nacp` has no title.
pub fn refresh_game_name(
    dir: &Path,
    nacp: &Path,
    langs: &str,
    own: bool,
) -> std::io::Result<Option<String>> {
    let Ok(nacp) = fs::read(nacp) else {
        return Ok(None);
    };
    let Some(title) = hc_core::nacp::display_title_for_languages(&nacp, &languages(langs)) else {
        return Ok(None);
    };
    let (name_path, auto_path) = (dir.join("name.txt"), dir.join(AUTO_NAME_FILE));
    let Some(now) = name_text(&name_path)? else {
        return Ok(None);
    };
    let auto_text = read_text(&auto_path).ok();
    let auto = auto_text
        .as_deref()
        .and_then(|t| t.lines().next())
        .map(str::trim)
        .filter(|t| !t.is_empty());
    if !is_ours(now.trim(), auto, &title, &nacp, own) {
        return Ok(None);
    }
    let renamed = title != now.trim();
    if renamed {
        // killed in between, no `name.auto` is left: the new name is then still known as the app's, and the file is made by the next look
        match fs::remove_file(&auto_path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        write_atomic(&name_path, title.as_bytes())?;
    }
    let mut lines = vec![title.clone()];
    for t in hc_core::nacp::display_titles(&nacp) {
        if !lines.contains(&t) {
            lines.push(t);
        }
    }
    let lines = lines.join("\n") + "\n";
    if renamed || auto_text.as_deref() != Some(lines.as_str()) {
        write_atomic(&auto_path, lines.as_bytes())?;
    }
    Ok(renamed.then_some(title))
}

/// The profile's `name` row (second column; a trailing `# comment` column is not part of it), or `None`.
fn profile_name(profile: &Path) -> Option<String> {
    let text = read_text(profile).ok()?;
    text.lines().find_map(|l| {
        let v = l.strip_prefix("name\t")?.split('\t').next()?.trim();
        (!v.is_empty() && !v.starts_with('#') && !hc_core::nacp::looks_corrupt_title(v))
            .then(|| v.to_string())
    })
}

/// At the end of a successful build, `Documents/games/<id>/name.txt` (the control data's title in the app's language, else the profile's `name` row) and
/// `source.txt` (the base name of the container that was built: the config's `game`, else its `nup` / `nsp`), for the library. A `name.txt` somebody chose is
/// never overwritten ([`refresh_game_name`]). Returns what was written, `(name.txt, source.txt)`.
pub fn save_game_identity(ctx: &Ctx) -> (Option<PathBuf>, Option<PathBuf>) {
    let Some(tid) = ctx.title_id() else {
        return (None, None);
    };
    let dir = ctx.docs.game_dir(&tid);
    if fs::create_dir_all(&dir).is_err() {
        ctx.log("game identity: not kept: the game's folder cannot be made");
        return (None, None);
    }
    let one_line = |s: &str| -> String {
        s.chars()
            .filter(|c| !c.is_control())
            .collect::<String>()
            .trim()
            .to_string()
    };
    let mut name_written = None;
    let name_path = dir.join("name.txt");
    let nacp = Path::new(ctx.cfg.get_or("extract_out", "")).join("control.nacp");
    match refresh_game_name(&dir, &nacp, ctx.cfg.get_or("title_langs", ""), true) {
        Ok(Some(n)) => {
            ctx.log(&format!("game identity: name.txt = {n}"));
            name_written = Some(name_path);
        }
        Err(e) => ctx.log(&format!("game identity: name.txt not kept: {e}")),
        Ok(None) => {
            let kept = match name_text(&name_path) {
                Ok(Some(now)) => {
                    !now.trim().is_empty() && !hc_core::nacp::looks_corrupt_title(&now)
                }
                Ok(None) | Err(_) => true, // not UTF-8, or it cannot be read: somebody's file
            };
            if kept {
                ctx.log("game identity: name.txt is already there, kept");
            } else if let Some(n) = profile_name(Path::new(ctx.cfg.get_or("profile", "")))
                .map(|n| one_line(&n))
                .filter(|n| !n.is_empty())
            {
                match write_atomic(&name_path, n.as_bytes()) {
                    Ok(()) => {
                        ctx.log(&format!("game identity: name.txt = {n}"));
                        name_written = Some(name_path);
                    }
                    Err(e) => ctx.log(&format!("game identity: name.txt not kept: {e}")),
                }
            }
        }
    }
    let mut source_written = None;
    let src = ["game", "nup", "nsp"]
        .iter()
        .filter_map(|k| ctx.cfg.get_nonempty(k))
        .find_map(|v| {
            let base = v.rsplit(['/', '\\']).next().unwrap_or("");
            let base = one_line(base);
            (!base.is_empty() && base != "-").then_some(base)
        });
    if let Some(s) = src {
        let p = dir.join("source.txt");
        match write_atomic(&p, s.as_bytes()) {
            Ok(()) => {
                ctx.log(&format!("game identity: source.txt = {s}"));
                source_written = Some(p);
            }
            Err(e) => ctx.log(&format!("game identity: source.txt not kept: {e}")),
        }
    }
    (name_written, source_written)
}

/// Removes extract/ExeFS (80 MB for Grizzy, more for a large game): only stage 2 and stage 3's split read it. Kept when the shaders are not there (the boot
/// builds them from it) and with `keep_exefs=1` (the harness's chain-only runs reuse it). Returns the bytes freed.
pub fn drop_exefs(ctx: &Ctx) -> u64 {
    let exe = ctx.cfg.get_or("exe_dir", "");
    if ctx.cfg.get_or("keep_exefs", "0") == "1" || exe.is_empty() || !is_dir(Path::new(exe)) {
        return 0;
    }
    let size = folder_bytes(Path::new(exe));
    rmtree(Path::new(exe));
    ctx.log(&format!("extract/ExeFS removed after the build ({:.1} MB): the game runs from the framework, flat/ and RomFS.img", size as f64 / 1048576.0));
    size
}

#[cfg(test)]
mod account_users_tests {
    use super::*;

    #[test]
    fn account_users_registry_parses_formats_and_validates_like_nxnative() {
        // v1 without nicknames
        let r1 = AccountUsersRegistry::parse("nxnative-users-1 03\n").unwrap();
        assert_eq!(r1.mask, 0x03);
        assert!(r1.nicknames.iter().all(Option::is_none));
        assert_eq!(r1.format(), "nxnative-users-1 03\n");

        // v2 with UTF-8 nicknames
        let r2 = AccountUsersRegistry::parse("nxnative-users-2 05\nname 1 Élodie\nname 3 Carol\n")
            .unwrap();
        assert_eq!(r2.mask, 0x05);
        assert_eq!(r2.nicknames[0].as_deref(), Some("Élodie"));
        assert_eq!(r2.nicknames[2].as_deref(), Some("Carol"));
        assert_eq!(
            r2.format(),
            "nxnative-users-2 05\nname 1 Élodie\nname 3 Carol\n"
        );

        // Invalid registries rejected
        assert!(AccountUsersRegistry::parse("").is_none());
        assert!(AccountUsersRegistry::parse("nxnative-users-1 02\n").is_none()); // bit 0 missing
        assert!(AccountUsersRegistry::parse("nxnative-users-1 100\n").is_none()); // > 8 users
        assert!(AccountUsersRegistry::parse("nxnative-users-1 03\nname 2 Bob\n").is_none()); // v1 w/ name
        assert!(AccountUsersRegistry::parse("nxnative-users-2 01\nname 2 Bob\n").is_none()); // slot not in mask
        assert!(AccountUsersRegistry::parse("nxnative-users-2 03\nname 2 A\nname 2 B\n").is_none()); // duplicate
        assert!(AccountUsersRegistry::parse("nxnative-users-2 03\nname 2  Bob\n").is_none()); // leading space
        assert!(AccountUsersRegistry::parse("nxnative-users-2 03\nname 2 Bob \n").is_none()); // trailing space
        assert!(!AccountUsersRegistry::is_valid_nick(&"a".repeat(33)));
        assert!(AccountUsersRegistry::is_valid_nick(&"a".repeat(32)));
        assert!(!AccountUsersRegistry::is_valid_nick("ab\x07cd"));
    }

    #[test]
    fn set_game_env_registers_dm_user_and_creates_per_user_save_dir() {
        let d = crate::testutil::TempDir::new("multi-user-env");
        let tid = "010015100B514000";
        let gdir = d.join("games").join(tid);
        fs::create_dir_all(&gdir).unwrap();
        let prof = d.join("profile.tsv");
        fs::write(&prof, format!("title_id\t{tid}\n")).unwrap();

        let mut ctx = Ctx::builder(d.path()).build();
        ctx.cfg = crate::config::Config::parse(&format!("profile={}\n", prof.display()));
        ctx.env.set("DM_USER", "3");
        set_game_env(&ctx);

        let save = gdir.join("save");
        let users = gdir.join("save.users");
        let save3 = gdir.join("save_user3");
        assert!(save.is_dir());
        assert!(save3.is_dir());
        assert_eq!(fs::read_to_string(&users).unwrap(), "nxnative-users-1 05\n");

        // Preserves existing nicknames when adding another user
        fs::write(&users, "nxnative-users-2 05\nname 3 Carol\n").unwrap();
        let mut ctx2 = Ctx::builder(d.path()).build();
        ctx2.cfg = crate::config::Config::parse(&format!("profile={}\n", prof.display()));
        ctx2.env.set("DM_USER", "2");
        set_game_env(&ctx2);
        assert!(gdir.join("save_user2").is_dir());
        assert_eq!(
            fs::read_to_string(&users).unwrap(),
            "nxnative-users-2 07\nname 3 Carol\n"
        );

        // Refuses to overwrite corrupt .users
        fs::write(&users, "corrupt-file\n").unwrap();
        assert!(AccountUsersRegistry::ensure_user_registered(&save, 4).is_err());
        assert_eq!(fs::read_to_string(&users).unwrap(), "corrupt-file\n");
    }

    #[test]
    fn set_game_env_sets_glslc_capture_without_making_the_folder() {
        // a game with no glslc_capture_route (DOA Xtreme 3 Scarlet): the switch is on, the folder is left to the hook's first capture
        let d = crate::testutil::TempDir::new("p0b-glslc");
        let tid = "01009CC00C97C000";
        let gdir = d.join("games").join(tid);
        fs::create_dir_all(&gdir).unwrap();
        let prof = d.join("profile.tsv");
        fs::write(&prof, format!("title_id\t{tid}\n")).unwrap();
        let mut ctx = Ctx::builder(d.path()).build();
        ctx.cfg = crate::config::Config::parse(&format!("profile={}\n", prof.display()));
        set_game_env(&ctx);
        assert_eq!(
            ctx.env.get("DM_GLSLC_CAPTURE").as_deref(),
            Some(gdir.join("glslc_capture").to_string_lossy().as_ref())
        );
        assert!(!gdir.join("glslc_capture").exists());
    }

    #[test]
    fn set_game_env_exports_sdcard_restart_handoff_and_glslc_capture() {
        let d = crate::testutil::TempDir::new("p0b-env");
        let tid = "010042000A986000";
        let gdir = d.join("games").join(tid);
        fs::create_dir_all(&gdir).unwrap();
        let prof = d.join("profile.tsv");
        fs::write(
            &prof,
            format!("title_id\t{tid}\nglslc_capture_route\t30\t1:A\n"),
        )
        .unwrap();

        // First boot: DM_SDCARD, DM_RESTART_OUT, DM_GLSLC_CAPTURE set; no DM_LAUNCH_PARAM
        let mut ctx = Ctx::builder(d.path()).build();
        ctx.cfg = crate::config::Config::parse(&format!("profile={}\n", prof.display()));
        set_game_env(&ctx);
        assert_eq!(
            ctx.env.get("DM_SDCARD").as_deref(),
            Some(d.join("sdmc").to_string_lossy().as_ref())
        );
        assert_eq!(
            ctx.env.get("DM_RESTART_OUT").as_deref(),
            Some(gdir.join("restart_param.bin").to_string_lossy().as_ref())
        );
        assert!(ctx.env.get("DM_LAUNCH_PARAM").is_none());
        assert_eq!(
            ctx.env.get("DM_GLSLC_CAPTURE").as_deref(),
            Some(gdir.join("glslc_capture").to_string_lossy().as_ref())
        );
        assert!(gdir.join("glslc_capture").is_dir());

        // Simulate oe::RestartProgram writing restart_param.bin -> next boot consumes it into DM_LAUNCH_PARAM
        fs::write(gdir.join("restart_param.bin"), b"payload123").unwrap();
        let mut ctx2 = Ctx::builder(d.path()).build();
        ctx2.cfg = crate::config::Config::parse(&format!("profile={}\n", prof.display()));
        set_game_env(&ctx2);
        assert_eq!(
            ctx2.env.get("DM_LAUNCH_PARAM").as_deref(),
            Some(gdir.join("launch_param.bin").to_string_lossy().as_ref())
        );
        assert_eq!(
            fs::read(gdir.join("launch_param.bin")).unwrap(),
            b"payload123"
        );
        assert!(!gdir.join("restart_param.bin").exists());
    }

    /// The heap check's copy of a fetched profile holds only `game.tsv`: the cache's `vk_capture.tsv` still turns the capture on.
    #[test]
    fn vk_capture_is_found_beside_any_of_the_games_tables() {
        let d = crate::testutil::TempDir::new("vk-capture-sources");
        let tid = "010049900F546002";
        let (docs, bundle) = (d.join("Documents"), d.join("app"));
        let ctx = Ctx::builder(&docs).bundle(&bundle).build();
        let own = docs.join("profile.tsv");
        crate::testutil::write(ctx.docs.derived_dir(tid).join("game.tsv"), "title_id\tx\n");
        let found = |t: Option<&str>| has_vk_capture(&ctx, t, Some(&own));
        assert!(!found(Some(tid)));
        for dir in [
            ctx.docs.profiles_cache().join(tid),
            bundle.join("dm/games").join(tid),
            ctx.docs.derived_dir(tid),
        ] {
            let table = dir.join("vk_capture.tsv");
            crate::testutil::write(&table, "0027c151bf2237b0\n");
            assert!(found(Some(tid)) && !found(None), "{}", dir.display());
            fs::remove_file(&table).unwrap();
        }
        crate::testutil::write(docs.join("vk_capture.tsv"), "0027c151bf2237b0\n");
        assert!(found(None), "beside the profile itself");
    }

    #[test]
    fn set_game_env_exports_system_dir_html_album_and_events() {
        let d = crate::testutil::TempDir::new("p1a-env");
        let tid = "0100152000022000";
        let gdir = d.join("games").join(tid);
        fs::create_dir_all(&gdir).unwrap();
        fs::create_dir_all(d.join("system").join("save").join("8000000000000030")).unwrap();
        fs::create_dir_all(d.join("extract").join("html").join("html0")).unwrap();
        let prof = d.join("profile.tsv");
        fs::write(&prof, format!("title_id\t{tid}\n")).unwrap();

        let mut ctx = Ctx::builder(d.path()).build();
        ctx.cfg = crate::config::Config::parse(&format!("profile={}\n", prof.display()));
        set_game_env(&ctx);

        assert_eq!(
            ctx.env.get("DM_SYSTEM_DIR").as_deref(),
            Some(d.join("system").to_string_lossy().as_ref())
        );
        assert_eq!(
            ctx.env.get("DM_HTML").as_deref(),
            Some(d.join("extract").join("html").to_string_lossy().as_ref())
        );
        assert_eq!(
            ctx.env.get("DM_ALBUM_DIR").as_deref(),
            Some(d.join("album").to_string_lossy().as_ref())
        );
        assert_eq!(
            ctx.env.get("DM_EVENTS").as_deref(),
            Some(d.join("gameapp.events.ndjson").to_string_lossy().as_ref())
        );
        // Neither vk_capture nor pso/ present yet
        assert!(ctx.env.get("DM_VK_CAPTURE").is_none());
        assert!(ctx.env.get("DM_PSO_BUNDLE").is_none());

        // When profile has vk_capture.tsv and game has pso/applegpu_g18p.mtl4a, both are wired
        fs::write(d.join("vk_capture.tsv"), "0027c151bf2237b0\n").unwrap();
        let pso_dir = gdir.join("pso");
        fs::create_dir_all(&pso_dir).unwrap();
        fs::write(pso_dir.join("applegpu_g18p.mtl4a"), b"mtl4").unwrap();
        let mut ctx3 = Ctx::builder(d.path()).build();
        ctx3.cfg = crate::config::Config::parse(&format!("profile={}\n", prof.display()));
        set_game_env(&ctx3);
        assert_eq!(
            ctx3.env.get("DM_VK_CAPTURE").as_deref(),
            Some(gdir.join("vk_capture").to_string_lossy().as_ref())
        );
        assert!(gdir.join("vk_capture").is_dir());
        assert_eq!(
            ctx3.env.get("DM_PSO_BUNDLE").as_deref(),
            Some(pso_dir.to_string_lossy().as_ref())
        );
    }
}

#[cfg(test)]
mod fitted_modules_tests {
    use super::*;

    /// Renders the table's own row, as the real one does.
    struct Renders;
    impl crate::adapters::ProfileDeriver for Renders {
        fn derive(&self, _: &crate::ctx::View<'_>) -> crate::error::Result<PathBuf> {
            unreachable!()
        }
        fn render(
            &self,
            _: &crate::ctx::View<'_>,
            tid: &str,
            profile: &Path,
        ) -> crate::error::Result<()> {
            fs::write(
                profile,
                format!("title_id\t{tid}\nmodules\tmain subsdk2 sdk\nmem_alias\t0x2\n"),
            )?;
            Ok(())
        }
    }

    /// The list of modules made for this version goes with profile.tsv through a table corrected on the device, is read by the boot, and never goes into another
    /// title's profile or a pack's.
    #[test]
    fn a_rendered_again_profile_keeps_the_version_s_modules() {
        const TID: &str = "0100CCCC00000000";
        let d = std::env::temp_dir().join(format!("ibuilder-fitted-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        let profile = d.join("profile.tsv");
        let rendered = format!("title_id\t{TID}\nmodules\tmain subsdk2 sdk\nmem_alias\t0x1\n");
        let fitted = with_fitted_modules(&rendered, "main subsdk0 sdk");
        assert_eq!(
            fitted,
            format!(
                "title_id\t{TID}\n{FITTED_MODULES_NOTE}\nmodules\tmain subsdk0 sdk\nmem_alias\t0x1\n"
            )
        );
        // made again from the same text, it stands once
        assert_eq!(with_fitted_modules(&fitted, "main subsdk0 sdk"), fitted);
        fs::write(&profile, &fitted).unwrap();
        assert_eq!(
            fitted_modules(&profile, TID).as_deref(),
            Some("main subsdk0 sdk")
        );
        assert_eq!(fitted_modules(&profile, "0100DDDD00000000"), None);

        let mut ctx = Ctx::builder(&d).build();
        ctx.cfg.set("profile", profile.to_string_lossy());
        ctx.adapters.profile = std::sync::Arc::new(Renders);
        let flat = d.join("flat");
        fs::create_dir_all(&flat).unwrap();
        fs::write(flat.join("main.fixups.tsv"), "").unwrap();
        // the boot's list, `flat/` missing one of them included (it is then reported)
        assert_eq!(
            profile_modules_in(&ctx, &flat).as_deref(),
            Some("main subsdk0 sdk")
        );
        let derived = d.join("profile-derived").join(TID);
        render_profile(&ctx, &derived, TID).unwrap();
        let text = fs::read_to_string(&profile).unwrap();
        assert_eq!(
            text,
            format!(
                "title_id\t{TID}\n{FITTED_MODULES_NOTE}\nmodules\tmain subsdk0 sdk\nmem_alias\t0x2\n"
            )
        );
        // a pack's table takes over with its own list
        fs::create_dir_all(&derived).unwrap();
        fs::write(derived.join("from-pack.txt"), "").unwrap();
        render_profile(&ctx, &derived, TID).unwrap();
        let text = fs::read_to_string(&profile).unwrap();
        assert!(
            text.contains("\nmodules\tmain subsdk2 sdk\n") && !text.contains(FITTED_MODULES_NOTE),
            "{text}"
        );
        let _ = fs::remove_dir_all(&d);
    }
}
