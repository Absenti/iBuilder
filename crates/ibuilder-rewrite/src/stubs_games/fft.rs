//! FINAL FANTASY TACTICS - The Ivalice Chronicles (010038B015560000): `MATCH_STUBS` of `dm/games/010038B015560000/patches.py`: the job pool's signal wrapper sets the
//! wait wrapper's pending word before it signals the pool's single auto-clear event, so a wake-up that reached the wrong worker is passed on (a lost wake-up of the
//! game's own job pool). Structurally matched across updates via `nn::os::WaitEvent`/`SignalEvent` wrappers and worker wake callers.

use crate::Res;
use crate::matching::{Image, MatchError};
use crate::stubs::{Found, RulePort, StubCtx};
use crate::stubs_games::GamePort;
use ibuilder_a64::asm::{b, ldrx, strx};
use std::collections::{BTreeSet, HashMap, HashSet};

pub static PORT: GamePort = GamePort {
    profile: "010038B015560000",
    digest: "f6499b10ed4fb1f9",
    frame_step: &[],
    stubs: &[],
    match_frame_step: &[],
    match_stubs: &[(
        "main",
        &[RulePort {
            stub: job_pool_wake,
            find: None,
            locate: Some(locate_job_pool_wake),
        }],
    )],
};

const SYM_WAIT_EVENT: &str = "_ZN2nn2os9WaitEventEPNS0_9EventTypeE";
const SYM_SIGNAL_EVENT: &str = "_ZN2nn2os11SignalEventEPNS0_9EventTypeE";
const SYM_UNLOCK_MUTEX: &str = "_ZN2nn2os11UnlockMutexEPNS0_9MutexTypeE";
const LDR_X0_X0: u32 = 0xf9400000;
const RET_WORD: u32 = 0xd65f03c0;
const NOP_WORD: u32 = 0xd503201f;

fn signed(n: u32, bits: u32) -> i64 {
    let n = n as i64;
    if n & (1 << (bits - 1)) != 0 {
        n - (1 << bits)
    } else {
        n
    }
}

fn rd_u32(img: &[u8], off: i64) -> u32 {
    let o = off as usize;
    u32::from_le_bytes(img[o..o + 4].try_into().unwrap())
}

fn is_epilogue_word(w: u32) -> bool {
    w == NOP_WORD
        || (w & 0xffc003e0) == 0xa94003e0 // ldp xRt, xRt2, [sp, #imm]
        || (w & 0xffc003e0) == 0xa8c003e0 // ldp xRt, xRt2, [sp], #imm
        || (w & 0xffc003e0) == 0xf94003e0 // ldr xRt, [sp, #imm]
        || (w & 0xffe00fe0) == 0xf84007e0 // ldr xRt, [sp], #simm
        || (w & 0xff8003ff) == 0x910003ff // add sp, sp, #imm
}

fn is_prologue_store(w: u32) -> bool {
    (w & 0xffc003e0) == 0xa90003e0 // stp xRt, xRt2, [sp, #imm]
        || (w & 0xffc003e0) == 0xa98003e0 // stp xRt, xRt2, [sp, #imm]!
        || (w & 0xffc003e0) == 0xf90003e0 // str xRt, [sp, #imm]
        || (w & 0xffe00fe0) == 0xf8000fe0 // str xRt, [sp, #simm]!
        || (w & 0xff8003ff) == 0xd10003ff // sub sp, sp, #imm
        || (w & 0xff8003e0) == 0x910003e0 // add xRd, sp, #imm (mov x29, sp)
}

/// Returns `Some((is_bl, target))` for direct `b`/`bl` instructions.
fn branch_target(addr: i64, w: u32) -> Option<(bool, i64)> {
    if (w & 0x7c000000) == 0x14000000 {
        Some(((w >> 31) != 0, addr + signed(w & 0x3ffffff, 26) * 4))
    } else {
        None
    }
}

