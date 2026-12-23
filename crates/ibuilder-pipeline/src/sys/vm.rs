//! The address space, and the guest block taken before the app's own loading fragments it (DECISIONS traps 22, 24, 25, 27). Port of `as_census`, `as_profile_hex`,
//! `gameapp_as_reserve`, `as_reserve_block`, `gameapp_address_space` of `gameapp_shim.c`.
//!
//! An iPhone gives a process under 450 GB of address space and the system itself reserves almost all of it before `main()` runs (measured 2026-11-17: 445.94 GB in use, of which 385.0 GB is
//! one VM_MEMORY_GUARD region and 54.8 GB an untagged one; 4.02 GB free in gaps of 2.96, 0.58 and 0.28 GB). The engine asks for ONE contiguous block (the profile's `mem_reserve`, 5 GB) when
//! the guest reaches `nnosInitialize`, and by then this app has loaded the runtime and the 195 MB framework, so no 5 GB hole is left: `die("reserve guest AS")`. So the block is taken at the
//! earliest point this app controls (a Mach-O initializer: `ibuilder-ffi`'s `__mod_init_func`) and the engine is told where it is: `DM_AS_AT`, mapped `MAP_FIXED` over this reservation
//! (paches/0006). Nothing is committed -- PROT_NONE costs address space only, no memory, no jetsam.
//!
//! Only a launch that BOOTS takes it, and only below a ceiling of 5 GiB (above it the engine keeps the guest pool in sparse files and a 5 GB block would only take the room the framework
//! needs to dlopen). At a low ceiling the block goes right AFTER the framework is dlopen'd (trap 25: framework first, block immediately after).
//!
//! A block in one piece is not always possible. Super Mario Sunshine asks for 5.75 GB; an iPhone 15 Pro in LiveContainer had 5.17 GB after the dlopen, so the block lost its end, where the
//! game maps the GameCube's locked cache, and the game stopped by itself. Such a game reserves far more of its alias region than it maps: its profile names the parts it never maps
//! (`mem_alias_holes`), and the block is then laid out in pieces ([`SplitPlan`]): those parts are left to the system, and the heap and stack regions go inside one of them.

use crate::env::Env;
use crate::tsv::profile_hex;
use std::path::Path;
use std::sync::Mutex;

#[cfg(target_vendor = "apple")]
mod mach {
    unsafe extern "C" {
        pub static mach_task_self_: u32;
        pub fn task_info(task: u32, flavor: u32, info: *mut i32, count: *mut u32) -> i32;
        pub fn vm_region_recurse_64(
            task: u32,
            address: *mut usize,
            size: *mut usize,
            depth: *mut u32,
            info: *mut i32,
            count: *mut u32,
        ) -> i32;
    }
    pub const TASK_VM_INFO: u32 = 22;
}

/// One region of the map.
#[derive(Clone, Copy, Debug)]
pub struct Region {
    pub start: u64,
    pub size: u64,
    pub tag: u32,
}

/// `(min_address, max_address)` of this task's map.
#[cfg(target_vendor = "apple")]
fn bounds() -> (u64, u64) {
    // SAFETY: a 64-bit aligned buffer large enough for task_vm_info (372 bytes = 93 ints); count is in ints; the port is this task's own.
    unsafe {
        let mut vm = [0u64; 48];
        let mut n: u32 = 93;
        if mach::task_info(
            mach::mach_task_self_,
            mach::TASK_VM_INFO,
            vm.as_mut_ptr() as *mut i32,
            &mut n,
        ) == 0
            && n >= 42
        {
            return (vm[19], vm[20]); // min_address at 152, max_address at 160
        }
    }
    (0, 0)
}

/// Walk the map with `vm_region_recurse_64`, calling `f(region)` for every leaf region in address order.
#[cfg(target_vendor = "apple")]
fn walk(f: impl FnMut(Region)) {
    walk_regions(
        |addr, size, depth| {
            // vm_region_submap_short_info_64: with its count the kernel does not count the pages of each region (0.3 ms for the whole map instead of 34.5)
            let mut info = [0u32; 12];
            let mut cnt: u32 = 12;
            // SAFETY: `info` is VM_REGION_SUBMAP_SHORT_INFO_COUNT_64 ints; the other out-params are valid for writes; the task port is this task's own.
            let kr = unsafe {
                mach::vm_region_recurse_64(
                    mach::mach_task_self_,
                    addr,
                    size,
                    depth,
                    info.as_mut_ptr() as *mut i32,
                    &mut cnt,
                )
            };
            // is_submap at offset 32, user_tag at offset 20
            (kr == 0).then(|| (info[8] != 0, info[5] & 255))
        },
        f,
    );
}

/// The loop of `walk`, over `region_at(addr, size, depth)`: the region at or after `addr` (the call updates the three), `Some((is_submap, user_tag))`, or `None` at the end of the map.
#[cfg_attr(not(target_vendor = "apple"), allow(dead_code))]
fn walk_regions(
    mut region_at: impl FnMut(&mut usize, &mut usize, &mut u32) -> Option<(bool, u32)>,
    mut f: impl FnMut(Region),
) {
    let (mut addr, mut size, mut depth) = (0usize, 0usize, 0u32);
    while let Some((is_submap, tag)) = region_at(&mut addr, &mut size, &mut depth) {
        if is_submap {
            depth += 1;
            continue;
        }
        f(Region {
            start: addr as u64,
            size: size as u64,
            tag,
        });
        // a region of size 0 would be asked for again forever, and one that ends at the top of the address space has nothing after it (review r3 §5.6)
        match addr.checked_add(size) {
            Some(next) if size > 0 => addr = next,
            _ => break,
        }
    }
}

#[cfg(not(target_vendor = "apple"))]
fn bounds() -> (u64, u64) {
    (0, 0)
}
#[cfg(not(target_vendor = "apple"))]
fn walk(_f: impl FnMut(Region)) {}

/// `gameapp_address_space`: the free address space now: the sum of the holes between regions and the largest one, in bytes. `None` off Apple platforms.
pub fn address_space() -> Option<(u64, u64)> {
    if !cfg!(target_vendor = "apple") {
        return None;
    }
    let (lo, hi) = bounds();
    let (mut prev, mut total, mut big) = (lo, 0u64, 0u64);
    walk(|r| {
        let e = r.start + r.size;
        if r.start > prev {
            let g = r.start - prev;
            total += g;
            big = big.max(g);
        }
        prev = prev.max(e);
    });
    if hi > prev {
        let g = hi - prev;
        total += g;
        big = big.max(g);
    }
    Some((total, big))
}

/// `as_census`: how full the address space is, the way the engine's crash handler measures it (`dm/host/memstat.m dm_vm_census`): bytes in regions, the largest free gaps, and the three largest
/// regions with their VM tag (31 is VM_MEMORY_GUARD, 0 untagged, 30 stacks, 21 IOKit). The line is the measurement trap 22 rests on.
pub fn census(when: &str) -> Option<String> {
    if !cfg!(target_vendor = "apple") {
        return None;
    }
    let (lo, hi) = bounds();
    let (mut used, mut prev, mut nreg) = (0u64, lo, 0u32);
    let (mut gap0, mut gap1, mut gap_at) = (0u64, 0u64, 0u64);
    let mut top: [Option<Region>; 3] = [None; 3];
    let mut note_gap = |g: u64, at: u64| {
        if g > gap0 {
            gap1 = gap0;
            gap0 = g;
            gap_at = at;
        } else if g > gap1 {
            gap1 = g;
        }
    };
    walk(|r| {
        if r.start > prev {
            note_gap(r.start - prev, prev);
        }
        prev = prev.max(r.start + r.size);
        used += r.size;
        nreg += 1;
        for k in 0..3 {
            if top[k].map(|t| r.size > t.size).unwrap_or(true) {
                for j in (k + 1..3).rev() {
                    top[j] = top[j - 1];
                }
                top[k] = Some(r);
                break;
            }
        }
    });
    if hi > prev {
        note_gap(hi - prev, prev);
    }
    let g = |v: u64| v as f64 / 1_073_741_824.0;
    let t = |k: usize| {
        top[k]
            .map(|r| format!("{:#x} {:.2} GB tag {}", r.start, g(r.size), r.tag))
            .unwrap_or_else(|| "0x0 0.00 GB tag -1".into())
    };
    Some(format!(
        "[gameapp] as-census {when}: {:.2} GB in {nreg} regions between {lo:#x} and {hi:#x} ({:.2} GB); free {:.2} GB at {gap_at:#x} then {:.2} GB; largest {}, {}, {}",
        g(used),
        g(hi - lo),
        g(gap0),
        g(gap1),
        t(0),
        t(1),
        t(2)
    ))
}

