//! Katana Engine's worker pool (`AppDefaultWorker` / `AppHighPrioWorker`) sleeps on a condition variable until its queue's head and tail differ, while the
//! producers move the tail and call `notify_one` without the worker's mutex: the wake-up can be lost and the game hangs (Dynasty Warriors: Origins).
//! Each such caller goes through a trampoline that locks and unlocks that mutex first. A port of `katana_worker_wake_sites` of nxnative `patch_nso.py`
//! (fd590c60e). Anything doubtful (not exactly one worker loop, a missing import) leaves the module as it is.

use crate::Res;
use crate::matching::Image;
use crate::rewriter::{CutRow, Rw};
use ibuilder_a64::asm;
use std::collections::HashMap;

const NOTIFY: &str = "_ZNSt3__118condition_variable10notify_oneEv";

struct Plan {
    lock: i64,
    unlock: i64,
    notify: i64,
    mu_off: u32,
    cv_off: u32,
    /// (call site, `bl` rather than a tail `b`)
    sites: Vec<(i64, bool)>,
}

fn word(img: &[u8], at: i64) -> u32 {
    u32::from_le_bytes(img[at as usize..at as usize + 4].try_into().unwrap())
}

fn is_ret(w: u32) -> bool {
    w == 0xD65F_03C0 || w == 0xD65F_0FFF
}

/// (target, is `bl`) of a `b` / `bl`
fn branch(at: i64, w: u32) -> Option<(i64, bool)> {
    matches!(w & 0xFC00_0000, 0x9400_0000 | 0x1400_0000).then(|| {
        (
            at + ((((w & 0x03FF_FFFF) << 6) as i32 >> 6) as i64) * 4,
            w >> 31 == 1,
        )
    })
}

/// the instructions of `lo..hi`, last one first
fn back(lo: i64, hi: i64) -> impl Iterator<Item = i64> {
    (1..=(hi - lo) / 4).map(move |i| hi - 4 * i)
}

/// the register `mov x0, xN` copies, last one in `lo..hi`
fn mov_x0_src(img: &[u8], lo: i64, hi: i64) -> Option<u32> {
    back(lo, hi)
        .map(|p| word(img, p))
        .find(|w| w & 0xFFE0_FFFF == 0xAA00_03E0)
        .map(|w| (w >> 16) & 31)
}

/// `(base, imm)` of the last `add x<rd>, x<base>, #imm` in `lo..hi`, not looking past a `ret`
fn add_imm(img: &[u8], lo: i64, hi: i64, rd: u32, base: Option<u32>) -> Option<(u32, u32)> {
    for p in back(lo, hi) {
        let w = word(img, p);
        if is_ret(w) {
            break;
        }
        if w & 0xFFC0_001F == 0x9100_0000 | rd {
            let (rn, imm) = ((w >> 5) & 31, (w >> 10) & 0xFFF);
            if rn != 31 && base.is_none_or(|b| b == rn) {
                return Some((rn, imm));
            }
        }
    }
    None
}

/// PLT entries (`adrp x16; ldr x17; add x16; br x17`) of the four imports
fn plt_entries(img: &[u8], text_end: i64, imports: &HashMap<i64, String>) -> Option<[i64; 4]> {
    const WANT: [&str; 4] = [
        "_ZNSt3__15mutex4lockEv",
        "_ZNSt3__15mutex6unlockEv",
        "_ZNSt3__118condition_variable4waitERNS_11unique_lockINS_5mutexEEE",
        NOTIFY,
    ];
    let mut found = [None; 4];
    for t in (0..text_end - 12).step_by(4) {
        if word(img, t + 12) != 0xD61F_0220 {
            continue;
        }
        let (a, b, c) = (word(img, t), word(img, t + 4), word(img, t + 8));
        if a & 0x9F00_001F != 0x9000_0010
            || b & 0xFFC0_03FF != 0xF940_0211
            || c & 0xFFC0_03FF != 0x9100_0210
        {
            continue;
        }
        let imm = ((((a >> 5) & 0x7FFFF) << 2 | (a >> 29) & 3) << 11) as i32 >> 11;
        let lo = ((b >> 10) & 0xFFF) * 8;
        if (c >> 10) & 0xFFF != lo {
            continue;
        }
        let slot = (t & !0xFFF) + ((imm as i64) << 12) + lo as i64;
        if let Some(k) = imports
            .get(&slot)
            .and_then(|name| WANT.iter().position(|w| w == name))
        {
            found[k] = Some(t);
        }
    }
    Some([found[0]?, found[1]?, found[2]?, found[3]?])
}

