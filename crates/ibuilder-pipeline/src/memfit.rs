//! Does a game's memory fit THIS device? The game page's memory advisory (informational: it never stops a game from being played).
//!
//! Nothing here is a constant of our own: every threshold is the engine's or this pipeline's, so the verdict says what the next boot will actually do.
//!
//! **Memory (the jetsam limit).** iOS ends an app whose `phys_footprint` reaches its limit; `os_proc_available_memory()` is the room left to it (0 where there is no
//! limit: the simulator, a Mac, so no verdict there). At start the engine decides where the guest's memory lives (`hle_svc.c` `guest_file_init` / `guest_file_wanted` /
//! `guest_host_margin`, engine docs/reference/memory.md « iOS ends the app once the guest's touched pages reach its memory limit » and « The guest stayed anonymous when its
//! pool fitted the room but the host's memory did not »):
//!
//! * `margin = app_pool × GUEST_HOST_PCT / 100` (half the pool, or `DM_GUEST_FILE_HOST`): the host's own memory (Metal's copies of the textures, render targets, staging)
//!   beside the guest's pages. The engine measured it at 0.13 to 1.33 times the pool and sized the margin so that pool + margin covers every game it measured.
//! * `pool + margin <= room`: the guest stays anonymous memory, it all counts against the limit and fits → **fits**.
//! * otherwise the guest goes in sparse files (out of the footprint, the kernel writes them out when it needs the room): what still counts is the host's own memory, the
//!   margin. `margin <= room` → **tight** (it plays with its memory on the storage; Mario Kart World, a 9 GB pool, held 14 minutes at 5,663 MB under a 6,143 MiB limit);
//!   `margin > room` → **will not fit** (the host's memory alone is expected to reach the limit).
//! * the files need `DM_GUEST_FILE_MIN_FREE` (2 GB) free on the disk at start (or what the system can purge, which is not read here: under half of it they are refused
//!   whatever it is), or the guest stays anonymous; under `pool + 2 GB` the engine warns that the game may be stopped when the disk fills (exit 87) → tight.
//! * `DM_GUEST_FILE=1/0` in env.txt forces the files on or off, as in the engine.
//!
//! `room` is `os_proc_available_memory()` NOW, in the app's library: the boot reads it a little later with less of the app's interface in memory, so this is on the safe
//! side. The figure shown as "what the app gets" is the ceiling, room + footprint now.
//!
//! **Address space.** The engine takes the guest's block in ONE reservation (`hle_svc.c` `mem_init_once`): `mem_reserve - mem_alias + alias in use`, plus
//! `mem_alias_align - page` of alignment padding ([`guest_block`]). The alias in use is what this pipeline gives the next boot: `DM_ALIAS_SIZE` from env.txt, else the profile's when the
//! block is taken at launch (`sys::vm::reserve_decision`: ceiling under 5 GiB, `DM_AS_AT`, `set_alias_size` does nothing), else [`crate::profile::alias_for_hole`] of the
//! largest free hole (up to 48 GB on a 64 GB extended address space). Then, as `profile::check_address_space` judges it: block <= largest hole → fits; larger with
//! Extended Virtual Addressing → tight (« may stop »); larger without it → will not fit (« will most likely stop at startup », iOS grants one reservation of about 6 GiB
//! there); a block taken at launch shrinks in 128 MB steps (`sys::vm::reserve_block`) → tight, unless even its floor (`plan_reserve`: the part that is not alias region and
//! 256 MB) is over the 6 GiB iOS grants one reservation without the entitlements → will not fit.
//!
//! **Documented titles** ([`TITLE_NOTES`]): numbers the engine's game notes (dm/games/<id>/README.md) give, as conditions: the address the game reaches in its alias region
//! (the region in use must hold it), a measured footprint (more than the room → will not fit), the ceiling at which the note says the game comes close to the limit.

use crate::layout::Docs;
use crate::memory::{AddressSpace, MemSource};
use crate::tsv::{game_table_dir, table_int};
use crate::util::{GIB, MIB, parse_int0, read_text};
use std::collections::BTreeMap;
use std::path::Path;

/// `hle_svc.c` `GUEST_HOST_PCT`: the host's margin, in percent of the memory pool.
pub const GUEST_HOST_PCT: u64 = 50;
/// `hle_svc.c` `guest_file_init`: `DM_GUEST_FILE_MIN_FREE`'s default, the disk room the guest files need at start (and the stop threshold while playing).
pub const GUEST_FILE_MIN_FREE: u64 = 2 << 30;
/// `hle_svc.c` `mem_init_once`'s iOS message: « reservations over 6 GiB require com.apple.developer.kernel.increased-memory-limit … or … extended-virtual-addressing ».
pub const IOS_SINGLE_RESERVATION: u64 = 6 << 30;
/// The page `hle_svc.c` trims the alignment padding by (`getpagesize()` on an Apple arm64 device).
pub const HOST_PAGE: i128 = 0x4000;

