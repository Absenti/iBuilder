//! Everything the chain decides about a game's runtime profile and address space around the stage workers: the modules the profile loads, the first-boot heap
//! sizing (`presize_heap`, trap 46), the engine's heap check done by the phone's own last boot (`apply_heap_check`, GAME-APP.md §8.9, with the engine's
//! `heap_signals` / `depth_signal`), the alias region sized from the address space (trap 47), the address-space check (trap 44), the save and temp folders the
//! engine aborts without (trap 32), the share of the pipeline prewarm built before the first frame (about 500 lines, `DM_PSO_PREPARE_PERCENT`), the previous build's
//! leftovers (trap 39) and the per-game icon.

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
    let all = profile_modules(ctx)?;
    let text = read_text(&table_dir(ctx, &ctx.title_id()?)?.join("game.tsv")).ok()?;
    Some(version_modules(&text, &all, |m| {
        is_file(&dir.join(m)) || is_file(&dir.join(format!("{m}.fixups.tsv")))
    }))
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
    let req: Vec<i128> = find_hex_after(log, "SetHeapSize OOM: req 0x");
    if let Some(&maxreq) = req.iter().max() {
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
    if req.is_empty()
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

/// Takes back a 1 GB `stdalloc_cap` the heap check set by comparing a run's alias region with the profile's size instead of the one the run had (versions up to 0.2.4): its
/// note says more was used than the region holds, or the last boot had a larger region than the one compared, where that cap has no use. Only the value the heap check itself wrote goes, with its note: a cap from
/// the game's table or set by hand stays. A cap still needed comes back with the next run that fills its region. True when it went.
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
    if let Err(e) = write_atomic(&gtsv, (kept.join("\n") + "\n").as_bytes()) {
        ctx.log(&format!(
            "heap check: [RED] could not write {}: {e}",
            gtsv.display()
        ));
        return false;
    }
    if let Err(e) = render_profile(ctx, &pdir, tid) {
        // the table goes back as it was, so the next boot tries again: without its note nothing would
        let back = write_atomic(&gtsv, text.as_bytes());
        ctx.log(&format!(
            "heap check: [RED] the profile could not be rendered without its stdalloc_cap: {e}{}",
            if back.is_ok() {
                ""
            } else {
                "; [RED] the table could not be put back"
            }
        ));
        return false;
    }
    ctx.log("heap check: stdalloc_cap 0x40000000 removed: an earlier check set it by mistake (it compared the run with the profile's alias region, not the larger one the run had)");
    true
}

fn same(a: &str, b: &str) -> bool {
    match (parse_int0(a), parse_int0(b)) {
        (Some(x), Some(y)) => x == y,
        _ => a == b,
    }
}

/// Render `profile.tsv` again after the game table changed (`pd.render` with `DM_GAMES_DIR` naming the derived folder's parent).
fn render_profile(ctx: &Ctx, pdir: &Path, tid: &str) -> Result<(), String> {
    ctx.env.set(
        "DM_GAMES_DIR",
        &pdir.parent().unwrap_or(Path::new("")).to_string_lossy(),
    );
    let profile = ctx
        .cfg
        .get("profile")
        .map(PathBuf::from)
        .ok_or("no profile in the config")?;
    ctx.adapters
        .profile
        .render(&ctx.view(), tid, &profile)
        .map_err(|e| e.to_string())
}