fn track_arg0_step(w: u32, arg_off: &mut HashMap<u32, i64>) -> (bool, bool) {
    if w == NOP_WORD || is_prologue_store(w) {
        if (w & 0xff8003e0) == 0x910003e0 {
            arg_off.remove(&(w & 31));
        }
        return (true, false);
    }
    if (w & 0xffe0ffe0) == 0xaa0003e0 {
        // mov xRd, xRm
        let rd = w & 31;
        let rm = (w >> 16) & 31;
        if rd != 31 {
            if let Some(&off) = arg_off.get(&rm) {
                arg_off.insert(rd, off);
            } else {
                arg_off.remove(&rd);
            }
        }
        return (true, false);
    }
    if (w & 0xff800000) == 0x91000000 {
        // add xRd, xRn, #imm
        let rd = w & 31;
        let rn = (w >> 5) & 31;
        if rd != 31 {
            if rn != 31
                && let Some(&base) = arg_off.get(&rn)
            {
                let sh = if (w >> 22) & 1 != 0 { 12 } else { 0 };
                let imm = (((w >> 10) & 0xfff) as i64) << sh;
                arg_off.insert(rd, base + imm);
            } else {
                arg_off.remove(&rd);
            }
        }
        return (true, false);
    }
    if (w & 0xffe00c00) == 0xf8400400 {
        // ldr xRt, [xRn], #simm9 (post-index)
        let rt = w & 31;
        let rn = (w >> 5) & 31;
        let simm = signed((w >> 12) & 0x1ff, 9);
        let loaded = rt == 0 && arg_off.get(&rn) == Some(&0);
        if rn != rt
            && let Some(off) = arg_off.get_mut(&rn)
        {
            *off += simm;
        }
        arg_off.remove(&rt);
        return (true, loaded);
    }
    if (w & 0xffc00000) == 0xf9400000 {
        // ldr xRt, [xRn, #uimm]
        let rt = w & 31;
        let rn = (w >> 5) & 31;
        let off = (((w >> 10) & 0xfff) as i64) * 8;
        let loaded = rt == 0 && off == 0 && arg_off.get(&rn) == Some(&0);
        arg_off.remove(&rt);
        return (true, loaded);
    }
    (false, false)
}