/// `hle_svc.c` `mem_init_once`: the bytes of the one reservation the engine makes for the guest, `reserve - profile_alias + alias_in_use` and the alignment padding of
/// `mem_alias_align` (`alignment - page`). Shared by `profile::check_address_space` and the advisory so both judge the same block.
pub fn guest_block(reserve: i128, profile_alias: i128, alias_in_use: i128, align: i128) -> i128 {
    let pad = if align > 0 {
        (align - HOST_PAGE).max(0)
    } else {
        0
    };
    (reserve - profile_alias).max(0) + alias_in_use.max(0) + pad
}

/// How bad it is, in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    /// a fact shown beside the verdict, which does not change it
    Info,
    Fits,
    Tight,
    NoFit,
}

impl Level {
    pub fn word(self) -> &'static str {
        match self {
            Level::Info => "info",
            Level::Fits => "fits",
            Level::Tight => "tight",
            Level::NoFit => "nofit",
        }
    }
}

/// One reason: a stable code the app words, and two byte figures (what is needed, what there is; their meaning is the code's).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reason {
    pub level: Level,
    pub code: &'static str,
    pub a: u64,
    pub b: u64,
}

/// What a documented title needs, from its engine game note. Only the figures the note gives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TitleNote {
    pub tid: &'static str,
    /// the highest address the game reaches in its alias region (bytes from its start): the alias region in use must hold it
    pub alias_reach: Option<u64>,
    /// a measured peak footprint
    pub footprint: Option<u64>,
    /// that footprint was measured on an iPhone (else on a Mac)
    pub footprint_on_iphone: bool,
    /// the note says the game comes close to the limit at this ceiling or under
    pub near_limit_ceiling: Option<u64>,
    /// (address space the game's allocator asks for, what the engine's cap gives it in the profile's alias region)
    pub alloc_request: Option<(u64, u64)>,
    /// the note reports the game played on an iPhone
    pub ran_on_iphone: bool,
    pub source: &'static str,
}

const fn gib_hundredths(h: u64) -> u64 {
    h * GIB / 100
}

/// The documented cases. Each figure is the README's (GB there is 2^30, as the engine's logs print it).
pub const TITLE_NOTES: &[TitleNote] = &[
    // Breath of the Wild: « An 8 GB iPhone gives the app about 3.4 GB (… stayed at 3,375 MB) »; « 2.7–2.9 GB resident » in the first shrine (Mac); « comes close to that limit ».
    TitleNote {
        tid: "01007EF00011E000",
        alias_reach: None,
        footprint: Some(gib_hundredths(290)),
        footprint_on_iphone: false,
        near_limit_ceiling: Some(3375 * MIB),
        alloc_request: None,
        ran_on_iphone: true,
        source: "dm/games/01007EF00011E000/README.md#memory",
    },
    // Trails in the Sky 2nd Chapter: « one address region of 11.27 GB, 0x2d1400000 … at alias +1.00 GB »; « An iPhone's (2.38 GB here, 6 GB of address space in all without
    // the extended addressing entitlement) cannot ». The note assumed the profile's alias region: a launch whose alias region is grown from a 64 GB hole holds it.
    TitleNote {
        tid: "01007A2027548000",
        alias_reach: Some(GIB + 0x2_d140_0000),
        footprint: Some(gib_hundredths(240)),
        footprint_on_iphone: false,
        near_limit_ceiling: None,
        alloc_request: None,
        ran_on_iphone: false,
        source: "dm/games/01007A2027548000/README.md#memory",
    },
    // Pokémon Legends: Z-A: « Playable on the iPhone at 30 fps with a memory footprint of about 2 GB »; StandardAllocator 12 GB → 3.94 GB (the host's cap).
    TitleNote {
        tid: "0100F43008C44000",
        alias_reach: None,
        footprint: Some(2 * GIB),
        footprint_on_iphone: true,
        near_limit_ceiling: None,
        alloc_request: Some((12 * GIB, gib_hundredths(394))),
        ran_on_iphone: true,
        source: "dm/games/0100F43008C44000/README.md#memory",
    },
    // Pokémon Legends: Arceus: StandardAllocator « over 32 GB of address space, which the host gives 4.06 GB »; « iOS is untested ».
    TitleNote {
        tid: "01001F5010DFA000",
        alias_reach: None,
        footprint: None,
        footprint_on_iphone: false,
        near_limit_ceiling: None,
        alloc_request: Some((32 * GIB, gib_hundredths(406))),
        ran_on_iphone: false,
        source: "dm/games/01001F5010DFA000/README.md",
    },
    // A Little to the Left: without its cap the alias high-water mark reached +4.26 GB of 4.375 and the game crashed on an iPhone 17 Pro; with `stdalloc_cap` 2 GB it
    // ends at « +3.51 GB with 1.26 GB mapped »; « about 2.06 GB resident on the Mac in the first level ».
    TitleNote {
        tid: "0100354017668000",
        alias_reach: Some(gib_hundredths(351)),
        footprint: Some(gib_hundredths(206)),
        footprint_on_iphone: false,
        near_limit_ceiling: None,
        alloc_request: None,
        ran_on_iphone: true,
        source: "dm/games/0100354017668000/README.md#memory",
    },
];