// ---- the reservation ------------------------------------------------------------------------------------------------------------------------

/// The ranges this launch holds for the boot, `(address, size)`: one, or the pieces of a block with holes; none when it took none.
static EARLY: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());

fn early() -> std::sync::MutexGuard<'static, Vec<(usize, usize)>> {
    EARLY.lock().unwrap_or_else(|e| e.into_inner())
}

/// The first range held for the boot (the whole block when it is in one piece).
pub fn early_block() -> Option<(usize, usize)> {
    early().first().copied()
}

/// How the block is sized, from the profile and the environment (pure: the part of `as_reserve_block` worth testing).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReservePlan {
    /// the size the engine would ask for (or `DM_AS_SIZE`)
    pub want: usize,
    /// the least it accepts: the engine refuses an alias region under 256 MB
    pub floor: usize,
    /// the part of the block that is not alias region (256 MB front + heap + stacks)
    pub base_rest: usize,
    pub engine_alias: usize,
    /// no usable profile: sized as the 5 GB / 4.375 GB alias profile the phone-proven ones carry
    pub default_profile: bool,
    /// the profile gives the game a system resource (virtual address memory): on iOS the engine reports the console's alias size to it (patch 0660) and backs only what the block holds
    pub vam: bool,
    /// the least block the game is known to run in, in one piece: up to the end of the last part of the alias region it maps (0: the profile does not say, see [`SplitPlan`])
    pub vital: usize,
}

/// The block the phone-proven profiles carry (5 GB, a 4.375 GB alias region).
const PROVEN_BLOCK: usize = 0x1_4000_0000;
/// What a block that hit the address-space wall gives back by default: one NVN virtual pool's own range on iOS (hle_nvn.c vpool_reserve, 1 GB) for Metal and the GPU.
pub const DEFAULT_HEADROOM: usize = 0x4000_0000;

/// A block that ran into the wall (`took < plan.want`) took the whole hole iOS grants without the entitlements, and left the GPU nothing: Plants vs. Zombies in LiveContainer took 6.00 GB
/// of the 7.2 GB free, then « virtual pool: cannot reserve 0x40000000 (errno 12) » and Metal stopped in libCoreFSCache with 369 MiB left. For a virtual-address-memory game the engine
/// tells the game the console's alias size anyway (0660) and only real mappings need the block, so give `DM_AS_HEADROOM` (default 1 GB) back, never under the 5 GB proven block or the
/// floor. Other games keep the whole block: their alias size is what the game is told. Returns the size to keep.
pub fn keep_after_wall(plan: &ReservePlan, took: usize, env: &dyn Env) -> usize {
    let headroom = headroom_setting(
        env.get("DM_ALIAS_OVERCOMMIT").as_deref(),
        env.get("DM_AS_HEADROOM").as_deref(),
    );
    // what the profile says the game maps is not the GPU's to have back: Sunshine's 5.12 GB block held it, the 5.00 GB kept of it did not
    let floor = if took >= plan.vital {
        plan.floor.max(plan.vital)
    } else {
        plan.floor
    };
    trim_for_headroom(took, plan.want, floor, plan.vam, headroom)
}

/// What `keep_after_wall` gives back, from env.txt: `DM_AS_HEADROOM` (default [`DEFAULT_HEADROOM`]), and nothing when
/// `DM_ALIAS_OVERCOMMIT=0` (the game is then told only its backed region, so it must keep all of it).
pub fn headroom_setting(overcommit: Option<&str>, headroom: Option<&str>) -> usize {
    if overcommit.map(str::trim) == Some("0") {
        return 0;
    }
    headroom
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(crate::util::parse_int0)
        .filter(|v| *v >= 0)
        .map(|v| v as usize)
        .unwrap_or(DEFAULT_HEADROOM)
}

/// `keep_after_wall` without the environment (memfit predicts the same block). `floor` is the least block the game runs in, as far as it is known.
pub fn trim_for_headroom(
    took: usize,
    want: usize,
    floor: usize,
    vam: bool,
    headroom: usize,
) -> usize {
    let least = PROVEN_BLOCK.max(floor);
    if took >= want || !vam || headroom == 0 || took <= least {
        return took;
    }
    // whole 128 MB steps, like the shrinking loop
    let keep = took.saturating_sub(headroom).max(least);
    (least + ((keep - least) & !(0x800_0000 - 1))).min(took)
}

pub fn plan_reserve(profile: &Path, env: &dyn Env) -> ReservePlan {
    let (mut reserve, mut alias) = (
        profile_hex(profile, "mem_reserve") as u64,
        profile_hex(profile, "mem_alias") as u64,
    );
    let mut default_profile = false;
    let vam = profile_hex(profile, "sys_resource") > 0;
    if reserve < 0x1000_0000 || alias < 0x1000_0000 || alias >= reserve {
        reserve = 0x1_4000_0000;
        alias = 0x1_1800_0000;
        default_profile = true;
    }
    // The engine reserves mem_reserve - mem_alias + alias (hle_svc.c mem_init_once), and on iOS alias is the profile's, so with no DM_ALIAS_SIZE override the block is mem_reserve itself.
    // Match memfit.rs and hle_svc.c: ignore 0 or negative values instead of shrinking want below floor or wrapping.
    let engine_alias = env
        .get("DM_ALIAS_SIZE")
        .filter(|s| !s.is_empty())
        .and_then(|s| crate::util::parse_int0(&s))
        .filter(|v| *v > 0)
        .and_then(|v| usize::try_from(v).ok())
        .unwrap_or(alias as usize);
    let base_rest = (reserve - alias) as usize; // 256 MB front + heap + stacks: 0x28000000 here
    let mut want = base_rest.saturating_add(engine_alias);
    if let Some(forced) = env
        .get("DM_AS_SIZE")
        .filter(|s| !s.is_empty())
        .and_then(|s| crate::util::parse_int0(&s))
        .filter(|v| *v > 0)
        .and_then(|v| usize::try_from(v).ok())
    {
        want = forced;
    }
    let vital = if default_profile {
        0
    } else {
        let holes = alias_holes(&crate::util::read_text(profile).unwrap_or_default(), alias);
        if holes.is_empty() {
            0
        } else {
            base_rest + alias_reach(alias, &holes) as usize
        }
    };
    ReservePlan {
        want,
        floor: base_rest + 0x1000_0000,
        base_rest,
        engine_alias,
        default_profile,
        vam,
        vital,
    }
}

// ---- a block with holes -----------------------------------------------------------------------------------------------------------------------

/// The host pages of an Apple arm64 device: every edge of the block is one.
const PAGE: u64 = 0x4000;
/// The SDK aligns a large address region on 2 MB of the address itself, so the offsets `mem_alias_holes` names hold for an alias region that starts on 2 MB.
const REGION_ALIGN: u64 = 0x20_0000;
/// The part of the block in front of the first region (hle_svc.c): 256 MB, of which a game's shared memory takes a few pages. It is the first thing to give when the room is short.
const FRONT: u64 = 0x1000_0000;
const FRONT_LEAST: u64 = 0x200_0000;
/// What a block with holes must leave in one piece after a build made in the same process: Metal's own requests are far smaller than the 1 GB of an NVN virtual pool, which only games in one
/// piece have (the engine's Vulkan layer reserves none).
pub const SPLIT_HEADROOM: u64 = 0x2000_0000;

