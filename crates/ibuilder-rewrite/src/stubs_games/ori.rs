//! Ori and the Will of the Wisps (01008DD013200000): `MATCH_STUBS` of `dm/games/01008DD013200000/patches.py`.

use crate::Res;
use crate::matching::{Image, MatchError};
use crate::stubs::{Found, RulePort, StubCtx};
use crate::stubs_games::{GamePort, word_hex};
use ibuilder_a64::asm::{self, b, bl, cbnzw};
use ibuilder_a64::bits::{rd32, sx};
use std::collections::HashSet;

pub static PORT: GamePort = GamePort {
    profile: "01008DD013200000",
    digest: "b1fddf1000194ba3",
    frame_step: &[],
    stubs: &[],
    match_frame_step: &[],
    match_stubs: &[(
        "main",
        &[RulePort {
            stub: ori_registry_lock,
            find: None,
            locate: Some(locate_registry_lock),
        }],
    )],
};

const WRAPPED_META: [(u32, &str); 10] = [
    (0, "insert a layout"),
    (0, "register a layout and its members (main thread)"),
    (0, "look up a member (main thread)"),
    (1, "apply a program's parameters (render thread, per draw)"),
    (0, "set a constant buffer (render thread)"),
    (0, "set several constant buffers (render thread)"),
    (0, "write a buffer's values (render thread)"),
    (0, "move a layout's bound slots (render thread)"),
    (0, "reset the layouts' slots"),
    (1, "copy the table into a graphics-job device"),
];

fn find_mutex_wrapper(module: &mut Image, sym: &str) -> Result<i64, MatchError> {
    let mut hits = Vec::new();
    let limit = module.text_end.min(module.image.len() as i64) - 8;
    let mut off = 0i64;
    while off < limit {
        let w0 = rd32(module.image, off as usize);
        let w1 = rd32(module.image, (off + 4) as usize);
        if w0 == 0x9100_2000 && (w1 & 0xfc00_0000) == 0x1400_0000 {
            let tgt = off + 4 + sx(w1 & 0x03ff_ffff, 26) * 4;
            if module.plt_import(tgt).as_deref() == Some(sym) {
                hits.push(off);
            }
        }
        off += 4;
    }
    if hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 {sym} wrapper, found {}",
            hits.len()
        )));
    }
    Ok(hits[0])
}

fn match_spec(idx: usize, ws: &[u32]) -> bool {
    match idx {
        0 => ws.len() >= 25 && ws[..10].contains(&0xb96f_8808) && ws[..25].contains(&0x5286_2b17),
        1 => {
            ws.len() >= 24
                && ws[..16].contains(&0x2a20_03e8)
                && ws[..18].contains(&0x7200_3d1f)
                && ws[..24].contains(&0x5286_0b08)
        }
        2 => {
            ws.len() >= 6
                && (ws[3] & 0xffff_ffe0) == 0xf958_2c00
                && (ws[5] & 0xffff_ffe0) == 0x5286_0b00
        }
        3 => {
            ws.len() >= 20
                && ws[..12].contains(&0xb940_0808)
                && ws[..12].contains(&0x3100_051f)
                && ws[..20].contains(&0x7840_46e8)
        }
        4 => {
            ws.len() >= 24
                && ws[..12].contains(&0x2a26_03e8)
                && ws[..20].contains(&0x7200_3d1f)
                && !ws[..12].contains(&0xb940_0808)
                && ws[..24].contains(&0x3940_0108)
        }
        5 => {
            ws.len() >= 20
                && ws[..16].contains(&0x5286_2b08)
                && ws[..16].contains(&0x5286_1609)
                && ws[..20].contains(&0x5286_1988)
        }
        6 => {
            ws.len() >= 20
                && ws[..16].contains(&0xf958_3409)
                && ws[..20].contains(&0xf958_400a)
                && ws[..16].contains(&0x5280_050b)
        }
        7 => {
            ws.len() >= 24
                && ws[..16].contains(&0x7200_3c76)
                && ws[..24].contains(&0x5ac0_12c8)
                && ws[..24].contains(&0x321b_03e9)
        }
        8 => ws.len() >= 6 && ws[0] == 0xf958_3808 && ws[1] == 0xf958_340a,
        9 => {
            ws.len() >= 24
                && ws[..10].contains(&0x5282_6008)
                && ws[..12].contains(&0x8b08_0000)
                && ws[..12].contains(&0x8b08_0021)
                && ws[..16].contains(&0x5284_5f08)
                && ws[..20].contains(&0x5284_6708)
                && ws[..24].contains(&0x5284_6f08)
        }
        _ => false,
    }
}