pub fn title_note(tid: &str) -> Option<&'static TitleNote> {
    TITLE_NOTES
        .iter()
        .find(|n| n.tid.eq_ignore_ascii_case(tid.trim()))
}

/// The device, measured.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Device {
    /// `os_proc_available_memory()` now: the room to the limit; 0 = no limit known
    pub available: u64,
    /// `phys_footprint` now
    pub footprint: u64,
    /// free bytes on the volume of Documents (the guest files go in the app's temporary folder, on the same volume)
    pub disk_free: u64,
    pub space: Option<AddressSpace>,
}

impl Device {
    /// What this app may use in all: the room plus what it uses now.
    pub fn ceiling(&self) -> u64 {
        if self.available == 0 {
            0
        } else {
            self.available + self.footprint
        }
    }
}

/// The game's memory keys (`hle_profile.c` names).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GameMem {
    pub app_pool: u64,
    pub mem_reserve: u64,
    pub mem_alias: u64,
    pub mem_alias_align: u64,
}

impl GameMem {
    /// From a `game.tsv`'s text (`table_int`: the first row with a value; 0 when absent).
    pub fn from_table(text: &str) -> GameMem {
        let k = |name: &str| table_int(text, name, 0).max(0) as u64;
        GameMem {
            app_pool: k("app_pool"),
            mem_reserve: k("mem_reserve"),
            mem_alias: k("mem_alias"),
            mem_alias_align: k("mem_alias_align"),
        }
    }
}

/// The engine switches that change the decision, from env.txt.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Overrides {
    /// `DM_GUEST_FILE`: `atoi(e) > 0`
    pub guest_file: Option<bool>,
    pub guest_file_host: Option<u64>,
    pub guest_file_min_free: Option<u64>,
    pub alias_size: Option<u64>,
}

/// `hle_svc.c` `env_size`'s syntax: a number in base 0 with an optional K / M / G suffix.
fn env_size(s: &str) -> Option<u64> {
    let s = s.trim();
    let (body, shift) = match s.chars().last()? {
        'G' | 'g' => (&s[..s.len() - 1], 30),
        'M' | 'm' => (&s[..s.len() - 1], 20),
        'K' | 'k' => (&s[..s.len() - 1], 10),
        _ => (s, 0),
    };
    let v = parse_int0(body)?;
    (v >= 0).then(|| (v as u64).checked_shl(shift)).flatten()
}

impl Overrides {
    pub fn from_values(v: &BTreeMap<String, String>) -> Overrides {
        let get = |k: &str| v.get(k).map(|s| s.trim()).filter(|s| !s.is_empty());
        Overrides {
            // atoi(): the leading digits, 0 when there are none
            guest_file: get("DM_GUEST_FILE").map(|s| {
                s.chars()
                    .take_while(|c| c.is_ascii_digit())
                    .collect::<String>()
                    .parse::<u64>()
                    .unwrap_or(0)
                    > 0
            }),
            guest_file_host: get("DM_GUEST_FILE_HOST").and_then(env_size),
            guest_file_min_free: get("DM_GUEST_FILE_MIN_FREE").and_then(env_size),
            // set_alias_size / plan_reserve read it with parse_int0 and only when it is set (truthy)
            alias_size: get("DM_ALIAS_SIZE")
                .filter(|s| *s != "0")
                .and_then(parse_int0)
                .filter(|v| *v > 0)
                .map(|v| v as u64),
        }
    }
}

/// The verdict and the figures behind it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Fit {
    /// `None`: no verdict (no memory limit on this host, or no profile for the game)
    pub level: Option<Level>,
    pub ceiling: u64,
    pub room: u64,
    pub pool: u64,
    pub margin: u64,
    /// the engine will put the guest in files
    pub files: Option<bool>,
    pub block: u64,
    pub largest: u64,
    pub alias: u64,
    pub extended: bool,
    /// worst first
    pub reasons: Vec<Reason>,
    pub source: Option<&'static str>,
}

impl Fit {
    /// `key TAB value` lines, then `reason TAB level TAB code TAB a TAB b` per reason (worst first), the export's text (`ibuilder_memory_fit`).
    pub fn to_tsv(&self) -> String {
        let mut s = String::new();
        let mut kv = |k: &str, v: String| {
            s.push_str(k);
            s.push('\t');
            s.push_str(&v);
            s.push('\n');
        };
        kv(
            "level",
            self.level
                .map(|l| l.word())
                .unwrap_or("unknown")
                .to_string(),
        );
        kv("ceiling", self.ceiling.to_string());
        kv("room", self.room.to_string());
        kv("pool", self.pool.to_string());
        kv("margin", self.margin.to_string());
        kv(
            "files",
            match self.files {
                Some(true) => "1".into(),
                Some(false) => "0".into(),
                None => String::new(),
            },
        );
        kv("block", self.block.to_string());
        kv("largest", self.largest.to_string());
        kv("alias", self.alias.to_string());
        kv("extended", (self.extended as u8).to_string());
        kv("source", self.source.unwrap_or("").to_string());
        for r in &self.reasons {
            kv(
                "reason",
                format!("{}\t{}\t{}\t{}", r.level.word(), r.code, r.a, r.b),
            );
        }
        s
    }
}