/// The worker sleep loops `(lock call, mutex offset, cv offset)` and, when there is exactly one, what to patch.
fn find(
    img: &[u8],
    text_end: i64,
    ranges: &[(i64, i64)],
    imports: &HashMap<i64, String>,
) -> (Vec<(i64, u32, u32)>, Option<Plan>) {
    let Some([lock, unlock, wait, notify]) = plt_entries(img, text_end, imports) else {
        return (Vec::new(), None);
    };
    let mut loops = Vec::new();
    for &(s, e) in ranges {
        for at in (s..e - 3).step_by(4) {
            if branch(at, word(img, at)) != Some((wait, true)) {
                continue;
            }
            // the lock before it and the unlock after it, in the same function
            let mut lock_at = None;
            for p in back(s.max(at - 96), at) {
                let w = word(img, p);
                if is_ret(w) {
                    break;
                }
                if branch(p, w) == Some((lock, true)) {
                    lock_at = Some(p);
                    break;
                }
            }
            let Some(lock_at) = lock_at else { continue };
            let unlocks = (at + 4..e.min(at + 48))
                .step_by(4)
                .take_while(|&p| !is_ret(word(img, p)))
                .any(|p| branch(p, word(img, p)) == Some((unlock, true)));
            if !unlocks {
                continue;
            }
            // between them: two adjacent 32-bit atomic loads of one object, cmp, b.ne past the wait
            let mut loads: Vec<(u32, u32)> = Vec::new();
            let (mut has_cmp, mut has_bne) = (false, false);
            for p in (lock_at + 4..at).step_by(4) {
                let w = word(img, p);
                let casal_load = w & 0xFFE0_FC1F == 0x88E0_FC1F;
                let ldar = matches!(w & 0xFFFF_FC00, 0x88DF_FC00 | 0xB8BF_C000);
                if casal_load || ldar {
                    let lo = (lock_at + 4).max(p - 16);
                    loads.extend(add_imm(img, lo, p, (w >> 5) & 31, None));
                } else if w & 0x7FE0_FC1F == 0x6B00_001F {
                    has_cmp = true;
                } else if w & 0xFF00_001F == 0x5400_0001 && has_cmp {
                    let d = (((w >> 5) & 0x7FFFF) << 13) as i32 >> 13;
                    has_bne |= p + d as i64 * 4 > at;
                }
            }
            if loads.len() < 2 || !has_bne {
                continue;
            }
            let Some(base) = loads
                .windows(2)
                .find(|p| p[0].0 == p[1].0 && p[1].1 == p[0].1 + 4)
                .map(|p| p[0].0)
            else {
                continue;
            };
            let rm = mov_x0_src(img, s.max(lock_at - 24), lock_at);
            let rc = mov_x0_src(img, (lock_at + 4).max(at - 16), at);
            let (Some(rm), Some(rc)) = (rm, rc) else {
                continue;
            };
            let lo = s.max(lock_at - 320);
            let mu = add_imm(img, lo, lock_at, rm, Some(base));
            let cv = add_imm(img, lo, lock_at, rc, Some(base));
            if let (Some((_, mu)), Some((_, cv))) = (mu, cv)
                && cv == mu + 8
            {
                loops.push((lock_at, mu, cv));
            }
        }
    }
    let [(_, mu_off, cv_off)] = loops[..] else {
        return (loops, None);
    };
    // every `notify_one(object + cv_off)` that does not hold a lock
    let mut sites = Vec::new();
    for &(s, e) in ranges {
        for at in (s + 4..e - 3).step_by(4) {
            let Some((to, is_bl)) = branch(at, word(img, at)) else {
                continue;
            };
            if to != notify {
                continue;
            }
            let prev = word(img, at - 4);
            if prev & 0xFFC0_001F != 0x9100_0000
                || (prev >> 10) & 0xFFF != cv_off
                || (prev >> 5) & 31 == 31
            {
                continue;
            }
            let locked = back(s.max(at - 80), at)
                .take_while(|&p| !is_ret(word(img, p)))
                .any(|p| branch(p, word(img, p)).is_some_and(|(to, _)| to == lock));
            if !locked {
                sites.push((at, is_bl));
            }
        }
    }
    let plan = (!sites.is_empty()).then_some(Plan {
        lock,
        unlock,
        notify,
        mu_off,
        cv_off,
        sites,
    });
    (loops, plan)
}