/// Locate Unity Mutex::Lock/Unlock wrappers, the registry mutex pointer load, and all 10 table API functions.
fn locate_registry_lock(module: &mut Image) -> Result<(i64, Found), MatchError> {
    let lock = find_mutex_wrapper(module, "_ZN2nn2os9LockMutexEPNS0_9MutexTypeE")?;
    let unlock = find_mutex_wrapper(module, "_ZN2nn2os11UnlockMutexEPNS0_9MutexTypeE")?;

    let img = module.image;
    let mut found_fns: [Vec<i64>; 10] = Default::default();
    let mut buf = [0u32; 25];
    for &(s, e) in &module.function_list {
        let count = ((e - s) / 4).min(25) as usize;
        for (k, slot) in buf.iter_mut().take(count).enumerate() {
            *slot = rd32(img, s as usize + k * 4);
        }
        let ws = &buf[..count];
        for (idx, hits) in found_fns.iter_mut().enumerate() {
            if match_spec(idx, ws) {
                hits.push(s);
            }
        }
    }

    let missing: Vec<&str> = (0..10)
        .filter(|&i| found_fns[i].len() != 1)
        .map(|i| WRAPPED_META[i].1)
        .collect();
    if !missing.is_empty() {
        let list: Vec<String> = missing
            .iter()
            .map(|s| crate::matching::py_repr(s))
            .collect();
        return Err(MatchError(format!(
            "failed unique match for table API functions: [{}]",
            list.join(", ")
        )));
    }
    let ordered: Vec<i64> = (0..10).map(|i| found_fns[i][0]).collect();
    let unique: HashSet<i64> = ordered.iter().copied().collect();
    if unique.len() != 10 {
        return Err(MatchError("matched table API functions overlap".into()));
    }

    let base = ordered[0]; // insert a layout: holds cbnz w8, _mutex
    let base_end = module.functions[&base];
    let mut mutex = None;
    let mut off = base;
    let scan_end = (base + 0x40).min(base_end - 4);
    while off < scan_end {
        let w = rd32(img, off as usize);
        if (w & 0xff00_001f) == 0x3500_0008 {
            let cand = off + sx((w >> 5) & 0x7ffff, 19) * 4;
            if cand >= 0 && (cand as usize) + 12 <= img.len() {
                let m0 = rd32(img, cand as usize);
                let m1 = rd32(img, cand as usize + 4);
                let m2 = rd32(img, cand as usize + 8);
                if (m0 & 0x9f00_001f) == 0x9000_0000
                    && (m1 & 0xffc0_03ff) == 0xf940_0000
                    && (m2 & 0xfc00_0000) == 0x9400_0000
                    && cand + 8 + sx(m2 & 0x03ff_ffff, 26) * 4 == lock
                {
                    mutex = Some(cand);
                    break;
                }
            }
        }
        off += 4;
    }
    let Some(mutex) = mutex else {
        return Err(MatchError(
            "failed to verify registry mutex lock site in insert function".into(),
        ));
    };

    let wrapped_deltas: Vec<i64> = ordered.iter().map(|&s| s - base).collect();
    let wrapped_firsts: Vec<i64> = ordered
        .iter()
        .map(|&s| rd32(img, s as usize) as i64)
        .collect();
    Ok((
        base,
        Found {
            values: vec![
                ("lock_delta", vec![lock - base]),
                ("unlock_delta", vec![unlock - base]),
                ("mutex_delta", vec![mutex - base]),
                ("wrapped_deltas", wrapped_deltas),
                ("wrapped_firsts", wrapped_firsts),
            ],
            others: Vec::new(),
        },
    ))
}

/// Ori and the Will of the Wisps (01008DD013200000): Unity's constant-buffer table functions run
/// under the registry mutex when they work on the shared device
pub fn ori_registry_lock(ctx: &mut StubCtx) -> Res<()> {
    let lock = ctx.base + ctx.found_get("lock_delta")?[0];
    let unlock = ctx.base + ctx.found_get("unlock_delta")?[0];
    let mutex_delta = ctx.found_get("mutex_delta")?[0];
    let wrapped_deltas = ctx.found_get("wrapped_deltas")?.to_vec();
    let wrapped_firsts = ctx.found_get("wrapped_firsts")?.to_vec();
    let slot = ctx.address(ctx.base + mutex_delta, None)?;
    fn mutex_call(ctx: &mut StubCtx, slot: i64, f: i64) -> Res<()> {
        let w = asm::adrp(0, ctx.here(), slot)?;
        ctx.emit(w);
        ctx.emit(asm::ldrx(0, 0, ((slot & 0xfff) / 8) as u32));
        let w = bl(ctx.here(), f)?;
        ctx.emit(w);
        Ok(())
    }
    for (idx, &(dev, what)) in WRAPPED_META.iter().enumerate() {
        let f = ctx.base + wrapped_deltas[idx];
        let first_word = wrapped_firsts[idx] as u32;
        ctx.site(f, &word_hex(first_word))?;
        let start = ctx.here();
        let orig = start + 4 * 23; // the original first instruction, after the 23 words below
        ctx.emit(0xb96f8810 | dev << 5); // ldr w16, [x<dev>, #0x2f88]   device thread index (x16 is dead at a call)
        let w = cbnzw(16, ctx.here(), orig)?; // a job device: as before
        ctx.emit(w);
        ctx.emit(asm::stp_pre(29, 30, 31, -0x60));
        ctx.emit(0x910003fd); // stp x29, x30, [sp, #-0x60]!; mov x29, sp
        for i in 0..4 {
            ctx.emit(asm::stp(2 * i, 2 * i + 1, 31, 0x10 + 0x10 * i as i64)); // the arguments x0..x7
        }
        mutex_call(ctx, slot, lock)?;
        for i in 0..4 {
            ctx.emit(asm::ldp(2 * i, 2 * i + 1, 31, 0x10 + 0x10 * i as i64));
        }
        let w = bl(ctx.here(), orig)?;
        ctx.emit(w);
        ctx.emit(asm::strx(0, 31, 2)); // str x0, [sp, #0x10]   the result (the insert's entry)
        mutex_call(ctx, slot, unlock)?;
        ctx.emit(asm::ldrx(0, 31, 2));
        ctx.emit(asm::ldp_post(29, 30, 31, 0x60));
        ctx.emit(0xd65f03c0); // ret
        if ctx.here() != orig {
            return Err(crate::Fail::new("assert here() == orig"));
        }
        ctx.emit(first_word);
        let w = b(ctx.here(), f + 4)?;
        ctx.emit(w);
        let w = b(f, start)?;
        ctx.put(
            f,
            &[w],
            &format!("Unity's constant-buffer table: {what} on the shared device under the registry mutex"),
        );
    }
    Ok(())
}