fn match_wait_wrapper(module: &mut Image, start: i64, end: i64, wait_offs: &[i64]) -> Option<i64> {
    if wait_offs.len() != 1 || !(0x24..=0x100).contains(&(end - start)) {
        return None;
    }
    let wait_idx = (wait_offs[0] / 4) as usize;
    let words: Vec<u32> = module.image[start as usize..end as usize]
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| u32::from_le_bytes(*c))
        .collect();
    let mut arg_off: HashMap<u32, i64> = HashMap::from([(0, 0)]);
    let mut loaded_event = false;
    for &w in &words[..wait_idx] {
        let (ok, did_load) = track_arg0_step(w, &mut arg_off);
        if !ok {
            return None;
        }
        loaded_event = loaded_event || did_load;
    }
    if !loaded_event {
        return None;
    }
    // bl WaitEvent clobbers caller-saved registers x0..x18.
    arg_off.retain(|&r, _| (19..=28).contains(&r));
    let mut i = wait_idx + 1;
    while i + 3 < words.len() {
        let w = words[i];
        if (w & 0xffff7c00) == 0xc85f7c00 {
            // ld(a)xr xVal, [xP]
            break;
        }
        let (ok, _) = track_arg0_step(w, &mut arg_off);
        if !ok {
            return None;
        }
        i += 1;
    }
    if i + 3 >= words.len() {
        return None;
    }
    let (ldxr, stxr, loop_br, br) = (words[i], words[i + 1], words[i + 2], words[i + 3]);
    if (ldxr & 0xffff7c00) != 0xc85f7c00 {
        return None;
    }
    let val_reg = ldxr & 31;
    let p_reg = (ldxr >> 5) & 31;
    if val_reg == 31 {
        return None;
    }
    let &pending_off = arg_off.get(&p_reg)?;
    if pending_off <= 0 || pending_off % 8 != 0 || pending_off > 0x7ff8 {
        return None;
    }
    if (stxr & 0xffe07c1f) != 0xc8007c1f || ((stxr >> 5) & 31) != p_reg {
        return None;
    }
    let st_reg = (stxr >> 16) & 31;
    if st_reg == 31 {
        return None;
    }
    if (loop_br & 0xff00001f) != (0x35000000 | st_reg) {
        return None; // cbnz wSt, ldxr
    }
    if start + ((i + 2) as i64) * 4 + signed((loop_br >> 5) & 0x7ffff, 19) * 4
        != start + (i as i64) * 4
    {
        return None;
    }
    // Branch on cleared pending value: cbz xVal -> return block, or cbnz xVal -> re-signal block.
    let br_addr = start + ((i + 3) as i64) * 4;
    let br_target = br_addr + signed((br >> 5) & 0x7ffff, 19) * 4;
    if !(start <= br_target && br_target < end) || br_target % 4 != 0 {
        return None;
    }
    let (sig_idx, ret_idx) = if (br & 0xff00001f) == (0xb4000000 | val_reg) {
        (i + 4, ((br_target - start) / 4) as usize)
    } else if (br & 0xff00001f) == (0xb5000000 | val_reg) {
        (((br_target - start) / 4) as usize, i + 4)
    } else {
        return None;
    };
    // Verify return block: epilogue-only ending in ret.
    let mut j = ret_idx;
    while j < words.len() && j - ret_idx <= 8 && is_epilogue_word(words[j]) {
        j += 1;
    }
    if j >= words.len() || words[j] != RET_WORD {
        return None;
    }
    // Verify re-signal block: ldr x0, [xBase] (arg0 + 0) + epilogue ending in `b SignalEvent`.
    let mut k = sig_idx;
    let mut reloaded = false;
    while k < words.len() && k - sig_idx <= 10 {
        let w = words[k];
        if (w & 0xffc00000) == 0xf9400000 {
            let rt = w & 31;
            let rn = (w >> 5) & 31;
            let off = (((w >> 10) & 0xfff) as i64) * 8;
            if rt == 0 && off == 0 && arg_off.get(&rn) == Some(&0) {
                reloaded = true;
                k += 1;
                continue;
            }
        }
        if is_epilogue_word(w) {
            k += 1;
            continue;
        }
        if let Some((false, tgt)) = branch_target(start + (k as i64) * 4, w)
            && reloaded
            && module.plt_import(tgt).as_deref() == Some(SYM_SIGNAL_EVENT)
        {
            return Some(pending_off);
        }
        return None;
    }
    None
}

fn direct_callers(module: &Image, target: i64) -> Vec<(i64, i64, bool)> {
    let img = module.image;
    let mut out = Vec::new();
    for &(fs, fe) in &module.function_list {
        let mut addr = fs;
        while addr < fe {
            let w = rd_u32(img, addr);
            if (w & 0x7c000000) == 0x14000000 && addr + signed(w & 0x3ffffff, 26) * 4 == target {
                out.push((fs, addr, (w >> 31) != 0));
            }
            addr += 4;
        }
    }
    out
}

fn event_off_before_wait(
    module: &Image,
    fn_start: i64,
    call_addr: i64,
    unlock_plts: &HashSet<i64>,
) -> Option<i64> {
    let fn_end = module.functions[&fn_start];
    let img = module.image;
    let mut has_unlock = false;
    let mut addr = fn_start;
    while addr < call_addr {
        if let Some((true, tgt)) = branch_target(addr, rd_u32(img, addr))
            && unlock_plts.contains(&tgt)
        {
            has_unlock = true;
            break;
        }
        addr += 4;
    }
    if !has_unlock {
        return None;
    }
    let lo = fn_start.max(call_addr - 24);
    let mut addr = call_addr - 4;
    while addr >= lo {
        let w = rd_u32(img, addr);
        if (w & 0x7c000000) == 0x14000000
            || (w & 0xfe000000) == 0x54000000
            || (w & 0x7e000000) == 0x34000000
        {
            break;
        }
        if (w & 0xffc0001f) == 0xf9400000 {
            // ldr x0, [xRn, #uimm]
            let rn = (w >> 5) & 31;
            let off = (((w >> 10) & 0xfff) as i64) * 8;
            if rn != 31 && off > 0 && fn_end >= call_addr + 4 {
                return Some(off);
            }
            return None;
        }
        if (w & 0xffe0ffe0) == 0xaa0003e0 && (w & 31) == 0 {
            return None;
        }
        if (w & 0xff80001f) == 0x91000000 {
            return None;
        }
        addr -= 4;
    }
    None
}