/// `presize_heap`: before a game's FIRST boot on this device, its heap region is sized for the largest heap ANY game can ask for: its application pool (a heap
/// comes out of the pool, so no SetHeapSize can be larger). The provisional profile's layout gave the heap 128 MB and a large alias region; a game that sets a big
/// heap (South Park: 3.14 GB) stopped on `SetHeapSize OOM` at its first boot and played only after the heap check fixed the profile at the next launch. With room in
/// the address space (an iPhone on iOS 27 leaves ~64 GB in one hole) the block grows around the alias region the profile has, so a game that maps its memory instead
/// (Unity) keeps every byte it had; without that room, only a game whose survey found `main sets a heap` gets the heap region out of the alias region. Only for a
/// provisional profile, only when no boot of the game has been seen and no heap check ran (trap 46). Returns {key: value} set.
pub fn presize_heap(ctx: &Ctx) -> BTreeMap<String, i128> {
    let none = BTreeMap::new();
    let Some(tid) = ctx.title_id() else {
        return none;
    };
    let pdir = ctx.docs.derived_dir(&tid);
    let gtsv = pdir.join("game.tsv");
    if !is_file(&gtsv) || !last_guest_run(&ctx.docs.guest_log(), &tid).is_empty() {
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
    } else if text.contains("sets a heap") && reserve - 0x1000_0000 - stack - heap >= 0x4000_0000 {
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

/// Removes an orphan `Documents/profile-derived/<tid>/game.tsv` left by an older build that copied the bundled table on a clean boot without any
/// heap-check signal. Only deletes the copy when it is byte-for-byte identical to `dm/games/<tid>/game.tsv` in the bundle and carries no `# heap check`
/// note, leaving any table with real signals, user edits, unknown games, or sibling files (such as `shader_map.tsv`) untouched.
pub fn prune_orphan_derived_table(ctx: &Ctx) -> bool {
    let Some(tid) = ctx.title_id() else {
        return false;
    };
    let pdir = ctx.docs.derived_dir(&tid);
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

/// `apply_heap_check`: the engine's heap check, done by the boots themselves (docs/GAME-APP.md §8.9). The NSP script on a Mac boots a game with a provisional profile
/// until its first heap request and turns what the host logs into profile keys (mem_alias / mem_reserve when the heap did not fit, app_pool for a Unity game with no
/// heap, depth_mode). Here the phone's own last boot of the game is that run: if its guest log has a signal the profile does not already follow, the derived profile
/// (`Documents/profile-derived/<id>/game.tsv`) takes the keys, under a `# heap check` note, and profile.tsv is rendered again, so the next boot has the layout the game
/// asked for. Returns the keys it changed ({} for none).
pub fn apply_heap_check(ctx: &Ctx) -> BTreeMap<String, String> {
    let none = BTreeMap::new();
    let Some(tid) = ctx.title_id() else {
        return none;
    };
    let run = last_guest_run(&ctx.docs.guest_log(), &tid);
    drop_mistaken_stdalloc_cap(ctx, &tid, &run);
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

/// `set_alias_size`: the alias region sized from the address space this launch has, not only from the profile (trap 47). On a Switch it is 64 GB and games lay their
/// own regions out for that much; an iPhone used to leave an app ~4 GB of addresses, so the engine gives it the profile's (4.375 GB for a provisional one), and a
/// game that reserves more address space than that gets nothing back and writes through the failure (South Park: The Fractured but Whole: an 8 GB region in its static
/// constructors, `CRASH sig=11 addr=0x20000ffff`). On iOS 27 an app has ~64 GB in one hole below 2^39: DM_ALIAS_SIZE (hle_svc.c, an engine switch) makes the alias
/// region up to 48 GB of it, keeping 12 GB beside the block. Addresses only: the memory pool still bounds what is mapped. Not when the block was taken at launch
/// (DM_AS_AT: its size is fixed) or the switch is set.
pub fn set_alias_size(ctx: &Ctx) -> Option<i128> {
    if ctx.env.truthy("DM_AS_AT") || ctx.env.truthy("DM_ALIAS_SIZE") {
        return None;
    }
    let profile = PathBuf::from(ctx.cfg.get_or("profile", ""));
    let reserve = profile_hex(&profile, "mem_reserve");
    let alias = profile_hex(&profile, "mem_alias");
    let mut kept = None;
    if let Some(tid) = ctx.title_id()
        && alias > 0
    {
        kept = learn_alias(ctx, &tid, alias);
        if kept.is_some_and(|k| k <= alias) {
            ctx.log("alias region: the profile's, not a larger one: this game needs its address space for GPU buffers (sparse textures), not for its alias region");
            return None;
        }
    }
    let largest = ctx.mem.address_space()?.largest as i128;
    if reserve == 0 || alias == 0 || alias >= reserve {
        return None;
    }
    let g = |v: i128| v as f64 / GIB as f64;
    let Some(want) = alias_for_hole(reserve, alias, largest) else {
        ctx.log(&format!("alias region: the profile's {:.3} GB ({:.1} GB free in one piece leaves no room for more)", g(alias), g(largest)));
        return None;
    };
    // what the game used, when a larger region left its GPU buffers no addresses; never more than fits
    let want = kept.map_or(want, |k| k.min(want));
    ctx.env.set("DM_ALIAS_SIZE", &format!("{want:#x}"));
    ctx.log(&format!(
        "alias region: {:.0} GB instead of the profile's {:.3} GB (DM_ALIAS_SIZE {want:#x}; {:.1} GB free in one piece): a game that reserves address space as on a Switch gets it",
        g(want),
        g(alias),
        g(largest)
    ));
    Some(want)
}

/// Titles whose alias region `set_alias_size` leaves at the profile's size from their first boot. Mario Kart World (0400C3F00006E000) uses ~2.5 GB of its alias region
/// but makes placement-sparse textures of several GB each: with a 43 GB alias region the process ran out of addresses after ~30 s (`FATAL sparse upload staging`, an
/// 8 MB Metal buffer refused with 1.6 MB left in one piece); with the profile's 4 GB it played for minutes. Any other game that does the same is found by its own crash
/// ([`ran_out_of_addresses`]) and remembered in `Documents/games/<id>/alias-keep`.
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

/// The last boot's guest log `run` (`last_guest_run`) ended out of addresses with an alias region larger than the profile's `profile_alias` bytes.
pub fn ran_out_of_addresses(run: &str, profile_alias: i128) -> bool {
    let e = run_end(run);
    e.alias > profile_alias && e.crashed && e.gone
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

/// `set_alias_size`'s arithmetic, pure: the alias region a launch gets from a `largest`-byte hole for a profile of `reserve` / `alias` bytes (up to `ALIAS_TARGET`, keeping
/// `ALIAS_MARGIN` beside the block, whole GB), or `None` when that is not more than the profile's. The memory advisory (`memfit`) predicts the next boot's region with it.
pub fn alias_for_hole(reserve: i128, alias: i128, largest: i128) -> Option<i128> {
    if reserve == 0 || alias == 0 || alias >= reserve {
        return None;
    }
    let rest = reserve - alias;
    let want = std::cmp::min(ALIAS_TARGET, largest - rest - ALIAS_MARGIN) & !((1i128 << 30) - 1);
    (want > alias).then_some(want)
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
    let profile = PathBuf::from(ctx.cfg.get_or("profile", ""));
    let mut reserve = profile_hex(&profile, "mem_reserve");
    if reserve != 0 {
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

/// `set_game_env`: the folders the engine's own iOS front makes and names before the guest runs (dm/ios/Sources/main.m set_data_env): DM_SAVE and DM_TEMP, under
/// `Documents/games/<title id>/` (Documents/ itself when the profile names no title). Without DM_SAVE the host does not answer "no save data": h_fs_MountSave calls
/// die() the moment the game mounts its save (device runs of 2026-11-17, pids 8546 and 8549). The folders are created here: the engine mkdirs a missing save only for
/// the read-only mount. A value already in the environment wins (a harness may point somewhere else).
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
    // The shared-font stand-ins (dm/font/: standard.ttf, the Chinese/Korean cuts, nintendo_ext.ttf): the engine's note "Shared fonts on iOS" (docs/reference/services.md, found on every game on iOS):
    // without them `GetSharedFontLoadState` says "not loaded" and a game that waits for the font never gets past its boot (device log, 2026-11-19: Mario Kart 8 Deluxe, black screen,
    // "[RED] cannot open the standard shared font"). The app's bundle carries them in dm/font/ (scripts/build-app.sh); a DM_FONT_DIR already set (a harness, env.txt) wins.
    let fonts = ctx.bundle.join("dm").join("font");
    if !ctx.env.truthy("DM_FONT_DIR") && is_dir(&fonts) && is_file(&fonts.join("standard.ttf")) {
        ctx.env.set("DM_FONT_DIR", &fonts.to_string_lossy());
        ctx.log(&format!(
            "game env: DM_FONT_DIR={} (the shared-font stand-ins)",
            fonts.display()
        ));
    }
    crate::diag::host_env(ctx);
    // Libraries and pipelines the game needs and the machine has not compiled yet: by default the host builds them in the background and SKIPS the draws that need them ("its draws skipped meanwhile"),
    // which on a first visit of a track leaves the whole 3D scene black while the HUD draws (device log, 2026-11-19, Mario Kart 8 Deluxe: 112 libraries compiled from source in 15.6 s at the start of a race).
    // A game that is visible and hitches for a few seconds is better than one that cannot be seen: DM_PSO_NOWAIT=0 makes the draw WAIT for its pipeline. `pso_nowait=1` in the config, or a DM_PSO_NOWAIT
    // already set (a harness, env.txt), keeps the host's own choice; once "Prepare the shaders" has compiled the game's libraries nothing is waited for either way.
    set_pso_nowait(ctx);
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
}

/// A seed list longer than this is only partly built before the first frame ([`PSO_PREPARE_HEAD_LINES`]) and leaves thousands of pipelines and libraries to the game itself: there a draw
/// that WAITS for its pipeline froze the game for minutes (device log 2026-11-20, Ocarina of Time, 25,163 seed lines: frame 4342 waited 161 s for 262 libraries, 942 s of host-blocked frames in a
/// 44 min session). So for such a game the host keeps its own policy (`DM_PSO_NOWAIT=1`, the engine's default on iOS: a frame's draws wait at most `DM_PSO_NOWAIT_MS`, 50 ms, in all, and a draw
/// whose pipeline is still building is skipped until it is built in the background). Among the 177 seed lists of the engine tree only Ocarina's is longer; Mario Kart 8 Deluxe (1,516) kept the wait (its list has grown since: [`PSO_NOWAIT_WAIT_TITLES`]).
pub const PSO_NOWAIT_BIG_LIST_LINES: u64 = 10_000;

/// Games whose draws always wait for their pipeline by default, whatever the length of their seed list: skipping a draw leaves their 3D scene black, as passes drawn once (the race's
/// environment cube map, its lighting) are never drawn again. Mario Kart 8 Deluxe: black at the start of a race (device log 2026-11-19), and again once its seed list grew past
/// [`PSO_NOWAIT_BIG_LIST_LINES`] (device logs 2026-12-06: 20,233 and 36,307 lines left `DM_PSO_NOWAIT` to the host, the race was black; with `DM_PSO_NOWAIT=0` it rendered).
/// The player's row and `pso_nowait=1` in the config still choose.
pub const PSO_NOWAIT_WAIT_TITLES: &[&str] = &["0100152000022000"];

fn pso_nowait_wait_title(tid: &str) -> bool {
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

/// What [`set_pso_nowait`] will choose for game `tid` when neither the player's row nor `env.txt` nor the environment chose: `"1"` (the host's policy: a draw waits at most 50 ms a frame,
/// then is skipped) for `pso_nowait=1` in the config or a seed list over [`PSO_NOWAIT_BIG_LIST_LINES`] (not for a game of [`PSO_NOWAIT_WAIT_TITLES`]), else `"0"` (a draw waits). The settings sheet's row shows this as its default
/// (`settings::write_launcher_settings`), so the sheet says what the game does and a player can choose the other value (the app writes only a value that differs from the default;
/// review r4 follow-up B3). The seed list is the one the host will read at the next boot: `shaderpack::predicted_seed_lines` runs the boot's own steps dry (the pack's top-up and
/// refresh with every one of their conditions, the map the host is pointed at, `DM_PSO_MANIFEST`), so the sheet and the boot cannot disagree (tests/contract_equivalence.rs).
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

/// The number of prewarm lines the host builds BEFORE the first frame when the seed list is longer: the owner's decision of 2026-11-20 ("limit it to 500 shaders"). Field log behind it
/// (iPhone 15 Pro, Ocarina of Time, 25,163 seed lines): with 50% before the first frame every Play compiled 13,066 lines (9,124 libraries) in 1,061-1,708 s, and the system's Metal compile cache
/// kept only about 5,500-5,800 of them between sessions, so that wait came back at every Play. The rest of the lists is built by the host's background pass while the game runs (engine patch 0412's
/// tail), and a draw that needs a pipeline not built yet waits for it (`DM_PSO_NOWAIT=0`; for a list over [`PSO_NOWAIT_BIG_LIST_LINES`] at most 50 ms a frame, see [`set_pso_nowait`]).
pub const PSO_PREPARE_HEAD_LINES: u64 = 500;

/// The share the host takes for a seed list of `lines` data lines so that about [`PSO_PREPARE_HEAD_LINES`] of them are built before the first frame: `None` when the list is not longer than that
/// (all of it, the host's default), else `ceil(500 * 100 / lines)` within 1..=99. The host's knob is a whole percent of its TASKS (a render task stands for one or two lines), so the head is about
/// 500 lines, not exactly: 25,163 lines give 2 (about 500 lines), 1,516 give 33 (about 500), and a list above 50,000 lines cannot go under 1% (about 1% of it).
pub fn pso_head_percent(lines: u64) -> Option<u32> {
    if lines <= PSO_PREPARE_HEAD_LINES {
        return None;
    }
    let p = (PSO_PREPARE_HEAD_LINES * 100).div_ceil(lines);
    Some(p.clamp(1, 99) as u32)
}

/// The data lines of a prewarm list, counted the way the host counts them (nvn_mtl.m `warm_parse`: `pipeline prewarm list <path>: N lines`): a line is what ends in `\n` (or the file's last
/// piece), and it counts unless it is empty or starts with `#`. Streamed through a fixed 32 KiB buffer and compared byte by byte, so nothing grows with the file, a line of any length or any bytes
/// (the file is not required to be UTF-8, which the host's own reader is) costs the same, and a damaged file is at worst a long read, never an allocation. A gzip list (`pso_manifest.tsv.gz`,
/// [`crate::seedlist`]) is counted inflated. `Err` for a file that cannot be opened or read (a damaged gzip stream included), and for a path that is not a file.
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

/// The seed list the host reads, by its own rule (`warm_paths`): `DM_PSO_MANIFEST=<file>` alone, else `pso_manifest.tsv.gz` / `pso_manifest.tsv` BESIDE THE SHADER MAP (`DM_NVN_SHMAP`, which `set_shader_pack` /
/// `set_shader_map` have set by now: the game's pack folder `Documents/shaders/<id>/`, or the folder of the derived map when there is no pack). Without a shader map in the environment, the
/// game's pack folder. `Err` carries the reason there is nothing to count (`DM_PSO_MANIFEST=off`: no list is read at all; no title).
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

/// `DM_PSO_PREPARE_PERCENT` (engine patch 0412): how much of the prewarm lists (this device's own `pso_user.tsv` first, then the profile's seed list: engine patch 0413) the host builds BEFORE the first frame; the rest goes
/// to a background pass while the game runs. The app aims at about [`PSO_PREPARE_HEAD_LINES`] lines before the first frame (see [`pso_head_percent`]), whatever the game: the first Play starts in
/// seconds to a couple of minutes instead of half an hour for Ocarina of Time (25,163 seed lines, 13,066 of them built before the first frame at 50%: 1,061-1,708 s on an iPhone 15 Pro).
///
/// The choice, in this order (each outcome is one log line):
///   1. a `DM_PSO_PREPARE_PERCENT` already in the environment wins (an env.txt line, the settings, a harness): left alone, as `DM_PSO_NOWAIT` and `DM_FONT_DIR`;
///   2. `pso_prepare_percent=<n>` in the config, a whole number 1..=100: `100` leaves the host's default, any other `n` is set (whatever the length of the list: it is the player's or the harness's word);
///      a value that is not such a number is said and ignored;
///   3. otherwise the seed list decides: more than [`PSO_PREPARE_HEAD_LINES`] data lines (see [`seed_list_lines`]) sets [`pso_head_percent`]; not more leaves the host's default (all of it). A list
///      that is absent, is not a file or cannot be read sets nothing and says why: never fatal, the boot goes on with the host's own default. `pso_user.tsv` is not counted (the host applies the
///      percent to both lists, so a long learned list makes the head somewhat longer than 500 lines).
///
/// `DM_PSO_PREPARE_TAIL` is not set: the host's default (the background pass builds the rest) stays. Returns the percent it set.
pub fn set_pso_prepare_percent(ctx: &Ctx) -> Option<u32> {
    const VAR: &str = "DM_PSO_PREPARE_PERCENT";
    if let Some(have) = ctx.env.get(VAR).filter(|s| !s.is_empty()) {
        ctx.log(&format!("game env: {VAR} left alone: it is already {have} (an env.txt line, the settings or a harness chose it)"));
        return None;
    }
    if let Some(raw) = ctx.cfg.get_nonempty("pso_prepare_percent") {
        match raw.trim().parse::<u32>() {
            Ok(100) => {
                ctx.log(&format!("game env: {VAR} left alone: pso_prepare_percent=100 in the config (all of the prewarm lists is built before the first frame, as before)"));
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
            _ => ctx.log(&format!("game env: pso_prepare_percent={raw} in the config is not a whole number from 1 to 100: ignored, the seed list decides")),
        }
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
            "game env: {VAR} left alone (the seed list holds {lines} lines, not more than {PSO_PREPARE_HEAD_LINES}: all of it is built before the first frame)"
        ));
        return None;
    };
    ctx.env.set(VAR, &pct.to_string());
    ctx.log(&format!(
        "game env: {VAR}={pct} (the seed list holds {lines} lines: about the first {PSO_PREPARE_HEAD_LINES} ({}) are built before the first frame, the rest in the background while the game runs)",
        share_words(pct)
    ));
    Some(pct)
}

// ---- leftovers -----------------------------------------------------------------------------------------------------------------------------

/// `invalidate_previous_build`: a new chain starts: nothing the previous one built may survive into this one (DECISIONS trap 39). The framework stamp goes first, so a
/// chain that fails half-way can never leave the screen offering to boot the OLD game's framework over the NEW game's files; the rewritten modules and the flat folder
/// go too, so a module this game lacks cannot be taken from the last one; NSZ conversions a killed launch left behind are swept.
pub fn invalidate_previous_build(ctx: &Ctx) {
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
    for sub in [patched, extract.join("flat")] {
        if is_dir(&sub) {
            rmtree(&sub);
            ctx.log(&format!(
                "chain start: {} removed (the previous game's output)",
                sub.display()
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

/// Sidecar storing the last auto-generated title written to `name.txt`, so language changes can
/// refresh auto-generated titles without ever overwriting a user's manual rename.
pub const AUTO_NAME_FILE: &str = "name.auto";

/// The game's display name from a `control.nacp`, decoded through the shared reader in
/// [`hc_core::nacp`] (supports both legacy uncompressed Format0 and compressed Format1 tables).
/// American English (entry 0) wins, else the first valid entry. `None` for a file that is missing,
/// too short, damaged, or has no valid title.
pub fn nacp_title(path: &Path) -> Option<String> {
    hc_core::nacp::display_title_from_path(path)
}

/// The game's localized display name from a `control.nacp` for the given ordered BCP-47 languages
/// (e.g. `["zh-Hans-CN", "en-US"]`). Falls back to `en-US`, `en-GB`, then any other valid entry.
pub fn nacp_title_for_languages(path: &Path, preferred: &[&str]) -> Option<String> {
    hc_core::nacp::display_title_from_path_for_languages(path, preferred)
}

/// Parse a comma-separated `app_lang` config value into non-empty trimmed BCP-47 tags.
fn preferred_languages(cfg_val: &str) -> Vec<&str> {
    cfg_val
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect()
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

/// `save_game_identity`: at the end of a successful build, `Documents/games/<id>/name.txt` (the game's display name: the control data's title localized for `app_lang` when set, else the profile's `name` row) and
/// `source.txt` (the base name of the container that was built: the config's `game`, else its `nup` / `nsp`), each written atomically, so the library can show the game by its name and
/// attach the container file to it. A valid, non-empty `name.txt` whose contents differ from `name.auto` (a user's manual rename or a pre-existing valid name) is never overwritten; an empty,
/// clearly corrupt (`U+FFFD` / control chars), or untouched auto-generated `name.txt` is updated when a clean title is available. Returns what was written, `(name.txt, source.txt)`.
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
    let auto_path = dir.join(AUTO_NAME_FILE);
    let existing = read_text(&name_path).ok();
    let existing_trimmed = existing.as_deref().map(str::trim).unwrap_or("");
    let existing_corrupt =
        !existing_trimmed.is_empty() && hc_core::nacp::looks_corrupt_title(existing_trimmed);
    let auto_recorded = read_text(&auto_path).ok();
    let is_auto_managed = !existing_trimmed.is_empty()
        && !existing_corrupt
        && auto_recorded
            .as_deref()
            .is_some_and(|a| !a.trim().is_empty() && a.trim() == existing_trimmed);
    let keep_name = !existing_trimmed.is_empty() && !existing_corrupt && !is_auto_managed;
    if keep_name {
        ctx.log("game identity: name.txt is already there, kept");
    } else {
        let langs = preferred_languages(ctx.cfg.get_or("app_lang", ""));
        let name = nacp_title_for_languages(
            &Path::new(ctx.cfg.get_or("extract_out", "")).join("control.nacp"),
            &langs,
        )
        .or_else(|| profile_name(Path::new(ctx.cfg.get_or("profile", ""))));
        if let Some(n) = name
            .map(|n| one_line(&n))
            .filter(|n| hc_core::nacp::valid_cached_title(n).is_some())
        {
            if is_auto_managed && n == existing_trimmed {
                ctx.log("game identity: name.txt already matches localized NACP title");
            } else {
                match write_atomic(&name_path, n.as_bytes()) {
                    Ok(()) => {
                        let _ = write_atomic(&auto_path, n.as_bytes());
                        if existing_corrupt {
                            ctx.log(&format!("game identity: corrupt name.txt repaired = {n}"));
                        } else if is_auto_managed {
                            ctx.log(&format!("game identity: name.txt localized = {n}"));
                        } else {
                            ctx.log(&format!("game identity: name.txt = {n}"));
                        }
                        name_written = Some(name_path);
                    }
                    Err(e) => ctx.log(&format!("game identity: name.txt not kept: {e}")),
                }
            }
        } else if existing_corrupt {
            ctx.log("game identity: name.txt looks corrupt, no valid replacement found");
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

/// `drop_exefs`: extract/ExeFS (the game's code as extracted: 80 MB for Grizzy, more for a large game) is read by stage 2 and by stage 3's shader split only. Once the
/// framework is signed and the game has its shader library, nothing reads it: the boot takes flat/, the framework and RomFS.img, and a rebuild extracts it again. Kept
/// when the shaders are not there (the boot builds them from it) and with `keep_exefs=1` (the harness's chain-only runs reuse it). Returns the bytes freed.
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