/// The verdict for a game on a device: pure. `game` is `None` when no profile table was found.
pub fn assess(
    dev: &Device,
    game: Option<&GameMem>,
    ov: &Overrides,
    note: Option<&TitleNote>,
) -> Fit {
    let mut fit = Fit {
        ceiling: dev.ceiling(),
        room: dev.available,
        source: note.map(|n| n.source),
        ..Fit::default()
    };
    if dev.available == 0 {
        fit.reasons.push(Reason {
            level: Level::Info,
            code: "no_limit",
            a: 0,
            b: 0,
        });
        return fit;
    }
    let Some(g) = game else {
        fit.reasons.push(Reason {
            level: Level::Info,
            code: "no_profile",
            a: 0,
            b: 0,
        });
        return fit;
    };
    let room = dev.available;
    let mut rs: Vec<Reason> = Vec::new();
    let r = |level, code, a, b| Reason { level, code, a, b };

    // ---- memory: hle_svc.c guest_file_init
    if g.app_pool > 0 {
        let pool = g.app_pool;
        let margin = ov.guest_file_host.unwrap_or(pool * GUEST_HOST_PCT / 100);
        let need = pool + margin;
        fit.pool = pool;
        fit.margin = margin;
        let min_free = ov.guest_file_min_free.unwrap_or(GUEST_FILE_MIN_FREE);
        let wanted = ov.guest_file.unwrap_or(need > room);
        // guest_files_map refuses the files (the guest stays anonymous) when f_bavail is under min_free AND (the space the system can purge is too, OR f_bavail is under
        // half of min_free). The purgeable figure is not read here, so only the second case is certain; between the two the files may be refused, and `disk_low` says so.
        let files = wanted && dev.disk_free >= min_free / 2;
        fit.files = Some(files);
        if files {
            if margin > room {
                rs.push(r(Level::NoFit, "host_over", margin, room));
            } else if need > room {
                rs.push(r(Level::Tight, "files", need, room));
            } else {
                rs.push(r(Level::Fits, "files_forced", need, room));
            }
            // guest_file_init's red line: the files may take up to the pool, and the game is stopped under min_free left
            if dev.disk_free < pool + min_free {
                rs.push(r(Level::Tight, "disk_low", pool + min_free, dev.disk_free));
            }
        } else if need > room {
            let code = if wanted {
                "disk_refused"
            } else if ov.guest_file == Some(false) {
                "files_off"
            } else {
                "over"
            };
            rs.push(r(Level::NoFit, code, need, room));
            if wanted {
                rs.push(r(Level::Info, "disk_short", min_free, dev.disk_free));
            }
        } else {
            rs.push(r(Level::Fits, "fits", need, room));
        }
    } else {
        rs.push(r(Level::Info, "no_pool", 0, 0));
    }

    // ---- what the game's note measured
    if let Some(n) = note {
        if let Some(fp) = n.footprint {
            if fp > room {
                rs.push(r(Level::NoFit, "measured_over", fp, room));
            } else if n.near_limit_ceiling.is_some_and(|c| fit.ceiling <= c) {
                rs.push(r(Level::Tight, "near_limit", fp, fit.ceiling));
            } else {
                rs.push(r(
                    Level::Info,
                    if n.footprint_on_iphone {
                        "measured_iphone"
                    } else {
                        "measured_mac"
                    },
                    fp,
                    room,
                ));
            }
        }
        if !n.ran_on_iphone {
            rs.push(r(Level::Info, "untested_iphone", 0, 0));
        }
    }

    // ---- address space: hle_svc.c mem_init_once, as profile::check_address_space judges it
    match dev.space {
        Some(space) if g.mem_reserve > 0 => {
            fit.largest = space.largest;
            fit.extended = space.extended;
            let early = crate::sys::vm::reserve_decision(true, fit.ceiling)
                == crate::sys::vm::ReserveWhen::AfterDlopen;
            let profile_alias = g.mem_alias as i128;
            let alias = if let Some(a) = ov.alias_size {
                a as i128
            } else if early {
                profile_alias
            } else {
                crate::profile::alias_for_hole(
                    g.mem_reserve as i128,
                    profile_alias,
                    space.largest as i128,
                )
                .unwrap_or(profile_alias)
            };
            let block = guest_block(
                g.mem_reserve as i128,
                profile_alias,
                alias,
                g.mem_alias_align as i128,
            )
            .max(0) as u64;
            fit.alias = alias.max(0) as u64;
            fit.block = block;
            if let Some(reach) = note.and_then(|n| n.alias_reach) {
                if fit.alias < reach {
                    rs.push(r(Level::NoFit, "alias_short", reach, fit.alias));
                } else {
                    rs.push(r(Level::Info, "alias_holds", reach, fit.alias));
                }
            }
            if let Some((asked, capped)) = note.and_then(|n| n.alloc_request) {
                rs.push(r(
                    Level::Info,
                    "alloc_capped",
                    asked,
                    if alias > profile_alias {
                        asked.min(fit.alias)
                    } else {
                        capped
                    },
                ));
            }
            // sys::vm::plan_reserve: a block taken at launch shrinks down to the part that is not alias region and 256 MB of alias region, no further
            let floor = (g.mem_reserve.saturating_sub(g.mem_alias)) + 0x1000_0000;
            if block <= space.largest {
                rs.push(r(Level::Fits, "block_fits", block, space.largest));
            } else if early && !space.extended && floor > IOS_SINGLE_RESERVATION {
                // even the smallest block is over the one reservation iOS grants without the entitlements (hle_svc.c's « reserve guest AS » message)
                rs.push(r(Level::NoFit, "block_no_hole", floor, space.largest));
            } else if early {
                rs.push(r(Level::Tight, "block_early", block, space.largest));
            } else if space.extended {
                rs.push(r(Level::Tight, "block_no_hole_now", block, space.largest));
            } else {
                rs.push(r(Level::NoFit, "block_no_hole", block, space.largest));
            }
        }
        Some(_) => rs.push(r(Level::Info, "no_layout", 0, 0)),
        None => rs.push(r(Level::Info, "no_address_space", 0, 0)),
    }

    // worst first; a stable order among equals (the order above)
    rs.sort_by_key(|r| std::cmp::Reverse(r.level));
    fit.level = rs
        .iter()
        .map(|r| r.level)
        .filter(|l| *l != Level::Info)
        .max();
    fit.reasons = rs;
    fit
}