fn is_pool_wake_call(
    module: &Image,
    fn_start: i64,
    call_addr: i64,
    is_bl: bool,
    event_off: i64,
    unlock_plts: &HashSet<i64>,
) -> bool {
    let img = module.image;
    // Step 1: locate `ldr x0, [xW, #event_off]` feeding the call.
    let lo_ldr = fn_start.max(call_addr - if !is_bl { 32 } else { 16 });
    let mut ldr_addr = None;
    let mut worker_reg = None;
    let mut addr = call_addr - 4;
    while addr >= lo_ldr {
        let w = rd_u32(img, addr);
        if (w & 0xffc0001f) == 0xf9400000 {
            let rn = (w >> 5) & 31;
            let off = (((w >> 10) & 0xfff) as i64) * 8;
            if rn != 31 && off == event_off {
                ldr_addr = Some(addr);
                worker_reg = Some(rn);
                break;
            }
            return false;
        }
        if (w & 0x7c000000) == 0x14000000
            || (w & 0xfe000000) == 0x54000000
            || (w & 0x7e000000) == 0x34000000
        {
            return false;
        }
        addr -= 4;
    }
    let (Some(ldr_addr), Some(worker_reg)) = (ldr_addr, worker_reg) else {
        return false;
    };
    // Step 2: immediately before ldr_addr, expect `cmp wS, #1; b.ne` after `bl UnlockMutex`.
    let lo_chk = fn_start.max(ldr_addr - 40);
    let mut bne_addr = None;
    let mut cmp_addr = None;
    let mut state_reg = None;
    let mut unlock_addr = None;
    let mut addr = ldr_addr - 4;
    while addr >= lo_chk {
        let w = rd_u32(img, addr);
        if bne_addr.is_none() {
            if (w & 0xff00001f) == 0x54000001 {
                bne_addr = Some(addr);
            } else if (w & 0xffc00000) == 0xb9400000 || w == NOP_WORD {
                addr -= 4;
                continue;
            } else {
                return false;
            }
        } else if cmp_addr.is_none() {
            if (w & 0xfffffc1f) == 0x7100041f {
                cmp_addr = Some(addr);
                state_reg = Some((w >> 5) & 31);
            } else {
                return false;
            }
        } else if unlock_addr.is_none() {
            let br = branch_target(addr, w);
            if let Some((true, tgt)) = br
                && unlock_plts.contains(&tgt)
            {
                unlock_addr = Some(addr);
                break;
            }
            if br.is_some() || (w & 0xfe000000) == 0x54000000 || (w & 0x7e000000) == 0x34000000 {
                return false;
            }
        } else {
            break;
        }
        addr -= 4;
    }
    let (Some(unlock_addr), Some(state_reg)) = (unlock_addr, state_reg) else {
        return false;
    };
    // Step 3: verify wS was loaded from the same worker pointer [xW, #state_off] just before UnlockMutex.
    let lo_st = fn_start.max(unlock_addr - 16);
    let mut addr = unlock_addr - 4;
    while addr >= lo_st {
        let w = rd_u32(img, addr);
        if (w & 0x7c000000) == 0x14000000
            || (w & 0xfe000000) == 0x54000000
            || (w & 0x7e000000) == 0x34000000
        {
            break;
        }
        if (w & 0xffc0001f) == (0xb9400000 | state_reg) && ((w >> 5) & 31) == worker_reg {
            return true;
        }
        addr -= 4;
    }
    false
}