/// `mem_alias_holes` of a game table: the parts of the alias region the game never maps, `<offset>+<size>` pairs separated by spaces, ascending, in whole host pages. Anything else in the
/// row, or a pair past the alias region, makes the whole row unusable: a hole that is not one would cost the game its memory.
pub fn alias_holes(table: &str, alias: u64) -> Vec<(u64, u64)> {
    let row = table
        .lines()
        .find_map(|l| l.strip_prefix("mem_alias_holes\t"))
        .unwrap_or("");
    let int = |s: &str| crate::util::parse_int0(s).and_then(|v| u64::try_from(v).ok());
    let mut last = 0u64;
    let mut holes = Vec::new();
    for w in row.split('#').next().unwrap_or("").split_whitespace() {
        let pair = w
            .split_once('+')
            .and_then(|(o, n)| Some((int(o)?, int(n)?)));
        match pair {
            Some((o, n))
                if n > 0
                    && (o | n) % PAGE == 0
                    && o >= last
                    && o.checked_add(n).is_some_and(|e| e <= alias) =>
            {
                last = o + n;
                holes.push((o, n));
            }
            _ => return Vec::new(),
        }
    }
    holes
}

/// The end of the last part of the alias region the game maps: where its last hole starts, when that hole goes to the region's end.
fn alias_reach(alias: u64, holes: &[(u64, u64)]) -> u64 {
    match holes.last() {
        Some(&(o, n)) if o + n == alias => o,
        _ => alias,
    }
}

/// The one range a block with holes needs, whatever is free elsewhere: the least front, the alias region up to its last part in use, and what its alignment may cost. 0 for a table that names no
/// holes (memfit judges the same layout [`split_layout`] makes).
pub fn split_need(table: &str, alias: u64) -> u64 {
    let holes = alias_holes(table, alias);
    if holes.is_empty() {
        return 0;
    }
    FRONT_LEAST + REGION_ALIGN + alias_reach(alias, &holes)
}

/// What a block with holes is made of (pure; see [`split_plan`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SplitPlan {
    pub alias: u64,
    /// the heap and stack regions, which stay whole: they are vital, and one of the holes has room for them
    pub heap_block: u64,
    pub holes: Vec<(u64, u64)>,
}

/// Where a block with holes goes: what the engine is told (`DM_AS_AT`, `DM_AS_FRONT`, `DM_AS_HEAP_AT`, `DM_AS_HOLES`) and the ranges to hold for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SplitLayout {
    pub at: u64,
    pub front: u64,
    pub heap_at: u64,
    /// `(address, size)`, ascending
    pub held: Vec<(u64, u64)>,
}

/// The profile's block with holes, or `None`: a profile that names none, sizes forced from env.txt (they are for a block in one piece), or an alias base alignment (no such game has holes).
pub fn split_plan(profile: &Path, env: &dyn Env) -> Option<SplitPlan> {
    let plan = plan_reserve(profile, env);
    let alias = plan.engine_alias as u64;
    if ["DM_AS_SIZE", "DM_STACK_SIZE"]
        .iter()
        .any(|k| env.truthy(k))
        // the profile's own size is not a forced one: `profile::set_alias_size` sets it for a game kept at it
        || (env.truthy("DM_ALIAS_SIZE") && alias as i128 != profile_hex(profile, "mem_alias"))
        || profile_hex(profile, "mem_alias_align") > 0
    {
        return None;
    }
    let holes = alias_holes(&crate::util::read_text(profile).ok()?, alias);
    if plan.default_profile || holes.is_empty() || (plan.base_rest as u64) <= FRONT {
        return None;
    }
    Some(SplitPlan {
        alias,
        heap_block: plan.base_rest as u64 - FRONT,
        holes,
    })
}

fn align_up(v: u64, a: u64) -> u64 {
    v.div_ceil(a) * a
}

/// Lay a block with holes out in `free` (`(address, size)`, the free ranges of the process): the front and the alias region in the largest one, cut to the last part the game maps, the heap and stack
/// regions in the first hole that holds them. The front is all it gives up when the room is short, down to 32 MB. `None` when no range holds it.
pub fn split_layout(plan: &SplitPlan, free: &[(u64, u64)]) -> Option<SplitLayout> {
    let &(start, size) = free.iter().max_by_key(|h| h.1)?;
    let end = start.checked_add(size)?;
    let reach = alias_reach(plan.alias, &plan.holes);
    let mut front = FRONT;
    while front >= FRONT_LEAST {
        let alias = align_up(start + front, REGION_ALIGN);
        if alias + reach <= end {
            let heap_at = plan.holes.iter().find_map(|&(o, n)| {
                let at = align_up(alias + o, REGION_ALIGN);
                (at + plan.heap_block <= (alias + o + n).min(end)).then_some(at)
            });
            // the hole that holds them may be the last one, cut short by the end of the range: a smaller front moves it down
            let Some(heap_at) = heap_at else {
                front /= 2;
                continue;
            };
            let mut held = vec![(heap_at, plan.heap_block)];
            let mut from = alias - front;
            for &(o, n) in &plan.holes {
                if alias + o > from {
                    held.push((from, alias + o - from));
                }
                from = alias + o + n;
            }
            if alias + plan.alias > from {
                held.push((from, alias + plan.alias - from));
            }
            held.sort_unstable();
            return Some(SplitLayout {
                at: alias - front,
                front,
                heap_at,
                held,
            });
        }
        front /= 2;
    }
    None
}

/// The free ranges of this process, `(address, size)`, in address order.
pub fn free_ranges() -> Vec<(u64, u64)> {
    let (lo, hi) = bounds();
    let (mut prev, mut v) = (lo, Vec::new());
    walk(|r| {
        if r.start > prev {
            v.push((prev, r.start - prev));
        }
        prev = prev.max(r.start + r.size);
    });
    if hi > prev {
        v.push((prev, hi - prev));
    }
    v
}

/// The largest range left once a block of `want` bytes in one piece is taken from the largest of `free`, or `None` when it does not fit.
fn left_after_whole(want: u64, free: &[(u64, u64)]) -> Option<u64> {
    let mut sizes: Vec<u64> = free.iter().map(|h| h.1).collect();
    let big = sizes.iter_mut().max()?;
    *big = big.checked_sub(want)?;
    sizes.into_iter().max()
}

/// Hold `[at, at + size)`, address space only: never over someone else's mapping (a hint is only taken when the range is free).
fn hold(at: u64, size: u64) -> bool {
    // SAFETY: an anonymous PROT_NONE private mapping without MAP_FIXED: it replaces nothing. Another address than the one asked for is unmapped at once.
    unsafe {
        let p = libc::mmap(
            at as *mut libc::c_void,
            size as usize,
            libc::PROT_NONE,
            libc::MAP_PRIVATE | libc::MAP_ANON,
            -1,
            0,
        );
        if p == libc::MAP_FAILED {
            return false;
        }
        if p as u64 != at {
            libc::munmap(p, size as usize);
            return false;
        }
    }
    true
}