/// Patches `main` after the scan: the sites and code ranges are known, detection reads the file's words.
pub(crate) fn run(rw: &mut Rw) -> Res<()> {
    let (text_end, ranges) = (rw.text_end, rw.code_ranges.clone());
    let found = rw.img.with_orig(|img| {
        // most games: no such import, nothing else is read
        memchr::memmem::find(img, NOTIFY.as_bytes())?;
        let slots = Image::new(img, text_end).ok()?.import_slots().clone();
        Some(find(img, text_end, &ranges, &slots))
    });
    let Some((loops, plan)) = found else {
        return Ok(());
    };
    let name = rw.name.clone();
    if loops.len() > 1 {
        rw.say(format!(
            "[RED] {name}: {} functions match Katana worker wake loop, leaving notify_one callers alone",
            loops.len()
        ));
    }
    let Some(plan) = plan else {
        return Ok(());
    };
    let delta = plan.cv_off - plan.mu_off;
    let mut trampolines: HashMap<i64, i64> = HashMap::new(); // patch area -> trampoline
    let mut patched = 0;
    for &(at, is_bl) in &plan.sites {
        if rw.kind_at(at).is_some()
            || rw.in_window(at)
            || rw.done.contains(&at)
            || rw.spin_words.contains(&at)
            || rw.img.w(at) != rw.img.orig_word(at)
        {
            continue;
        }
        rw.use_area(at);
        let tramp = match trampolines.get(&rw.patch_base()) {
            Some(&t) => t,
            None => {
                let t = rw.here();
                let (Ok(lock), Ok(unlock), Ok(notify)) = (
                    asm::bl(t + 20, plan.lock),
                    asm::bl(t + 28, plan.unlock),
                    asm::bl(t + 36, plan.notify),
                ) else {
                    continue;
                };
                for w in [
                    0xA9BE_7BFD,                 // stp x29, x30, [sp, #-0x20]!
                    0xF900_0BF3,                 // str x19, [sp, #0x10]
                    0x9100_03FD,                 // mov x29, sp
                    0xD100_0013 | (delta << 10), // sub x19, x0, #(cv_off - mu_off)
                    0xAA13_03E0,                 // mov x0, x19
                    lock,
                    0xAA13_03E0, // mov x0, x19
                    unlock,
                    0x9100_0260 | (delta << 10), // add x0, x19, #(cv_off - mu_off)
                    notify,
                    0xF940_0BF3, // ldr x19, [sp, #0x10]
                    0xA8C2_7BFD, // ldp x29, x30, [sp], #0x20
                    0xD65F_03C0, // ret
                ] {
                    rw.emit(w);
                }
                trampolines.insert(rw.patch_base(), t);
                t
            }
        };
        let Ok(w) = (if is_bl {
            asm::bl(at, tramp)
        } else {
            asm::b(at, tramp)
        }) else {
            continue;
        };
        let old = format!("{:08x}", rw.img.w(at).swap_bytes());
        rw.img.set(at, w);
        rw.cuts.push(CutRow {
            off: at,
            old,
            new: format!("{:08x}", w.swap_bytes()),
            why: format!(
                "Katana worker wake: lock+unlock +{:#x} before notify_one +{:#x}",
                plan.mu_off, plan.cv_off
            ),
        });
        rw.stat("katana_worker_wake");
        patched += 1;
    }
    rw.say(format!(
        "{name}: Katana worker wake fix at {patched} notify_one callers (mutex +{:#x}, cv +{:#x}, loop {name}+{:#x})",
        plan.mu_off, plan.cv_off, loops[0].0
    ));
    Ok(())
}