fn locate_job_pool_wake(module: &mut Image) -> Result<(i64, Found), MatchError> {
    let mut wait_callers = module.callers(SYM_WAIT_EVENT);
    wait_callers.sort_by_key(|(s, _)| *s);
    let mut wait_hits = Vec::new();
    for (start, offs) in wait_callers {
        let end = module.functions[&start];
        if let Some(pending_off) = match_wait_wrapper(module, start, end, &offs) {
            wait_hits.push((start, pending_off));
        }
    }
    if wait_hits.len() != 1 {
        return Err(MatchError(format!(
            "job pool wait wrapper: {} matches (need exactly one)",
            wait_hits.len()
        )));
    }
    let (wait_fn, pending_off) = wait_hits[0];

    let mut unlock_plts = HashSet::new();
    let unlock_callers = module.callers(SYM_UNLOCK_MUTEX);
    for (s, offs) in unlock_callers {
        for off in offs {
            let addr = s + off;
            let w = rd_u32(module.image, addr);
            unlock_plts.insert(addr + signed(w & 0x3ffffff, 26) * 4);
        }
    }
    if unlock_plts.is_empty() {
        return Err(MatchError(
            "job pool wake-up: no UnlockMutex PLT target found".into(),
        ));
    }

    let mut event_offs = BTreeSet::new();
    for (fs, call_addr, is_bl) in direct_callers(module, wait_fn) {
        if !is_bl {
            continue;
        }
        if let Some(off) = event_off_before_wait(module, fs, call_addr, &unlock_plts) {
            event_offs.insert(off);
        }
    }
    if event_offs.len() != 1 {
        return Err(MatchError(format!(
            "job pool worker wait site: {} distinct event-wrapper offsets (need exactly one)",
            event_offs.len()
        )));
    }
    let event_off = *event_offs.iter().next().unwrap();

    let eight_byte_fns: Vec<i64> = module
        .function_list
        .iter()
        .filter(|&&(s, e)| e - s == 8)
        .map(|&(s, _)| s)
        .collect();
    let mut sig_candidates = Vec::new();
    for s in eight_byte_fns {
        let w0 = rd_u32(module.image, s);
        let w1 = rd_u32(module.image, s + 4);
        if w0 != LDR_X0_X0 {
            continue;
        }
        if let Some((false, tgt)) = branch_target(s + 4, w1)
            && module.plt_import(tgt).as_deref() == Some(SYM_SIGNAL_EVENT)
        {
            sig_candidates.push(s);
        }
    }

    let mut matched_sig = Vec::new();
    for &cand in &sig_candidates {
        if direct_callers(module, cand)
            .into_iter()
            .any(|(fs, call_addr, is_bl)| {
                is_pool_wake_call(module, fs, call_addr, is_bl, event_off, &unlock_plts)
            })
        {
            matched_sig.push(cand);
        }
    }
    if matched_sig.len() != 1 {
        return Err(MatchError(format!(
            "job pool signal wrapper: {} matches among {} SignalEvent wrappers (need exactly one)",
            matched_sig.len(),
            sig_candidates.len()
        )));
    }
    Ok((
        matched_sig[0],
        Found {
            values: vec![("pending_off", vec![pending_off])],
            others: vec![("wait wrapper", wait_fn)],
        },
    ))
}

/// The signal wrapper's first instruction (ldr x0, [x0]) becomes a trampoline that stores x0 (nonzero) to [x0, #pending_off], runs the original load, and returns to site + 4
/// (the build's own `b SignalEvent`)
fn job_pool_wake(ctx: &mut StubCtx) -> Res<()> {
    if ctx.other("wait wrapper").is_none() {
        return Ok(());
    }
    let site = ctx.base;
    let pending_off = ctx
        .found
        .as_ref()
        .and_then(|f| f.get("pending_off"))
        .and_then(|v| v.first().copied())
        .unwrap_or(8);
    ctx.site(site, "000040f9")?; // ldr x0, [x0]
    let start = ctx.here();
    ctx.emit(strx(0, 0, (pending_off / 8) as u32)); // str x0, [x0, #pending_off] (pending = nonzero: the woken worker signals once more)
    ctx.emit(ldrx(0, 0, 0)); // ldr x0, [x0] (original instruction)
    let w = b(ctx.here(), site + 4)?; // back to the build's own `b SignalEvent`
    ctx.emit(w);
    let w = b(site, start)?;
    ctx.put(
        site,
        &[w],
        "job pool wake: set pending = nonzero before SignalEvent",
    );
    Ok(())
}