/// Take a block with holes and tell the engine where its parts are. `None`: nothing is held and nothing was set.
fn reserve_split(plan: &SplitPlan, env: &dyn Env, say: &dyn Fn(&str)) -> Option<Reserved> {
    let g = |v: u64| v as f64 / 1_073_741_824.0;
    let mut layout = None;
    for _ in 0..3 {
        // another thread of the app can take a range between the walk and the maps: look again
        let l = split_layout(plan, &free_ranges())?;
        let mut held = early();
        if l.held.iter().all(|&(at, size)| {
            let ok = hold(at, size);
            if ok {
                held.push((at as usize, size as usize));
            }
            ok
        }) {
            layout = Some(l);
            break;
        }
        drop(held);
        release_block();
    }
    let l = layout?;
    let total: u64 = l.held.iter().map(|h| h.1).sum();
    let holes: Vec<String> = plan
        .holes
        .iter()
        .map(|(o, n)| format!("{o:#x}+{n:#x}"))
        .collect();
    env.set("DM_AS_AT", &format!("{:#x}", l.at));
    env.set("DM_AS_FRONT", &format!("{:#x}", l.front));
    env.set("DM_AS_HEAP_AT", &format!("{:#x}", l.heap_at));
    env.set("DM_AS_HOLES", &holes.join(","));
    say(&format!(
        "[gameapp] as-reserve: took {:.2} GB in {} pieces for the guest: {:.0} MB in front and a {:.2} GB alias region from {:#x}, whose {} parts the game never maps stay with the system (the profile's mem_alias_holes), the heap and stacks ({:.2} GB) at {:#x} in one of them; DM_AS_AT, DM_AS_FRONT, DM_AS_HEAP_AT and DM_AS_HOLES set",
        g(total),
        l.held.len(),
        l.front as f64 / 1_048_576.0,
        g(plan.alias),
        l.at,
        plan.holes.len(),
        g(plan.heap_block),
        l.heap_at
    ));
    if let Some(c) = census("after the reservation") {
        say(&c);
    }
    Some(Reserved {
        addr: l.at as usize,
        size: total as usize,
        split: true,
    })
}

/// What `reserve_block` took.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reserved {
    pub addr: usize,
    /// the addresses held in all
    pub size: usize,
    /// in pieces ([`SplitPlan`]): every region has the size the profile asks for
    pub split: bool,
}

/// `as_reserve_block`: take the block (shrinking in 128 MB steps down to `floor`), set `DM_AS_AT` (and `DM_ALIAS_SIZE` when it landed short) in the real process environment and say what
/// happened, with the census after. `say` receives the `[gameapp] as-...` lines.
///
/// A profile that names the holes of its alias region gets a block in pieces instead, unless the whole block fits and leaves the GPU a range of 1 GB: then nothing changes for it either.
/// `holes`: the loaded host can lay such a block out. One that cannot would read `DM_AS_AT` alone and map its block in one piece there, over memory this function did not hold.
pub fn reserve_block(
    profile: &Path,
    env: &dyn Env,
    holes: bool,
    say: &dyn Fn(&str),
) -> Option<Reserved> {
    let plan = plan_reserve(profile, env);
    let g = |v: usize| v as f64 / 1_073_741_824.0;
    for k in ["DM_AS_FRONT", "DM_AS_HEAP_AT", "DM_AS_HOLES"] {
        env.remove(k); // of an earlier boot of this process: with them the engine would not map one piece
    }
    if holes && let Some(split) = split_plan(profile, env) {
        let left = left_after_whole(plan.want as u64, &free_ranges());
        if left.is_none_or(|l| l < DEFAULT_HEADROOM as u64) {
            say(&format!(
                "[gameapp] as-reserve: {:.2} GB in one piece {}: a block with holes",
                g(plan.want),
                match left {
                    Some(l) => format!("would leave Metal {:.2} GB at most", g(l as usize)),
                    None => "does not fit".to_string(),
                }
            ));
            if let Some(got) = reserve_split(&split, env, say) {
                return Some(got);
            }
            say("[gameapp] as-reserve: no room for a block with holes either, one piece it is");
        }
    }
    if plan.default_profile {
        say(&format!(
            "[gameapp] as-reserve: no usable profile ({}): sizing the block as a 5 GB / 4.375 GB alias profile",
            profile.display()
        ));
    }
    let mut addr = 0usize;
    let took = whole_size(&plan, |size, next| {
        // SAFETY: an anonymous PROT_NONE private mapping: no file, no access, costs address space only. The result is checked against MAP_FAILED.
        let p = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                size,
                libc::PROT_NONE,
                libc::MAP_PRIVATE | libc::MAP_ANON,
                -1,
                0,
            )
        };
        if p != libc::MAP_FAILED {
            addr = p as usize;
            return true;
        }
        let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
        say(&format!(
            "[gameapp] as-reserve: {:.2} GB refused (errno {errno}), trying {:.2} GB",
            g(size),
            g(next)
        ));
        false
    });
    let Some(took) = took else {
        say(&format!(
            "[gameapp] as-reserve: nothing fits, not even {:.2} GB -- the boot below will ask for its own block and fail the way the three runs of 2026-11-17 did",
            g(plan.floor)
        ));
        if let Some(c) = census("after the refused reservation") {
            say(&c);
        }
        return None;
    };
    let size = keep_after_wall(&plan, took, env);
    if size < took {
        // SAFETY: the tail of the PROT_NONE block mapped above, which nothing else references yet.
        unsafe { libc::munmap((addr + size) as *mut libc::c_void, took - size) };
    }
    *early() = vec![(addr, size)];
    let hex = format!("{addr:#x}");
    env.set("DM_AS_AT", &hex);
    say(&format!(
        "[gameapp] as-reserve: took {:.2} GB at {hex} for the guest ({}), DM_AS_AT set: the engine maps its block there with MAP_FIXED",
        g(size),
        if size == plan.want {
            "the profile's block"
        } else {
            "less than the profile's block"
        }
    ));
    if size < took {
        say(&format!(
            "[gameapp] as-reserve: gave {:.2} GB back for Metal and the GPU's virtual pools (the game is told the console's alias size and only real mappings need the block; DM_AS_HEADROOM sets it, 0 keeps all)",
            g(took - size)
        ));
    }
    if size != plan.want {
        let short_alias = size - plan.base_rest;
        let hexa = format!("{short_alias:#x}");
        env.set("DM_ALIAS_SIZE", &hexa);
        say(&format!(
            "[gameapp] as-reserve: the alias region follows at {:.2} GB instead of {:.2} GB (DM_ALIAS_SIZE {hexa}); the guest mapped 2.01 GB of it before its first frames on the simulator",
            g(short_alias),
            g(plan.engine_alias)
        ));
    }
    if size < plan.vital {
        say(&format!(
            "[gameapp] as-reserve: [RED] this game needs {:.2} GB in one piece (the last part of the alias region it maps ends there): it will stop by itself",
            g(plan.vital)
        ));
    }
    if let Some(c) = census("after the reservation") {
        say(&c);
    }
    Some(Reserved {
        addr,
        size,
        split: false,
    })
}

/// The size of a block in one piece: the first `take(size, next)` accepts, from what the profile asks down to the floor (`next`: what is tried after it, 0 for nothing).
fn whole_size(plan: &ReservePlan, mut take: impl FnMut(usize, usize) -> bool) -> Option<usize> {
    let mut size = plan.want;
    while size >= plan.floor && size > 0 {
        let next = next_size(size, plan);
        if take(size, next) {
            return Some(size);
        }
        size = next;
    }
    None
}

/// The size to try after `size` was refused, 0 for none: 128 MB less, but not past the least block the game is known to run in ([`ReservePlan::vital`]), which is tried by itself first.
fn next_size(size: usize, plan: &ReservePlan) -> usize {
    let next = size.saturating_sub(0x800_0000);
    if size > plan.vital && next < plan.vital {
        plan.vital
    } else if next < plan.floor {
        0
    } else {
        next
    }
}

/// Why the game must not boot in this process, which built one before (its address space is in pieces), when `reserve_block` left it less than a new process has: `took` is smaller than
/// what the profile asks (a virtual-address-memory game is told the console's size anyway: the phone-proven 5 GB do), or the largest hole left (`hole`) is under the 1 GB Metal and
/// one NVN virtual pool need. Horizon Chase 2, built then played in the same session: 4.88 GB instead of 5, 0.26 GB left, a crash; the same build in a new process ran (C-1.8).
///
/// A block with holes has every region whole, and what it leaves is the holes: it only needs [`SPLIT_HEADROOM`] in one piece beside it.
pub fn needs_new_process(
    plan: &ReservePlan,
    took: Option<Reserved>,
    hole: Option<u64>,
) -> Option<String> {
    let g = |v: u64| v as f64 / 1_073_741_824.0;
    let want = if plan.vam {
        plan.want.min(PROVEN_BLOCK.max(plan.floor).max(plan.vital))
    } else {
        plan.want
    };
    let split = took.is_some_and(|t| t.split);
    let took = took.map_or(0, |t| t.size);
    let headroom = if split {
        SPLIT_HEADROOM
    } else {
        DEFAULT_HEADROOM as u64
    };
    if took < want && !split {
        return Some(format!(
            "the game's address block is {:.2} GB instead of {:.2} GB",
            g(took as u64),
            g(want as u64)
        ));
    }
    hole.filter(|h| *h < headroom).map(|h| {
        format!(
            "only {:.2} GB in one piece is left for Metal, under {:.2} GB",
            g(h),
            g(headroom)
        )
    })
}