/// The game's `game.tsv` where the pipeline looks for it (`tsv::game_table_dir`: Documents/profile-derived, the bundle's dm/games, Documents/profiles-cache).
pub fn game_mem(docs: &Docs, bundle: &Path, tid: &str) -> Option<GameMem> {
    let d = game_table_dir(&docs.profile_derived(), bundle, tid)?;
    read_text(&d.join("game.tsv"))
        .ok()
        .map(|t| GameMem::from_table(&t))
}

/// The verdict for title `tid` on this device as `mem` measures it, with the profile and env.txt the next boot will read.
pub fn assess_game(docs: &Docs, bundle: &Path, tid: &str, mem: &dyn MemSource) -> Fit {
    let tid = tid.trim().to_uppercase();
    let m = mem.mem();
    let dev = Device {
        available: m.available,
        footprint: m.footprint,
        disk_free: m.free,
        space: mem.address_space(),
    };
    let game = if tid.is_empty() {
        None
    } else {
        game_mem(docs, bundle, &tid)
    };
    let mut ov = Overrides::from_values(&crate::settings::env_file_values(
        docs,
        (!tid.is_empty()).then_some(tid.as_str()),
    ));
    // set_alias_size keeps these games at a smaller alias region: predict that one
    if ov.alias_size.is_none()
        && let Some(a) = game.as_ref().map(|g| g.mem_alias).filter(|&a| a > 0)
    {
        ov.alias_size = crate::profile::kept_alias(docs, &tid, a as i128).map(|k| k as u64);
    }
    assess(&dev, game.as_ref(), &ov, title_note(&tid))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::FakeMem;
    use crate::testutil::{TempDir, write};

    const SW1: GameMem = GameMem {
        app_pool: 0xCD50_0000,
        mem_reserve: 0x1_4000_0000,
        mem_alias: 0x1_1800_0000,
        mem_alias_align: 0,
    };
    const SW2: GameMem = GameMem {
        app_pool: 0x2_4000_0000,
        mem_reserve: 0x1_4000_0000,
        mem_alias: 0x1_1800_0000,
        mem_alias_align: 0,
    };
    const ONE_GB: GameMem = GameMem {
        app_pool: 0x4000_0000,
        mem_reserve: 0x1_4000_0000,
        mem_alias: 0x1_1800_0000,
        mem_alias_align: 0,
    };
    const BOTW: GameMem = GameMem {
        app_pool: 0xCD50_0000,
        mem_reserve: 0x1_0000_0000,
        mem_alias: 0x1000_0000,
        mem_alias_align: 0,
    };
    const TRAILS2: GameMem = GameMem {
        app_pool: 0xCD50_0000,
        mem_reserve: 0x1_4000_0000,
        mem_alias: 0x9800_0000,
        mem_alias_align: 0,
    };
    const ZA: GameMem = GameMem {
        app_pool: 0xCD50_0000,
        mem_reserve: 0x1_4000_0000,
        mem_alias: 0x1_1000_0000,
        mem_alias_align: 0,
    };
    const LEFT: GameMem = GameMem {
        app_pool: 0xCD50_0000,
        mem_reserve: 0x1_4000_0000,
        mem_alias: 0x1_1800_0000,
        mem_alias_align: 0,
    };

    /// The user's iPhone 15 Pro: increased memory limit and extended addressing in effect (« as-reserve: skipped -- this process may use 6.50 GB … 6132 MiB ceiling »,
    /// « as-census …: free 64.00 GB at 0x7000000000 »); the library itself uses about 0.4 GB.
    fn big() -> Device {
        Device {
            available: 6132 * MIB - 400 * MIB,
            footprint: 400 * MIB,
            disk_free: 100 * GIB,
            space: Some(AddressSpace {
                free: 64 * GIB + GIB,
                largest: 64 * GIB,
                extended: true,
                increased_memory: 1,
            }),
        }
    }
    /// An 8 GB iPhone without the entitlements: about 3.4 GB for the app (BotW's note: 3,375 MB), about 4 GB of free addresses in pieces (vm.rs: gaps of 2.96, 0.58 and 0.28 GB).
    fn small() -> Device {
        Device {
            available: 3375 * MIB - 300 * MIB,
            footprint: 300 * MIB,
            disk_free: 100 * GIB,
            space: Some(AddressSpace {
                free: 4 * GIB,
                largest: gib_hundredths(296),
                extended: false,
                increased_memory: 0,
            }),
        }
    }

    fn codes(f: &Fit) -> Vec<&'static str> {
        f.reasons.iter().map(|r| r.code).collect()
    }
    fn go(dev: &Device, g: &GameMem, tid: &str) -> Fit {
        assess(dev, Some(g), &Overrides::default(), title_note(tid))
    }

    #[test]
    fn the_device_and_game_matrix() {
        // (device, game, tid, level, the worst reason)
        let cases: &[(&str, Device, GameMem, &str, Level, &str)] = &[
            ("big", big(), SW1, "0100152000022000", Level::Fits, "fits"),
            ("big", big(), SW2, "0400C3F00006E000", Level::Tight, "files"),
            (
                "big",
                big(),
                ONE_GB,
                "0100000000010000",
                Level::Fits,
                "fits",
            ),
            ("big", big(), BOTW, "01007EF00011E000", Level::Fits, "fits"),
            (
                "big",
                big(),
                TRAILS2,
                "01007A2027548000",
                Level::Fits,
                "fits",
            ),
            ("big", big(), ZA, "0100F43008C44000", Level::Fits, "fits"),
            ("big", big(), LEFT, "0100354017668000", Level::Fits, "fits"),
            // 3.2 GB pool and half of it again (4.8 GB) do not fit 3.1 GB: the guest goes in files, the host's 1.6 GB does
            (
                "small",
                small(),
                SW1,
                "0100152000022000",
                Level::Tight,
                "files",
            ),
            // the host's 4.5 GB alone is over the room
            (
                "small",
                small(),
                SW2,
                "0400C3F00006E000",
                Level::NoFit,
                "host_over",
            ),
            // 1.5 GB fits 3.1 GB; the 5 GB block is taken at launch (ceiling under 5 GiB) though the hole now is 2.96 GB
            (
                "small",
                small(),
                ONE_GB,
                "0100000000010000",
                Level::Tight,
                "block_early",
            ),
            (
                "small",
                small(),
                BOTW,
                "01007EF00011E000",
                Level::Tight,
                "files",
            ),
            // the profile's 2.375 GB alias region cannot hold the region at +12.27 GB: the note's own verdict
            (
                "small",
                small(),
                TRAILS2,
                "01007A2027548000",
                Level::NoFit,
                "alias_short",
            ),
            (
                "small",
                small(),
                ZA,
                "0100F43008C44000",
                Level::Tight,
                "files",
            ),
            (
                "small",
                small(),
                LEFT,
                "0100354017668000",
                Level::Tight,
                "files",
            ),
        ];
        for (dname, dev, g, tid, level, worst) in cases {
            let f = go(dev, g, tid);
            assert_eq!(f.level, Some(*level), "{dname} {tid}: {:?}", f.reasons);
            assert_eq!(f.reasons[0].code, *worst, "{dname} {tid}: {:?}", f.reasons);
        }
    }

    #[test]
    fn the_documented_titles_on_both_devices() {
        // BotW near the limit at 3.4 GB: the note's own words, beside the files
        let f = go(&small(), &BOTW, "01007EF00011E000");
        assert!(codes(&f).contains(&"near_limit"), "{:?}", f.reasons);
        assert!(!codes(&go(&big(), &BOTW, "01007EF00011E000")).contains(&"near_limit"));
        // Trails 2nd: the alias region grown from the 64 GB hole (48 GB) holds +12.27 GB; the note assumed the profile's 2.375 GB
        let f = go(&big(), &TRAILS2, "01007A2027548000");
        assert_eq!(f.alias, 48 * GIB);
        assert!(
            codes(&f).contains(&"alias_holds") && codes(&f).contains(&"untested_iphone"),
            "{:?}",
            f.reasons
        );
        assert!(f.block <= 64 * GIB - 12 * GIB, "{}", f.block);
        // Z-A: the 2 GB measured on an iPhone is shown, the 12 GB allocator is given what the 48 GB region holds
        let f = go(&big(), &ZA, "0100F43008C44000");
        let cap = f.reasons.iter().find(|r| r.code == "alloc_capped").unwrap();
        assert_eq!((cap.a, cap.b), (12 * GIB, 12 * GIB));
        let f = go(&small(), &ZA, "0100F43008C44000");
        let cap = f.reasons.iter().find(|r| r.code == "alloc_capped").unwrap();
        assert_eq!(
            cap.b,
            gib_hundredths(394),
            "the profile's region: the note's 3.94 GB"
        );
        assert!(codes(&f).contains(&"measured_iphone"));
        // A Little to the Left: +3.51 GB in a 4.375 GB region
        assert!(codes(&go(&small(), &LEFT, "0100354017668000")).contains(&"alias_holds"));
    }

    /// The engine's real layouts: Mario Kart 8 Deluxe (a 4 GB block, 3.2 GB pool) and Mario Kart World (a 12.5 GB block, 9 GB pool).
    #[test]
    fn real_layouts_on_both_devices() {
        let mk8d = GameMem {
            app_pool: 0xCD50_0000,
            mem_reserve: 0x1_0000_0000,
            mem_alias: 0x1000_0000,
            mem_alias_align: 0,
        };
        let mkw = GameMem {
            app_pool: 0x2_4000_0000,
            mem_reserve: 0x3_2000_0000,
            mem_alias: 0x1_0000_0000,
            mem_alias_align: 0,
        };
        let f = go(&big(), &mk8d, "0100152000022000");
        assert_eq!(f.level, Some(Level::Fits), "{:?}", f.reasons);
        let f = go(&big(), &mkw, "0400C3F00006E000");
        assert_eq!((f.level, f.reasons[0].code), (Some(Level::Tight), "files"));
        // the alias region grown from the 64 GB hole: 64 - 8.5 - 12 = 43.5, whole GB
        assert_eq!(f.alias, 43 * GIB);
        assert!(codes(&f).contains(&"block_fits"));
        // without the entitlements even the smallest 12.5 GB block (8.75 GB) is over iOS's one reservation
        let f = go(&small(), &mkw, "0400C3F00006E000");
        assert_eq!(f.level, Some(Level::NoFit));
        let b = f
            .reasons
            .iter()
            .find(|r| r.code == "block_no_hole")
            .expect("block_no_hole");
        assert_eq!(b.a, 0x2_2000_0000 + 0x1000_0000);
        assert_eq!(
            go(&small(), &mk8d, "0100152000022000").level,
            Some(Level::Tight)
        );
    }

    #[test]
    fn no_limit_no_verdict() {
        // the simulator and a Mac: os_proc_available_memory() is 0
        let mut d = big();
        d.available = 0;
        let f = go(&d, &SW2, "0400C3F00006E000");
        assert_eq!(f.level, None);
        assert_eq!(codes(&f), ["no_limit"]);
        assert!(f.to_tsv().starts_with("level\tunknown\n"));
        // no profile either
        let f = assess(&big(), None, &Overrides::default(), None);
        assert_eq!((f.level, codes(&f)), (None, vec!["no_profile"]));
    }

    #[test]
    fn the_engine_switches_from_env_txt() {
        let ov = |pairs: &[(&str, &str)]| {
            Overrides::from_values(
                &pairs
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect(),
            )
        };
        // DM_GUEST_FILE=0 keeps the guest anonymous: a 9 GB pool and its margin then cannot fit 5.6 GB
        let f = assess(&big(), Some(&SW2), &ov(&[("DM_GUEST_FILE", "0")]), None);
        assert_eq!(
            (f.level, f.reasons[0].code),
            (Some(Level::NoFit), "files_off")
        );
        // DM_GUEST_FILE=1 on a game that fits: files, still fits
        let f = assess(&big(), Some(&SW1), &ov(&[("DM_GUEST_FILE", "1")]), None);
        assert_eq!((f.level, f.files), (Some(Level::Fits), Some(true)));
        // DM_GUEST_FILE_HOST=0: the rule before the margin, a 9 GB pool in files on the big device, nothing left over
        let f = assess(
            &big(),
            Some(&SW2),
            &ov(&[("DM_GUEST_FILE_HOST", "0")]),
            None,
        );
        assert_eq!((f.margin, f.reasons[0].code), (0, "files"));
        assert_eq!(env_size("2G"), Some(2 << 30));
        assert_eq!(env_size("0x100000"), Some(0x10_0000));
        assert_eq!(env_size("512m"), Some(512 << 20));
        // DM_ALIAS_SIZE wins over the hole
        let f = assess(
            &big(),
            Some(&TRAILS2),
            &ov(&[("DM_ALIAS_SIZE", "0x98000000")]),
            title_note("01007A2027548000"),
        );
        assert_eq!(
            (f.level, f.reasons[0].code),
            (Some(Level::NoFit), "alias_short")
        );
    }

    #[test]
    fn the_guest_files_need_the_disk() {
        let mut d = big();
        // under half of the 2 GB the files are refused whatever the system can purge: the 9 GB pool stays anonymous and cannot fit
        d.disk_free = 512 * MIB;
        let f = go(&d, &SW2, "0400C3F00006E000");
        assert_eq!(f.files, Some(false));
        assert_eq!(codes(&f)[..1], ["disk_refused"]);
        // between 1 and 2 GB it depends on the purgeable space, not read here: files, and the disk is flagged
        d.disk_free = 1536 * MIB;
        let f = go(&d, &SW2, "0400C3F00006E000");
        assert_eq!((f.files, f.level), (Some(true), Some(Level::Tight)));
        assert!(codes(&f).contains(&"disk_low"), "{:?}", f.reasons);
        // 2 GB free but under the pool + 2 GB: files, and the engine's red line
        d.disk_free = 5 * GIB;
        let f = go(&d, &SW2, "0400C3F00006E000");
        assert_eq!(f.level, Some(Level::Tight));
        assert!(
            codes(&f).contains(&"disk_low") && codes(&f).contains(&"files"),
            "{:?}",
            f.reasons
        );
    }

    #[test]
    fn the_block_against_the_address_space() {
        // a 12.5 GB block on a standard address space with a ceiling over 5 GiB (not taken at launch): it will not fit, as check_address_space says
        let mut d = big();
        d.space = Some(AddressSpace {
            free: 4 * GIB,
            largest: 3 * GIB,
            extended: false,
            increased_memory: 1,
        });
        let oot = GameMem {
            app_pool: 0xCD50_0000,
            mem_reserve: 0x3_2000_0000,
            mem_alias: 0x2_f800_0000,
            mem_alias_align: 0,
        };
        let f = go(&d, &oot, "0400486024DEC000");
        assert_eq!(
            (f.level, f.reasons[0].code),
            (Some(Level::NoFit), "block_no_hole")
        );
        // extended but no hole now: may stop
        d.space = Some(AddressSpace {
            free: 20 * GIB,
            largest: 10 * GIB,
            extended: true,
            increased_memory: 1,
        });
        let f = go(&d, &oot, "0400486024DEC000");
        assert!(codes(&f).contains(&"block_no_hole_now"), "{:?}", f.reasons);
        // the alignment padding is part of the block (Spelunky 2: 4 GiB alignment)
        assert_eq!(
            guest_block(0x1_4000_0000, 0x1_1800_0000, 0x1_1800_0000, 1 << 32),
            0x1_4000_0000 + (1 << 32) - HOST_PAGE
        );
        assert_eq!(
            guest_block(0x1_4000_0000, 0x1_1800_0000, 48 << 30, 0),
            0x2800_0000 + (48 << 30)
        );
    }

    #[test]
    fn tsv_and_the_whole_path_from_the_tables() {
        let t = TempDir::new("memfit");
        let (docs, bundle) = (Docs::new(t.join("Documents")), t.join("app"));
        let tid = "0400C3F00006E000";
        write(
            bundle.join("dm/games").join(tid).join("game.tsv"),
            "name\tA\nmem_reserve\t0x140000000\nmem_alias\t0x118000000\napp_pool\t0x240000000\n",
        );
        let mem = FakeMem::new(big().available);
        mem.footprint
            .store(big().footprint, std::sync::atomic::Ordering::SeqCst);
        mem.free
            .store(100 * GIB, std::sync::atomic::Ordering::SeqCst);
        mem.set_address_space(big().space);
        let f = assess_game(&docs, &bundle, &tid.to_lowercase(), &mem);
        assert_eq!(f.level, Some(Level::Tight));
        assert_eq!(f.pool, 9 * GIB);
        let tsv = f.to_tsv();
        assert!(tsv.starts_with("level\ttight\n"), "{tsv}");
        assert!(
            tsv.contains("\npool\t9663676416\n") && tsv.contains("\nreason\ttight\tfiles\t"),
            "{tsv}"
        );
        // env.txt of this game turns the files off
        write(docs.game_dir(tid).join("env.txt"), "DM_GUEST_FILE=0\n");
        assert_eq!(
            assess_game(&docs, &bundle, tid, &mem).level,
            Some(Level::NoFit)
        );
        // a game with no table
        assert_eq!(
            assess_game(&docs, &bundle, "0100000000000BAD", &mem).level,
            None
        );
    }
}