/// What a 32-bit game takes instead of the block: a window of 4 GB of its own and its guard (hle_arm32.c `arm32_runtime_init`), wherever `DM_AS_AT` says the block is.
pub const ARM32_BLOCK: u64 = 0x1_0001_0000;

/// Whether the rewritten modules in `flat` are a 32-bit game's, as the engine decides it (loader.c `read_layout`: `# ARCH 32` in a module's fixups). The table's `arch` row does not say: Mario
/// Kart 8 Deluxe's covers its 64-bit updates too.
pub fn flat_is_arm32(flat: &Path) -> bool {
    use std::io::BufRead;
    let Ok(f) = std::fs::File::open(flat.join("main.fixups.tsv")) else {
        return false;
    };
    std::io::BufReader::new(f)
        .lines()
        .map_while(Result::ok)
        .take_while(|l| l.starts_with('#'))
        .any(|l| l.split_whitespace().skip(1).eq(["ARCH", "32"]))
}

/// Holds the addresses the guest needs, before anything else of the boot takes them: [`reserve_block`]; for a 32-bit game nothing, the engine maps its window itself, and the block kept it out
/// (« FATAL arm32: cannot reserve 4 GiB », New Super Mario Bros. U Deluxe in LiveContainer). `flat`: the program's rewritten modules. Returns why the game must not boot in a process that
/// built one before ([`needs_new_process`]), or `None`.
pub fn reserve_for_guest(
    flat: &Path,
    profile: &Path,
    env: &dyn Env,
    holes: bool,
    say: &dyn Fn(&str),
) -> Option<String> {
    let largest = || address_space().map(|(_, largest)| largest);
    if flat_is_arm32(flat) {
        say(
            "[gameapp] as-reserve: nothing held: a 32-bit game, for which the engine maps 4 GB of its own",
        );
        return largest().filter(|h| *h < ARM32_BLOCK).map(|h| {
            format!(
                "a 32-bit game needs 4 GB in one piece and {:.2} GB is left",
                h as f64 / 1_073_741_824.0
            )
        });
    }
    let plan = plan_reserve(profile, env); // before the reservation changes DM_ALIAS_SIZE
    let took = reserve_block(profile, env, holes, say);
    needs_new_process(&plan, took, largest())
}

/// Give back the block `reserve_block` took: this process will not boot.
pub fn release_block() {
    for (addr, size) in std::mem::take(&mut *early()) {
        // SAFETY: a mapping `reserve_block` made and recorded, not handed to the engine; taking the list above makes this its only unmapping.
        unsafe { libc::munmap(addr as *mut libc::c_void, size) };
    }
}

/// `gameapp_as_reserve`'s decision, before anything is taken: does this launch reserve now, later (right after the dlopen), or never?
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReserveWhen {
    /// nothing to boot: leave the address space alone
    Never,
    /// the ceiling is 5 GiB or more: the engine keeps the guest pool in sparse files; a 5 GB block would only take the room the framework needs to dlopen
    SkippedHighCeiling,
    /// below that ceiling the block is taken right after the dlopen
    AfterDlopen,
}

/// `may_boot`: a boot request is pending OR a framework is on disk (the screen offers "Boot again (no rebuild)" whenever the framework this build made is there, and a boot that ran to its
/// time limit has consumed its request); `ceiling`: `os_proc_available_memory()` in bytes (0 = none).
pub fn reserve_decision(may_boot: bool, ceiling: u64) -> ReserveWhen {
    if !may_boot {
        ReserveWhen::Never
    } else if ceiling >= 5 * (1 << 30) {
        ReserveWhen::SkippedHighCeiling
    } else {
        ReserveWhen::AfterDlopen
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env::MapEnv;
    use crate::testutil::{TempDir, write};

    /// Review r3 §5.6: a region of size 0 (or one that ends at the top of the address space) ends the walk instead of asking for the same address forever.
    #[test]
    fn a_region_of_size_zero_or_at_the_top_ends_the_walk() {
        for (start, len) in [(0x1000usize, 0usize), (usize::MAX - 0xfff, 0x1000)] {
            let mut calls = 0;
            let mut seen = Vec::new();
            walk_regions(
                |addr, size, _depth| {
                    calls += 1;
                    assert!(
                        calls < 100,
                        "the walk does not end (asked {calls} times at {addr:#x})"
                    );
                    if *addr > start {
                        return None;
                    }
                    *addr = start;
                    *size = len;
                    Some((false, 7))
                },
                |r| seen.push((r.start, r.size)),
            );
            assert_eq!(seen, [(start as u64, len as u64)]);
        }
    }

    #[test]
    fn address_space_and_census_on_apple() {
        if !cfg!(target_vendor = "apple") {
            assert!(address_space().is_none());
            return;
        }
        let (free, largest) = address_space().unwrap();
        assert!(
            free >= largest && largest > 0,
            "free {free} largest {largest}"
        );
        let c = census("test").unwrap();
        assert!(
            c.starts_with("[gameapp] as-census test: ")
                && c.contains(" regions between ")
                && c.contains("tag "),
            "{c}"
        );
    }

    /// The short form of the region's record: its tag and its bounds are the ones the long form gives.
    #[cfg(target_vendor = "apple")]
    #[test]
    fn the_walk_sees_a_mapping_with_its_tag() {
        const TAG: u32 = 251;
        // SAFETY: an anonymous PROT_NONE mapping of this test's own, unmapped below; on Apple systems the descriptor of an anonymous mapping carries its VM tag (VM_MAKE_TAG).
        unsafe {
            let p = libc::mmap(
                std::ptr::null_mut(),
                0x40_0000,
                libc::PROT_NONE,
                libc::MAP_PRIVATE | libc::MAP_ANON,
                (TAG << 24) as i32,
                0,
            );
            assert_ne!(p, libc::MAP_FAILED);
            let mut seen = Vec::new();
            walk(|r| {
                if r.start == p as u64 {
                    seen.push((r.size, r.tag));
                }
            });
            libc::munmap(p, 0x40_0000);
            assert_eq!(seen, [(0x40_0000, TAG)]);
        }
    }

    #[test]
    fn plan_uses_the_profile_or_the_phone_proven_default() {
        let d = TempDir::new("vmplan");
        let p = d.join("profile.tsv");
        let env = MapEnv::new();
        write(&p, "mem_reserve\t0x140000000\nmem_alias\t0x118000000\n");
        let plan = plan_reserve(&p, &env);
        assert_eq!(
            (plan.want, plan.floor, plan.base_rest, plan.default_profile),
            (0x1_4000_0000, 0x2800_0000 + 0x1000_0000, 0x2800_0000, false)
        );
        write(&p, "nothing useful\n");
        let plan = plan_reserve(&p, &env);
        assert!(plan.default_profile && plan.want == 0x1_4000_0000);
        // an alias override moves the block: base + the override
        write(&p, "mem_reserve\t0x140000000\nmem_alias\t0x118000000\n");
        env.set("DM_ALIAS_SIZE", "0xc00000000");
        assert_eq!(plan_reserve(&p, &env).want, 0x2800_0000 + 0xc_0000_0000);
        env.set("DM_AS_SIZE", "0x30000000");
        assert_eq!(
            plan_reserve(&p, &env).want,
            0x3000_0000,
            "DM_AS_SIZE forces it"
        );
    }

    /// Plants vs. Zombies in LiveContainer: 16.62 GB wanted, 6.00 GB taken, then the GPU could not reserve 1 GB.
    #[test]
    fn a_block_at_the_wall_gives_the_gpu_room_back() {
        const GB: usize = 1 << 30;
        let (want, floor, took) = (0x4_2800_0000, 0x3800_0000, 6 * GB);
        // a virtual-address-memory game: 1 GB back, the phone-proven 5 GB block
        assert_eq!(
            trim_for_headroom(took, want, floor, true, DEFAULT_HEADROOM),
            5 * GB
        );
        // never under the proven block: a 5.5 GB hole gives back only 0.5 GB
        assert_eq!(
            trim_for_headroom(5 * GB + GB / 2, want, floor, true, DEFAULT_HEADROOM),
            5 * GB
        );
        // nor under the floor of a bigger base
        assert_eq!(
            trim_for_headroom(took, want, 5 * GB + GB / 2, true, DEFAULT_HEADROOM),
            5 * GB + GB / 2
        );
        // a block that got what it asked for, a game told only its real region, or DM_AS_HEADROOM=0: untouched
        assert_eq!(
            trim_for_headroom(took, took, floor, true, DEFAULT_HEADROOM),
            took
        );
        assert_eq!(
            trim_for_headroom(took, want, floor, false, DEFAULT_HEADROOM),
            took
        );
        assert_eq!(trim_for_headroom(took, want, floor, true, 0), took);
        // the environment and the profile drive it
        let d = TempDir::new("vmheadroom");
        let p = d.join("profile.tsv");
        write(
            &p,
            "mem_reserve\t0x428000000\nmem_alias\t0x400000000\nsys_resource\t0x1000000\n",
        );
        let env = MapEnv::new();
        let plan = plan_reserve(&p, &env);
        assert!(plan.vam);
        assert_eq!(keep_after_wall(&plan, took, &env), 5 * GB);
        let half = MapEnv::with(&[("DM_AS_HEADROOM", "0x80000000")]);
        assert_eq!(keep_after_wall(&plan, 8 * GB, &half), 6 * GB);
        let none = MapEnv::with(&[("DM_AS_HEADROOM", "0")]);
        assert_eq!(keep_after_wall(&plan, took, &none), took);
        // a game told only its backed region (0660 off) keeps all of it
        let told_real = MapEnv::with(&[("DM_ALIAS_OVERCOMMIT", "0")]);
        assert_eq!(keep_after_wall(&plan, took, &told_real), took);
        let told_console = MapEnv::with(&[("DM_ALIAS_OVERCOMMIT", "1")]);
        assert_eq!(keep_after_wall(&plan, took, &told_console), 5 * GB);
        write(&p, "mem_reserve\t0x428000000\nmem_alias\t0x400000000\n");
        assert!(!plan_reserve(&p, &env).vam);
    }

    #[test]
    fn reserve_decision_follows_the_ceiling() {
        assert_eq!(reserve_decision(false, 0), ReserveWhen::Never);
        assert_eq!(
            reserve_decision(true, 6132 << 20),
            ReserveWhen::SkippedHighCeiling,
            "the 6132 MiB device run: the engine used sparse files"
        );
        assert_eq!(
            reserve_decision(true, 3364 << 20),
            ReserveWhen::AfterDlopen,
            "at 3364 MiB the block follows the dlopen (trap 25)"
        );
        assert_eq!(reserve_decision(true, 0), ReserveWhen::AfterDlopen);
    }

    /// [`EARLY`] is one per process: the tests that take a block take turns.
    static RESERVE_TESTS: Mutex<()> = Mutex::new(());

    #[test]
    fn reserve_takes_a_prot_none_block_and_tells_the_engine_where() {
        let _one = RESERVE_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let d = TempDir::new("vmreserve");
        let p = d.join("profile.tsv");
        // a small profile so the test maps 640 MB of PROT_NONE address space (no memory is committed)
        write(&p, "mem_reserve\t0x40000000\nmem_alias\t0x30000000\n");
        let env = MapEnv::new();
        env.set("DM_AS_SIZE", "0x28000000");
        let lines = std::sync::Mutex::new(Vec::<String>::new());
        let say = |s: &str| lines.lock().unwrap().push(s.to_string());
        let Reserved { addr, size, split } = reserve_block(&p, &env, true, &say).unwrap();
        assert_eq!((size, split), (0x2800_0000, false));
        assert_eq!(env.get("DM_AS_AT").unwrap(), format!("{addr:#x}"));
        assert!(
            lines
                .lock()
                .unwrap()
                .iter()
                .any(|l| l.contains("took 0.62 GB") || l.contains("took 0.63 GB")),
            "{:?}",
            lines.lock().unwrap()
        );
        assert_eq!(early_block(), Some((addr, size)));
        // the block is address space only: it is released here so the test leaves the process as it found it
        release_block();
        assert_eq!(early_block(), None);
        release_block(); // nothing held: nothing unmapped
    }

    /// New Super Mario Bros. U Deluxe in LiveContainer: the block of its profile left no 4 GB for the window the engine maps for a 32-bit game.
    #[test]
    fn nothing_is_held_for_a_32_bit_game() {
        let _one = RESERVE_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let d = TempDir::new("vmarm32");
        let (p, flat) = (d.join("profile.tsv"), d.join("flat"));
        write(&p, "mem_reserve\t0x40000000\nmem_alias\t0x30000000\n");
        let fixups = flat.join("main.fixups.tsv");
        let boot = || {
            let env = MapEnv::new();
            reserve_for_guest(&flat, &p, &env, true, &|_| {});
            let held = (env.get("DM_AS_AT").is_some(), early_block().is_some());
            release_block();
            held
        };
        write(&fixups, "# ARCH\t32\n# BUILD_ID\t0\n0x10\tx\n");
        assert_eq!(boot(), (false, false));
        // its 64-bit updates, and a flat folder that says nothing
        write(&fixups, "# BUILD_ID\t0\n# ARCH\t64\n0x10\t# ARCH 32\n");
        assert_eq!(boot(), (true, true));
        std::fs::remove_file(&fixups).unwrap();
        assert_eq!(boot(), (true, true));
    }

    /// C-1.8: Horizon Chase 2 after a build in the same session, and in a new process.
    #[test]
    fn a_process_that_built_boots_only_with_the_room_a_new_one_has() {
        const GB: usize = 1 << 30;
        let mut plan = ReservePlan {
            want: 5 * GB,
            floor: 0x3800_0000,
            base_rest: 0x2800_0000,
            engine_alias: 0x1_1800_0000,
            default_profile: false,
            vam: false,
            vital: 0,
        };
        let whole = |size: usize| {
            Some(Reserved {
                addr: 0x70_0000_0000,
                size,
                split: false,
            })
        };
        let short = 5 * GB - 0x800_0000; // 4.88 GB
        assert!(needs_new_process(&plan, whole(short), Some(2 * GB as u64)).is_some());
        let why = needs_new_process(&plan, whole(5 * GB), Some(266 << 20)).unwrap();
        assert!(why.contains("0.26 GB"), "{why}");
        assert!(needs_new_process(&plan, None, None).is_some());
        assert_eq!(
            needs_new_process(&plan, whole(5 * GB), Some(GB as u64)),
            None
        );
        assert_eq!(needs_new_process(&plan, whole(5 * GB), None), None);
        // a virtual-address-memory game asks for more than any phone has: the proven block is enough
        plan.want = 0x4_2800_0000;
        plan.vam = true;
        assert_eq!(
            needs_new_process(&plan, whole(5 * GB), Some(GB as u64)),
            None
        );
        assert!(needs_new_process(&plan, whole(short), Some(GB as u64)).is_some());
    }

    #[test]
    fn plan_reserve_ignores_zero_or_negative_alias_and_as_size() {
        let d = TempDir::new("vmplan-zero-neg");
        let p = d.join("profile.tsv");
        write(&p, "mem_reserve\t0x140000000\nmem_alias\t0x118000000\n");
        for (k, v) in [
            ("DM_ALIAS_SIZE", "0"),
            ("DM_ALIAS_SIZE", "-1"),
            ("DM_AS_SIZE", "0"),
            ("DM_AS_SIZE", "-4096"),
        ] {
            let env = MapEnv::new();
            env.set(k, v);
            let plan = plan_reserve(&p, &env);
            assert_eq!(plan.want, 0x1_4000_0000, "{k}={v}");
            assert_eq!(plan.engine_alias, 0x1_1800_0000, "{k}={v}");
            assert!(plan.want >= plan.floor, "{k}={v}");
        }
    }

    // ---- the user's iPhone 15 Pro in LiveContainer (logs of 2026-12-22, iOS 27.2.1), after the dlopen of the framework ----

    const GB: u64 = 1 << 30;
    /// Super Mario 3D All-Stars: the framework of the four programs lies in the first 0.83 GB of the 6 GB range; two ranges below it.
    const COLLECTION: [(u64, u64); 3] = [
        (0x1_1ab5_4000, 0x2900_0000),
        (0x2_0000_0000, 0x2480_0000),
        (0x70_3566_0000, 0x71_8000_0000 - 0x70_3566_0000),
    ];
    /// Dead or Alive Xtreme 3: the framework fitted a lower range.
    const ALONE: [(u64, u64); 2] = [
        (0x1_1ab5_4000, 0x15c0_0000),
        (0x70_0000_0000, 0x1_8000_0000),
    ];
    /// The first run of the log: the menu of the collection, booted in the process that had just built it.
    const AFTER_BUILD: [(u64, u64); 2] = [
        (0x2_0000_0000, 0x0f80_0000),
        (0x70_4d1d_4000, 0x71_8000_0000 - 0x70_4d1d_4000),
    ];
    /// Super Mario Sunshine's memory rows (dm/games/010049900F546002/game.tsv, engine-patches-next/0741).
    const SUNSHINE: &str = "mem_reserve\t0x170000000\nmem_alias\t0x110000000\nmem_stack\t0x10000000\nsys_resource\t0x800000\nmem_alias_holes\t0x6000000+0x7c000000 0x86000000+0x3e000000 0xc6000000+0xa000000 0xd0200000+0x11e00000 0xe6000000+0x1c000000 0x108800000+0x7800000\n";
    /// What it maps, from a run on the Mac up to Delfino Airstrip (every svcMapPhysicalMemory, from the alias region's start): the SDK's node area, the first page, the main memory, the
    /// locked cache and the last megabytes of the GameCube's address space, and the coroutine stacks (their whole region: they are handed out from its start).
    const SUNSHINE_MAPS: [(u64, u64); 6] = [
        (0x0, 0x1000),
        (0x400_0000, 0x1000),
        (0x8400_0000, 0x180_0000),
        (0xe400_0000, 0x4000),
        (0x1_03f0_0000, 0x20_0000),
        (0x1_0440_0000, 0x400_0000),
    ];

    fn profile_of(d: &TempDir, text: &str) -> std::path::PathBuf {
        let p = d.join("game.tsv");
        write(&p, text);
        p
    }

    /// What `reserve_block` does in `free`, without a map: `Ok` a block with holes, `Err` the size of a block in one piece.
    fn simulate(p: &Path, free: &[(u64, u64)]) -> Result<SplitLayout, u64> {
        let env = MapEnv::new();
        let plan = plan_reserve(p, &env);
        if let Some(split) = split_plan(p, &env)
            && left_after_whole(plan.want as u64, free).is_none_or(|l| l < DEFAULT_HEADROOM as u64)
            && let Some(l) = split_layout(&split, free)
        {
            return Ok(l);
        }
        let hole = free.iter().map(|h| h.1).max().unwrap();
        let took = whole_size(&plan, |size, _| size as u64 <= hole).unwrap();
        Err(keep_after_wall(&plan, took, &env) as u64)
    }

    /// The table of 2026-12-22: only Sunshine changes.
    #[test]
    fn only_a_game_whose_whole_block_does_not_fit_gets_holes() {
        let d = TempDir::new("vmtable");
        let old_sunshine = SUNSHINE.split("mem_alias_holes").next().unwrap();
        let doa = "mem_reserve\t0x100000000\nmem_alias\t0x10000000\nmem_stack\t0x10000000\nsys_resource\t0x0\n";
        let mario64 = "mem_reserve\t0xe0000000\nmem_alias\t0x10000000\nmem_stack\t0x10000000\nsys_resource\t0x0\n";
        let odyssey = "mem_reserve\t0x140000000\nmem_alias\t0x118000000\nmem_stack\t0x10000000\nsys_resource\t0x1000000\n";
        let pvz = "mem_reserve\t0x428000000\nmem_alias\t0x400000000\nmem_stack\t0x10000000\nsys_resource\t0x1000000\n";
        for (what, text, free, whole) in [
            ("DOA alone", doa, &ALONE[..], 4 * GB),
            ("DOA's size beside a collection", doa, &COLLECTION, 4 * GB),
            ("Mario 64", mario64, &COLLECTION, 0xe000_0000),
            ("a 5 GB block", odyssey, &ALONE, 5 * GB),
            (
                "a 5 GB block beside a collection",
                odyssey,
                &COLLECTION,
                5 * GB,
            ),
            (
                "a 5 GB block after a build",
                odyssey,
                &AFTER_BUILD,
                5 * GB - 0x1000_0000,
            ),
            ("Plants vs. Zombies", pvz, &ALONE, 5 * GB),
            ("Sunshine before 0741", old_sunshine, &COLLECTION, 5 * GB),
        ] {
            assert_eq!(simulate(&profile_of(&d, text), free), Err(whole), "{what}");
        }
        let p = profile_of(&d, SUNSHINE);
        // where the whole block fits and leaves Metal 1 GB in one piece, nothing changes (a device with the entitlements, or a wide low range)
        assert_eq!(
            simulate(&p, &[(0x70_0000_0000, 64 * GB)]),
            Err(0x1_7000_0000)
        );
        assert_eq!(
            simulate(&p, &[(0x1_2000_0000, GB), (0x70_0000_0000, 6 * GB)]),
            Err(0x1_7000_0000)
        );
        for free in [&COLLECTION[..], &ALONE, &AFTER_BUILD] {
            assert!(simulate(&p, free).is_ok());
        }
    }

    /// Everything the game maps is held, every range held is free and none overlaps another, and what is left for Metal.
    #[test]
    fn sunshine_gets_every_region_whole_and_metal_the_rest() {
        let d = TempDir::new("vmsunshine");
        let p = profile_of(&d, SUNSHINE);
        let plan = split_plan(&p, &MapEnv::new()).unwrap();
        assert_eq!(
            (plan.alias, plan.heap_block, plan.holes.len()),
            (0x1_1000_0000, 0x5000_0000, 6)
        );
        for (free, front, left) in [
            (&COLLECTION[..], FRONT, 0xd3_u64),
            (&ALONE, FRONT, 0x109),
            (&AFTER_BUILD, FRONT, 0xbc),
        ] {
            let l = split_layout(&plan, free).unwrap();
            let alias = l.at + l.front;
            assert_eq!((l.front, alias % REGION_ALIGN), (front, 0));
            let held = |a: u64, n: u64| l.held.iter().any(|&(h, s)| a >= h && a + n <= h + s);
            assert!(held(l.at, l.front) && held(l.heap_at, plan.heap_block));
            for (o, n) in SUNSHINE_MAPS {
                assert!(held(alias + o, n), "alias +{o:#x}");
            }
            for &(a, n) in &l.held {
                assert!(n > 0 && (a | n) % PAGE == 0);
                assert!(
                    free.iter().any(|&(f, s)| a >= f && a + n <= f + s),
                    "{a:#x}+{n:#x}"
                );
            }
            assert!(
                l.held.windows(2).all(|w| w[0].0 + w[0].1 <= w[1].0),
                "{:x?}",
                l.held
            );
            // the holes the engine is told, less the heap and stacks, are what is not held
            for &(o, n) in &plan.holes {
                for &(a, s) in &l.held {
                    assert!(
                        a + s <= alias + o
                            || a >= alias + o + n
                            || (a, s) == (l.heap_at, plan.heap_block)
                    );
                }
            }
            let big = free.iter().map(|h| h.1).max().unwrap();
            let total: u64 = l.held.iter().map(|h| h.1).sum();
            assert_eq!((big - total) >> 24, left, "left in the range, in 16 MB");
        }
        // the numbers the Mac bench runs (Shared/idees/E): the layout the iPhone gets
        let l = split_layout(&plan, &COLLECTION).unwrap();
        assert_eq!(
            (l.at, l.front, l.heap_at),
            (0x70_3580_0000, 0x1000_0000, 0x70_4b80_0000)
        );
    }

    /// The heap and stacks lie in the region's last hole here, which the end of the range cuts short: with a smaller front the region starts lower, and the hole holds them.
    #[test]
    fn a_smaller_front_makes_room_in_the_last_hole() {
        let plan = SplitPlan {
            alias: 0x8000_0000,
            heap_block: 0x4000_0000,
            holes: vec![(0x2000_0000, 0x6000_0000)],
        };
        let need = 0x2000_0000 + 0x4000_0000;
        let l = |room: u64| {
            split_layout(&plan, &[(0x70_0000_0000, room)]).map(|l| (l.front, l.heap_at))
        };
        assert_eq!(l(need + 0x1000_0000), Some((0x1000_0000, 0x70_3000_0000)));
        assert_eq!(l(need + 0x800_0000), Some((0x800_0000, 0x70_2800_0000)));
        assert_eq!(l(need + 0x200_0000), Some((0x200_0000, 0x70_2200_0000)));
        assert_eq!(l(need), None);
    }

    /// The front is what a short range costs; then nothing fits, and a block in one piece that cannot hold what the game maps says so.
    #[test]
    fn a_short_range_costs_the_front_first() {
        let d = TempDir::new("vmfront");
        let p = profile_of(&d, SUNSHINE);
        let plan = split_plan(&p, &MapEnv::new()).unwrap();
        let reach = 0x1_0880_0000u64;
        let fits = |room: u64| split_layout(&plan, &[(0x70_0000_0000, room)]).map(|l| l.front);
        assert_eq!(fits(reach + 0x1000_0000), Some(0x1000_0000));
        assert_eq!(fits(reach + 0x1000_0000 - PAGE), Some(0x800_0000));
        assert_eq!(fits(reach + 0x200_0000), Some(0x200_0000));
        assert_eq!(fits(reach + 0x200_0000 - PAGE), None);
        // one piece: the least that holds everything is tried by itself, and is not given back to Metal
        let whole = plan_reserve(&p, &MapEnv::new());
        assert_eq!(whole.vital as u64, 0x6000_0000 + reach);
        let took = |room: usize| whole_size(&whole, |s, _| s <= room).unwrap();
        assert_eq!(took(whole.vital), whole.vital);
        assert_eq!(took(whole.vital - 1), whole.vital - 0x800_0000);
        assert_eq!(
            keep_after_wall(&whole, whole.vital, &MapEnv::new()),
            whole.vital
        );
        assert_eq!(
            keep_after_wall(&whole, 0x1_4800_0000, &MapEnv::new()),
            5 * GB as usize,
            "5.12 GB hold too little anyway: as before"
        );
        // and a block in one piece asked for in env.txt stays one
        assert_eq!(
            split_plan(&p, &MapEnv::with(&[("DM_ALIAS_SIZE", "0xe0000000")])),
            None
        );
        // the profile's own size, which `profile::set_alias_size` sets for a game kept at it, asks for nothing else
        assert!(split_plan(&p, &MapEnv::with(&[("DM_ALIAS_SIZE", "0x110000000")])).is_some());
    }

    #[test]
    fn a_holes_row_is_read_whole_or_not_at_all() {
        let of = |row: &str| {
            alias_holes(
                &format!("# mem_alias_holes\t0x4000+0x4000\nmem_alias_holes\t{row}\n"),
                0x10_0000,
            )
        };
        assert_eq!(
            of("0x4000+0x4000 0x10000+0xf0000 # why"),
            [(0x4000, 0x4000), (0x1_0000, 0xf_0000)]
        );
        for bad in [
            "",
            "0x4000",
            "0x4000+0",
            "0x4000+0x1000",
            "0x8000+0x4000 0x4000+0x4000",
            "0x4000+0x100000",
            "0x4000+0x4000 x",
        ] {
            assert_eq!(of(bad), [], "{bad}");
        }
        assert_eq!(alias_holes("mem_alias\t0x100000\n", 0x10_0000), []);
    }

    /// The real maps: a block with holes is held in pieces, what lies in the holes stays, and it all goes when this process will not boot.
    #[test]
    fn a_block_with_holes_is_held_in_pieces_and_given_back() {
        let _one = RESERVE_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let plan = SplitPlan {
            alias: 0x3000_0000,
            heap_block: 0x800_0000,
            holes: vec![(0x40_0000, 0x1c00_0000), (0x2000_0000, 0x1000_0000)],
        };
        let env = MapEnv::new();
        let lines = Mutex::new(Vec::<String>::new());
        let got =
            reserve_split(&plan, &env, &|s: &str| lines.lock().unwrap().push(s.into())).unwrap();
        assert!(
            got.split
                && got.size as u64
                    == 0x1000_0000 + 0x40_0000 + (0x2000_0000 - 0x1c40_0000) + 0x800_0000
        );
        let at = crate::util::parse_int0(&env.get("DM_AS_AT").unwrap()).unwrap() as u64;
        let heap = crate::util::parse_int0(&env.get("DM_AS_HEAP_AT").unwrap()).unwrap() as u64;
        let alias = at + 0x1000_0000;
        assert_eq!(env.get("DM_AS_FRONT").as_deref(), Some("0x10000000"));
        assert_eq!(
            env.get("DM_AS_HOLES").as_deref(),
            Some("0x400000+0x1c000000,0x20000000+0x10000000")
        );
        assert!(env.get("DM_ALIAS_SIZE").is_none());
        assert_eq!(heap, alias + 0x40_0000);
        assert!(!hold(alias, PAGE) && !hold(heap, PAGE), "both are taken");
        assert!(
            lines.lock().unwrap()[0].contains("in 3 pieces"),
            "{:?}",
            lines.lock().unwrap()
        );
        assert!(hold(alias, PAGE) || early().len() == 3);
        release_block();
        assert!(early().is_empty());
        assert!(hold(heap, PAGE), "given back");
        // SAFETY: the page held on the line above.
        unsafe { libc::munmap(heap as *mut libc::c_void, PAGE as usize) };
    }

    /// The first boot after a build in the same process: a block with holes needs less beside it, and is not « less than the profile's block ».
    #[test]
    fn a_block_with_holes_may_boot_after_a_build() {
        let d = TempDir::new("vmafterbuild");
        let plan = plan_reserve(&profile_of(&d, SUNSHINE), &MapEnv::new());
        let got = |split| {
            Some(Reserved {
                addr: 0x70_5d20_0000,
                size: if split { 0x7f00_0000 } else { 5 * GB as usize },
                split,
            })
        };
        assert_eq!(
            needs_new_process(&plan, got(true), Some(SPLIT_HEADROOM)),
            None
        );
        assert!(needs_new_process(&plan, got(true), Some(SPLIT_HEADROOM - 1)).is_some());
        let why = needs_new_process(&plan, got(false), Some(2 * GB)).unwrap();
        assert!(why.contains("5.00 GB instead of 5.63 GB"), "{why}");
    }
}
