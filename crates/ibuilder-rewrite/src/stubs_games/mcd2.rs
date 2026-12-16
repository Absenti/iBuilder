//! Minecraft Dungeons II (0100A7C01B792000): `MATCH_STUBS` of `dm/games/0100A7C01B792000/patches.py` (two image-anchored `locate` rules).

use crate::matching::{Image, MatchError};
use crate::stubs::{Found, RulePort, StubCtx};
use crate::stubs_games::{GamePort, word_hex};
use crate::{Fail, Res};
use ibuilder_a64::asm::{b, beq, cbnzw, ldrx};
use ibuilder_a64::cs;
use std::collections::{BTreeMap, BTreeSet};

pub static PORT: GamePort = GamePort {
    profile: "0100A7C01B792000",
    digest: "3b9975c31285723d",
    frame_step: &[],
    stubs: &[],
    match_frame_step: &[],
    match_stubs: &[(
        "main",
        &[
            RulePort {
                stub: stub_verify_offline_skins,
                find: None,
                locate: Some(locate_verify_offline_skins),
            },
            RulePort {
                stub: stub_lobby_disconnect_null_guard,
                find: None,
                locate: Some(locate_lobby_disconnect_null_guard),
            },
        ],
    )],
};

fn cbnzx(t: u32, frm: i64, to: i64) -> Res<u32> {
    let off = to - frm;
    if !(-(1 << 20)..(1 << 20)).contains(&off) || off % 4 != 0 {
        return Err(Fail::new("AssertionError"));
    }
    Ok(0xb5000000 | ((((off >> 2) & 0x7ffff) as u32) << 5) | t)
}

fn ldrw(t: u32, n: u32, off: i64) -> Res<u32> {
    if !(0..0x4000).contains(&off) || off % 4 != 0 {
        return Err(Fail::new("AssertionError"));
    }
    Ok(0xb9400000 | (((off / 4) as u32) << 10) | (n << 5) | t)
}

fn cmpw(n: u32, m: u32) -> u32 {
    0x6b00001f | (m << 16) | (n << 5)
}

fn signed(v: u32, bits: u32) -> i64 {
    let v = v as i64;
    if v & (1 << (bits - 1)) != 0 {
        v - (1 << bits)
    } else {
        v
    }
}

fn rd_u32(img: &[u8], off: i64) -> Option<u32> {
    let o = usize::try_from(off).ok()?;
    let b = img.get(o..o.checked_add(4)?)?;
    Some(u32::from_le_bytes(b.try_into().unwrap()))
}

fn rd_u64(img: &[u8], off: i64) -> Option<u64> {
    let o = usize::try_from(off).ok()?;
    let b = img.get(o..o.checked_add(8)?)?;
    Some(u64::from_le_bytes(b.try_into().unwrap()))
}

fn adrp_target(w: u32, pc: i64) -> Option<i64> {
    if w & 0x9f000000 != 0x90000000 {
        return None;
    }
    let imm = (((w >> 5) & 0x7ffff) << 2) | ((w >> 29) & 3);
    Some((pc & !0xfff) + (signed(imm, 21) << 12))
}

fn adr_target(w: u32, pc: i64) -> Option<i64> {
    if w & 0x9f000000 != 0x10000000 {
        return None;
    }
    let imm = (((w >> 5) & 0x7ffff) << 2) | ((w >> 29) & 3);
    Some(pc + signed(imm, 21))
}

fn add_imm(w: u32) -> Option<(u32, u32, i64)> {
    if w & 0xff800000 != 0x91000000 {
        return None;
    }
    let sh = 12 * ((w >> 22) & 1);
    Some((w & 31, (w >> 5) & 31, (((w >> 10) & 0xfff) as i64) << sh))
}

fn bl_target(w: u32, pc: i64) -> Option<i64> {
    if w & 0xfc000000 != 0x94000000 {
        return None;
    }
    Some(pc + signed(w & 0x3ffffff, 26) * 4)
}

fn cbz_w(w: u32, pc: i64) -> Option<(u32, i64)> {
    if w & 0xff000000 != 0x34000000 {
        return None;
    }
    Some((w & 31, pc + signed((w >> 5) & 0x7ffff, 19) * 4))
}

fn cbz_x(w: u32, pc: i64) -> Option<(u32, i64)> {
    if w & 0xff000000 != 0xb4000000 {
        return None;
    }
    Some((w & 31, pc + signed((w >> 5) & 0x7ffff, 19) * 4))
}

fn mov_x(w: u32) -> Option<(u32, u32)> {
    if w & 0xffe0ffe0 != 0xaa0003e0 {
        return None;
    }
    Some((w & 31, (w >> 16) & 31))
}

fn ldr_w_uoff(w: u32) -> Option<(u32, u32, i64)> {
    if w & 0xffc00000 != 0xb9400000 {
        return None;
    }
    Some((w & 31, (w >> 5) & 31, (((w >> 10) & 0xfff) as i64) * 4))
}

fn cmp_w_reg(w: u32) -> Option<(u32, u32)> {
    if w & 0xffe0fc1f != 0x6b00001f {
        return None;
    }
    Some(((w >> 5) & 31, (w >> 16) & 31))
}

fn utf16le_nul(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity((s.len() + 1) * 2);
    for u in s.encode_utf16() {
        out.extend_from_slice(&u.to_le_bytes());
    }
    out.extend_from_slice(&[0, 0]);
    out
}

fn find_bytes(buf: &[u8], start: usize, needle: &[u8]) -> Option<usize> {
    if start >= buf.len() || needle.is_empty() {
        return None;
    }
    buf[start..]
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|i| start + i)
}

fn find_unique_bytes(
    buf: &[u8],
    start: i64,
    needle: &[u8],
    label: &str,
) -> Result<i64, MatchError> {
    let start = start.max(0) as usize;
    let Some(pos) = find_bytes(buf, start, needle) else {
        return Err(MatchError(format!("{label} not found")));
    };
    if find_bytes(buf, pos + 1, needle).is_some() {
        return Err(MatchError(format!("{label} is not unique")));
    }
    Ok(pos as i64)
}

fn find_unique_u64(buf: &[u8], start: i64, value: u64, label: &str) -> Result<i64, MatchError> {
    let packed = value.to_le_bytes();
    let mut hits = Vec::new();
    let mut pos = start.max(0) as usize;
    while let Some(idx) = find_bytes(buf, pos, &packed) {
        if idx % 8 == 0 {
            hits.push(idx as i64);
        }
        pos = idx + 1;
    }
    if hits.len() != 1 {
        return Err(MatchError(format!(
            "{label}: found {} pointers (need 1)",
            hits.len()
        )));
    }
    Ok(hits[0])
}

fn scan_func_end(img: &[u8], text_end: i64, start: i64, max_insns: i64) -> Result<i64, MatchError> {
    let end = text_end.min(start + max_insns * 4);
    let mut rets = Vec::new();
    let mut pc = start;
    while pc < end {
        let Some(w) = rd_u32(img, pc) else {
            break;
        };
        if w == 0xd65f03c0 {
            let nxt = pc + 4;
            rets.push(nxt);
            if nxt >= end {
                return Ok(nxt);
            }
            let nw = rd_u32(img, nxt).unwrap_or(0);
            if nw == 0 || (nw & 0xffff0000) == 0xd4200000 {
                return Ok(nxt);
            }
            let mut has_fwd = false;
            let mut bpc = start;
            while bpc < pc {
                let bw = rd_u32(img, bpc).unwrap_or(0);
                let t = if (bw & 0xfc000000) == 0x14000000 {
                    Some(bpc + signed(bw & 0x3ffffff, 26) * 4)
                } else if (bw & 0xff000010) == 0x54000000 || (bw & 0x7e000000) == 0x34000000 {
                    Some(bpc + signed((bw >> 5) & 0x7ffff, 19) * 4)
                } else if (bw & 0x7e000000) == 0x36000000 {
                    Some(bpc + signed((bw >> 5) & 0x3fff, 14) * 4)
                } else {
                    None
                };
                if let Some(t) = t
                    && nxt <= t
                    && t < end
                {
                    has_fwd = true;
                    break;
                }
                bpc += 4;
            }
            if !has_fwd {
                return Ok(nxt);
            }
        }
        pc += 4;
    }
    rets.last()
        .copied()
        .ok_or_else(|| MatchError(format!("no ret found for function at {start:#x}")))
}

fn refs_addr(
    img: &[u8],
    text_end: i64,
    fn_start: i64,
    target_addr: i64,
    depth: u32,
    max_insns: i64,
) -> bool {
    if !(0 <= fn_start && fn_start < text_end && fn_start % 4 == 0) {
        return false;
    }
    let end = scan_func_end(img, text_end, fn_start, max_insns)
        .unwrap_or_else(|_| text_end.min(fn_start + max_insns * 4));
    let mut pages: BTreeMap<u32, i64> = BTreeMap::new();
    let mut callees: Vec<i64> = Vec::new();
    let mut pc = fn_start;
    while pc < end {
        let Some(w) = rd_u32(img, pc) else {
            break;
        };
        if let Some(t) = adrp_target(w, pc) {
            pages.insert(w & 31, t);
        } else if let Some(t) = adr_target(w, pc) {
            if t == target_addr {
                return true;
            }
            pages.remove(&(w & 31));
        } else if let Some((d, n, imm)) = add_imm(w) {
            if let Some(&p) = pages.get(&n)
                && p + imm == target_addr
            {
                return true;
            }
            if d != n {
                pages.remove(&d);
            }
        } else if let Some(t) = bl_target(w, pc) {
            if 0 <= t && t < text_end && !callees.contains(&t) {
                callees.push(t);
            }
            pages.clear();
        } else if w == 0xd65f03c0 {
            pages.clear();
        }
        pc += 4;
    }
    if depth > 0 {
        for c in callees {
            if refs_addr(img, text_end, c, target_addr, depth - 1, max_insns) {
                return true;
            }
        }
    }
    false
}

fn has_entitlement_offsets(img: &[u8], text_end: i64, fn_start: i64) -> Option<(i64, i64)> {
    let end = scan_func_end(img, text_end, fn_start, 160).ok()?;
    let mut this_reg = None;
    let mut pc = fn_start;
    while pc < end.min(fn_start + 12 * 4) {
        if let Some((d, m)) = rd_u32(img, pc).and_then(mov_x)
            && m == 0
            && (19..=28).contains(&d)
        {
            this_reg = Some(d);
            break;
        }
        pc += 4;
    }
    let this_reg = this_reg?;
    let mut pairs: BTreeSet<(i64, i64)> = BTreeSet::new();
    let mut pc = fn_start;
    while pc < end - 8 {
        let l1 = rd_u32(img, pc).and_then(ldr_w_uoff);
        let l2 = rd_u32(img, pc + 4).and_then(ldr_w_uoff);
        let cmp = rd_u32(img, pc + 8).and_then(cmp_w_reg);
        if let (Some(l1), Some(l2), Some(cmp)) = (l1, l2, cmp)
            && l1.1 == this_reg
            && l2.1 == this_reg
            && cmp == (l1.0, l2.0)
            && l1.2 < l2.2
            && l2.2 < 0x4000
        {
            pairs.insert((l1.2, l2.2));
        }
        pc += 4;
    }
    (pairs.len() == 1).then(|| *pairs.iter().next().unwrap())
}

fn flags_dead_at(img: &[u8], start: i64, end: i64) -> bool {
    let mut pc = start;
    let lim = end.min(start + 16 * 4);
    while pc < lim {
        let Some(w) = rd_u32(img, pc) else {
            return false;
        };
        if bl_target(w, pc).is_some() || w == 0xd65f03c0 {
            return true;
        }
        let ins = cs::disasm(&w.to_le_bytes(), pc);
        if ins.len() != 1 {
            return false;
        }
        let mn = ins[0].mn();
        if mn.starts_with("b.")
            || matches!(
                mn,
                "csel"
                    | "cset"
                    | "csinc"
                    | "csinv"
                    | "csneg"
                    | "ccmp"
                    | "ccmn"
                    | "adc"
                    | "sbc"
                    | "adcs"
                    | "sbcs"
            )
        {
            return false;
        }
        if matches!(mn, "cmp" | "cmn" | "tst") || mn.ends_with('s') {
            return true;
        }
        pc += 4;
    }
    false
}

fn lr_dead_from(img: &[u8], start: i64, end: i64) -> bool {
    let mut pc = start;
    while pc < end {
        let Some(w) = rd_u32(img, pc) else {
            return false;
        };
        if bl_target(w, pc).is_some() {
            return true;
        }
        let ins = cs::disasm(&w.to_le_bytes(), pc);
        if ins.len() != 1 {
            return false;
        }
        let Some((read, written)) = &ins[0].regs else {
            return false;
        };
        if read.iter().any(|&r| cs::reg_name(r) == "x30") {
            return false;
        }
        if written.iter().any(|&r| cs::reg_name(r) == "x30") {
            return true;
        }
        pc += 4;
    }
    false
}

#[allow(clippy::bad_bit_mask)] // mirrors upstream 0100A7C01B792000/patches.py:270 verbatim
fn locate_verify_offline_skins(module: &mut Image) -> Result<(i64, Found), MatchError> {
    let img = module.image;
    let text_end = module.text_end;
    let class_str = find_unique_bytes(
        img,
        text_end,
        &utf16le_nul("UVerifyOfflineLoadoutsAreEntitledState"),
        "UVerifyOfflineLoadoutsAreEntitledState string",
    )?;
    let reg_ptr = find_unique_u64(
        img,
        text_end,
        class_str as u64,
        "UVerifyOfflineLoadoutsAreEntitledState registration",
    )?;
    let static_class = rd_u64(img, reg_ptr - 8)
        .ok_or_else(|| MatchError("cannot read GetPrivateStaticClass address".into()))?
        as i64;
    if !(0 <= static_class && static_class < text_end && static_class % 4 == 0) {
        return Err(MatchError(format!(
            "invalid GetPrivateStaticClass address {static_class:#x}"
        )));
    }

    let sc_end = scan_func_end(img, text_end, static_class, 64)?;
    let mut vals: BTreeMap<u32, i64> = BTreeMap::new();
    let mut ctor_va: Option<i64> = None;
    let mut saw_name = false;
    let mut pc = static_class;
    while pc < sc_end {
        let w = rd_u32(img, pc).unwrap_or(0);
        if let Some(t) = adrp_target(w, pc) {
            vals.insert(w & 31, t);
        } else if let Some(t) = adr_target(w, pc) {
            vals.insert(w & 31, t);
        } else if let Some((d, n, imm)) = add_imm(w) {
            if let Some(&v) = vals.get(&n) {
                vals.insert(d, v + imm);
            } else {
                vals.remove(&d);
            }
        } else if (w & 0xffc003e0) == 0xa90003e0 && ((w >> 15) & 0x7f) == 0 {
            let rt2 = (w >> 10) & 31;
            if let Some(&v) = vals.get(&rt2) {
                ctor_va = Some(v);
            }
        } else if (w & 0xffc003e0) == 0xf90007e0 {
            let rt = w & 31;
            if let Some(&v) = vals.get(&rt) {
                ctor_va = Some(v);
            }
        } else if bl_target(w, pc).is_some() && vals.get(&1) == Some(&(class_str + 2)) {
            saw_name = true;
        }
        pc += 4;
    }
    let Some(ctor_va) = ctor_va.filter(|&v| saw_name && 0 <= v && v < text_end && v % 4 == 0)
    else {
        return Err(MatchError(
            "could not locate UVerifyOfflineLoadoutsAreEntitledState InternalConstructor".into(),
        ));
    };

    let ctor_end = scan_func_end(img, text_end, ctor_va, 32)?;
    vals.clear();
    let mut saw_bl = false;
    let mut vtable_va: Option<i64> = None;
    let mut pc = ctor_va;
    while pc < ctor_end {
        let w = rd_u32(img, pc).unwrap_or(0);
        if bl_target(w, pc).is_some() {
            saw_bl = true;
            vals.clear();
        } else if let Some(t) = adrp_target(w, pc) {
            vals.insert(w & 31, t);
        } else if let Some((d, n, imm)) = add_imm(w) {
            if let Some(&v) = vals.get(&n) {
                vals.insert(d, v + imm);
            }
        } else if saw_bl && (w & 0xffc00000) == 0xf9000000 && ((w >> 10) & 0xfff) == 0 {
            let rt = w & 31;
            if let Some(&v) = vals.get(&rt)
                && text_end <= v
                && v < img.len() as i64 - 0x40
                && v % 8 == 0
            {
                vtable_va = Some(v);
            }
        }
        pc += 4;
    }
    let Some(vtable_va) = vtable_va else {
        return Err(MatchError(
            "could not locate UVerifyOfflineLoadoutsAreEntitledState vtable".into(),
        ));
    };

    let valorie_str = find_unique_bytes(
        img,
        text_end,
        b"SW.Skin.Valorie\0",
        "SW.Skin.Valorie string",
    )?;
    let ent_sub_str = find_unique_bytes(
        img,
        text_end,
        &utf16le_nul("DynamicEntitlementsHandlerSubsystem"),
        "DynamicEntitlementsHandlerSubsystem string",
    )?;

    let mut matches: Vec<(i64, Found)> = Vec::new();
    let mut seen: BTreeSet<i64> = BTreeSet::new();
    for slot_idx in 0..160i64 {
        let entry_off = vtable_va + slot_idx * 8;
        let Some(fn_u64) = rd_u64(img, entry_off) else {
            break;
        };
        if fn_u64 == 0 {
            break;
        }
        let fn_start = fn_u64 as i64;
        if seen.contains(&fn_start) || !(0 <= fn_start && fn_start < text_end && fn_start % 4 == 0)
        {
            continue;
        }
        seen.insert(fn_start);
        let Ok(fn_end) = scan_func_end(img, text_end, fn_start, 256) else {
            continue;
        };

        let mut saw_ent_sub = false;
        let mut default_skin_pc = None;
        let mut pc = fn_start;
        while pc < fn_end {
            if let Some(t) = rd_u32(img, pc).and_then(|w| bl_target(w, pc)) {
                if !saw_ent_sub && refs_addr(img, text_end, t, ent_sub_str, 0, 96) {
                    saw_ent_sub = true;
                }
                if default_skin_pc.is_none() && refs_addr(img, text_end, t, valorie_str, 1, 96) {
                    default_skin_pc = Some(pc);
                }
            }
            pc += 4;
        }
        let (true, Some(default_skin_pc)) = (saw_ent_sub, default_skin_pc) else {
            continue;
        };

        let mut found_site = None;
        let mut pc = default_skin_pc + 4;
        while pc < fn_end.min(default_skin_pc + 8 * 4) {
            if let Some((cnt_reg, exit_at)) = rd_u32(img, pc).and_then(|w| cbz_w(w, pc))
                && pc < exit_at
                && exit_at < fn_end
            {
                found_site = Some((pc, exit_at, cnt_reg));
                break;
            }
            pc += 4;
        }
        let Some((site, exit_at, cnt_reg)) = found_site else {
            continue;
        };

        let mut found_ent = None;
        let mut pc = site + 4;
        while pc < exit_at {
            if let Some(t) = rd_u32(img, pc).and_then(|w| bl_target(w, pc))
                && let Some((off_num, off_free)) = has_entitlement_offsets(img, text_end, t)
            {
                let mut sub_reg = None;
                let mut back = pc - 4;
                while back > site.max(pc - 5 * 4) {
                    if let Some((d, m)) = rd_u32(img, back).and_then(mov_x)
                        && d == 0
                        && (19..=28).contains(&m)
                    {
                        sub_reg = Some(m);
                        break;
                    }
                    back -= 4;
                }
                if let Some(sub_reg) = sub_reg {
                    found_ent = Some((pc, sub_reg, off_num, off_free));
                    break;
                }
            }
            pc += 4;
        }
        let Some((ent_call_pc, sub_reg, off_num, off_free)) = found_ent else {
            continue;
        };

        let code = &img[fn_start as usize..fn_end as usize];
        let ins = cs::disasm(code, fn_start);
        if ins.len() * 4 != code.len() {
            continue;
        }
        let sub_x = format!("x{sub_reg}");
        let sub_w = format!("w{sub_reg}");
        let mut bad = false;
        for op in &ins {
            let Some((read, written)) = &op.regs else {
                bad = true;
                break;
            };
            if read
                .iter()
                .chain(written.iter())
                .any(|&r| matches!(cs::reg_name(r), "x16" | "w16" | "x17" | "w17"))
            {
                bad = true;
                break;
            }
            if site < op.address
                && op.address < ent_call_pc
                && written
                    .iter()
                    .any(|&r| cs::reg_name(r) == sub_x || cs::reg_name(r) == sub_w)
            {
                bad = true;
                break;
            }
        }
        if bad {
            continue;
        }
        if !(flags_dead_at(img, site + 4, fn_end) && flags_dead_at(img, exit_at, fn_end)) {
            continue;
        }
        let orig_word = rd_u32(img, site).unwrap();
        matches.push((
            fn_start,
            Found {
                values: vec![
                    ("site", vec![site - fn_start]),
                    ("exit", vec![exit_at - fn_start]),
                    ("orig", vec![orig_word as i64]),
                    ("cnt_reg", vec![cnt_reg as i64]),
                    ("sub_reg", vec![sub_reg as i64]),
                    ("off_num", vec![off_num]),
                    ("off_free", vec![off_free]),
                ],
                others: Vec::new(),
            },
        ));
    }

    if matches.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 UVerifyOfflineLoadoutsAreEntitledState::OnEnter match, found {}",
            matches.len()
        )));
    }
    Ok(matches.remove(0))
}

fn stub_verify_offline_skins(ctx: &mut StubCtx) -> Res<()> {
    let site = ctx.base + ctx.found_get("site")?[0];
    let exit_at = ctx.base + ctx.found_get("exit")?[0];
    let orig_word = ctx.found_get("orig")?[0] as u32;
    let cnt = ctx.found_get("cnt_reg")?[0] as u32;
    let sub = ctx.found_get("sub_reg")?[0] as u32;
    let off_num = ctx.found_get("off_num")?[0];
    let off_free = ctx.found_get("off_free")?[0];
    ctx.site(site, &word_hex(orig_word))?;
    let stub = ctx.here();
    let w = cbnzw(cnt, ctx.here(), ctx.here() + 8)?;
    ctx.emit(w);
    let w = b(ctx.here(), exit_at)?;
    ctx.emit(w);
    let w = cbnzx(sub, ctx.here(), ctx.here() + 8)?;
    ctx.emit(w);
    let w = b(ctx.here(), exit_at)?;
    ctx.emit(w);
    let w = ldrw(16, sub, off_num)?;
    ctx.emit(w);
    let w = ldrw(17, sub, off_free)?;
    ctx.emit(w);
    ctx.emit(cmpw(16, 17));
    let w = beq(ctx.here(), ctx.here() + 8)? | 1;
    ctx.emit(w);
    let w = b(ctx.here(), exit_at)?;
    ctx.emit(w);
    let w = b(ctx.here(), site + 4)?;
    ctx.emit(w);
    let w = b(site, stub)?;
    ctx.put(
        site,
        &[w],
        "offline skins: skip Valorie reset when dynamic entitlements set is empty",
    );
    Ok(())
}

fn locate_lobby_disconnect_null_guard(module: &mut Image) -> Result<(i64, Found), MatchError> {
    let img = module.image;
    let text_end = module.text_end;
    let class_str = find_unique_bytes(
        img,
        text_end,
        &utf16le_nul("URecentlyLeftUserSubsystem"),
        "URecentlyLeftUserSubsystem string",
    )?;
    let reg_ptr = find_unique_u64(
        img,
        text_end,
        class_str as u64,
        "URecentlyLeftUserSubsystem registration",
    )?;
    let static_class = rd_u64(img, reg_ptr - 8).ok_or_else(|| {
        MatchError("cannot read URecentlyLeftUserSubsystem GetPrivateStaticClass".into())
    })? as i64;
    if !(0 <= static_class && static_class < text_end && static_class % 4 == 0) {
        return Err(MatchError(format!(
            "invalid URecentlyLeftUserSubsystem GetPrivateStaticClass address {static_class:#x}"
        )));
    }

    let sc_end = scan_func_end(img, text_end, static_class, 96)?;
    let mut vals: BTreeMap<u32, i64> = BTreeMap::new();
    let mut reg_natives: Option<i64> = None;
    let mut pc = static_class;
    while pc < sc_end {
        let w = rd_u32(img, pc).unwrap_or(0);
        if let Some(t) = adrp_target(w, pc) {
            vals.insert(w & 31, t);
        } else if let Some(t) = adr_target(w, pc) {
            vals.insert(w & 31, t);
        } else if let Some((d, n, imm)) = add_imm(w) {
            if let Some(&v) = vals.get(&n) {
                vals.insert(d, v + imm);
            } else {
                vals.remove(&d);
            }
        } else if let Some((d, m)) = mov_x(w) {
            if let Some(&v) = vals.get(&m) {
                vals.insert(d, v);
            } else {
                vals.remove(&d);
            }
        } else if bl_target(w, pc).is_some() {
            if vals.get(&1) == Some(&(class_str + 2))
                && let Some(&v) = vals.get(&3)
            {
                reg_natives = Some(v);
                break;
            }
            for r in 0..19 {
                vals.remove(&r);
            }
        }
        pc += 4;
    }
    let Some(reg_natives) = reg_natives.filter(|&v| 0 <= v && v < text_end && v % 4 == 0) else {
        return Err(MatchError(
            "could not locate URecentlyLeftUserSubsystem native registration".into(),
        ));
    };

    let handler_str = find_unique_bytes(
        img,
        text_end,
        b"HandleControllerConnectionChange\0",
        "HandleControllerConnectionChange string",
    )?;
    let rn_end = scan_func_end(img, text_end, reg_natives, 160)?;
    vals.clear();
    let mut stores: BTreeMap<(u32, i64), i64> = BTreeMap::new();
    let mut pc = reg_natives;
    while pc < rn_end {
        let w = rd_u32(img, pc).unwrap_or(0);
        if let Some(t) = adrp_target(w, pc) {
            vals.insert(w & 31, t);
        } else if let Some(t) = adr_target(w, pc) {
            vals.insert(w & 31, t);
        } else if let Some((d, n, imm)) = add_imm(w) {
            if let Some(&v) = vals.get(&n) {
                vals.insert(d, v + imm);
            } else {
                vals.remove(&d);
            }
        } else if let Some((d, m)) = mov_x(w) {
            if let Some(&v) = vals.get(&m) {
                vals.insert(d, v);
            } else {
                vals.remove(&d);
            }
        } else if (w & 0xffc00000) == 0xa9000000 {
            let (rt, rn, rt2) = (w & 31, (w >> 5) & 31, (w >> 10) & 31);
            let off = signed((w >> 15) & 0x7f, 7) * 8;
            if let Some(&v) = vals.get(&rt) {
                stores.insert((rn, off), v);
            }
            if let Some(&v) = vals.get(&rt2) {
                stores.insert((rn, off + 8), v);
            }
        } else if (w & 0xffc00000) == 0xf9000000 {
            let (rt, rn) = (w & 31, (w >> 5) & 31);
            let off = (((w >> 10) & 0xfff) as i64) * 8;
            if let Some(&v) = vals.get(&rt) {
                stores.insert((rn, off), v);
            }
        } else if bl_target(w, pc).is_some() {
            for r in 0..19 {
                vals.remove(&r);
            }
        }
        pc += 4;
    }

    let name_slots: Vec<(u32, i64)> = stores
        .iter()
        .filter(|&(_, &v)| v == handler_str)
        .map(|(&k, _)| k)
        .collect();
    if name_slots.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 HandleControllerConnectionChange registration slot, found {}",
            name_slots.len()
        )));
    }
    let (rn, off) = name_slots[0];
    let exec_fn = stores.get(&(rn, off + 8)).copied();
    let direct_fn = stores.get(&(rn, off + 0x10)).copied();
    let (Some(exec_fn), Some(direct_fn)) = (exec_fn, direct_fn) else {
        return Err(MatchError(
            "could not recover HandleControllerConnectionChange exec/direct pointers".into(),
        ));
    };
    if !(0 <= exec_fn
        && exec_fn < text_end
        && 0 <= direct_fn
        && direct_fn < text_end
        && exec_fn % 4 == 0
        && direct_fn % 4 == 0)
    {
        return Err(MatchError(
            "could not recover HandleControllerConnectionChange exec/direct pointers".into(),
        ));
    }
    let exec_end = scan_func_end(img, text_end, exec_fn, 128)?;
    let mut calls_direct = false;
    let mut pc = exec_fn;
    while pc < exec_end {
        if rd_u32(img, pc).and_then(|w| bl_target(w, pc)) == Some(direct_fn) {
            calls_direct = true;
            break;
        }
        pc += 4;
    }
    if !calls_direct {
        return Err(MatchError(format!(
            "HandleControllerConnectionChange exec thunk {exec_fn:#x} does not call {direct_fn:#x}"
        )));
    }

    let hud_iface_str = find_unique_bytes(
        img,
        text_end,
        &utf16le_nul("SpicewoodMainMenuHUDInterface"),
        "SpicewoodMainMenuHUDInterface string",
    )?;
    let disc_msg_str = find_unique_bytes(
        img,
        text_end,
        &utf16le_nul("SecondaryPlayerInputDisconnectedMessage"),
        "SecondaryPlayerInputDisconnectedMessage string",
    )?;

    let direct_end = scan_func_end(img, text_end, direct_fn, 256)?;
    let mut helpers = Vec::new();
    let mut seen: BTreeSet<i64> = BTreeSet::new();
    let mut pc = direct_fn;
    while pc < direct_end {
        if let Some(callee) = rd_u32(img, pc).and_then(|w| bl_target(w, pc))
            && !seen.contains(&callee)
            && 0 <= callee
            && callee < text_end
        {
            seen.insert(callee);
            if let Ok(c_end) = scan_func_end(img, text_end, callee, 256) {
                let (mut saw_hud, mut saw_msg) = (false, false);
                let mut cpc = callee;
                while cpc < c_end {
                    if let Some(t) = rd_u32(img, cpc).and_then(|w| bl_target(w, cpc)) {
                        if !saw_hud && refs_addr(img, text_end, t, hud_iface_str, 0, 96) {
                            saw_hud = true;
                        }
                        if !saw_msg && refs_addr(img, text_end, t, disc_msg_str, 0, 96) {
                            saw_msg = true;
                        }
                    }
                    cpc += 4;
                }
                if saw_hud && saw_msg {
                    helpers.push((callee, c_end));
                }
            }
        }
        pc += 4;
    }
    if helpers.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 secondary-player disconnect helper, found {}",
            helpers.len()
        )));
    }
    let (fn_start, fn_end) = helpers[0];

    let mut matches: Vec<(i64, Found)> = Vec::new();
    let mut pc = fn_start + 4;
    while pc < fn_end - 4 {
        let prev_bl = rd_u32(img, pc - 4).and_then(|w| bl_target(w, pc - 4));
        let getter = rd_u32(img, pc).and_then(|w| bl_target(w, pc));
        let cbz = rd_u32(img, pc + 4).and_then(|w| cbz_x(w, pc + 4));
        if let (Some(prev_bl), Some(getter), Some((cbz_r, fallback))) = (prev_bl, getter, cbz)
            && 0 <= prev_bl
            && prev_bl < text_end
            && 0 <= getter
            && getter <= text_end - 8
            && cbz_r == 0
            && pc + 4 < fallback
            && fallback < fn_end
        {
            let gw0 = rd_u32(img, getter).unwrap_or(0);
            let gw1 = rd_u32(img, getter + 4).unwrap_or(0);
            if (gw0 & 0xffc003ff) == 0xf9400000 && gw1 == 0xd65f03c0 {
                let hud_off = (((gw0 >> 10) & 0xfff) as i64) * 8;
                let mut refs_hud = false;
                let mut bpc = pc + 8;
                while bpc < fallback {
                    if let Some(t) = rd_u32(img, bpc).and_then(|w| bl_target(w, bpc))
                        && refs_addr(img, text_end, t, hud_iface_str, 0, 96)
                    {
                        refs_hud = true;
                        break;
                    }
                    bpc += 4;
                }
                if refs_hud
                    && lr_dead_from(img, pc + 4, fn_end)
                    && lr_dead_from(img, fallback, fn_end)
                {
                    let orig_word = rd_u32(img, pc).unwrap();
                    matches.push((
                        fn_start,
                        Found {
                            values: vec![
                                ("site", vec![pc - fn_start]),
                                ("fallback", vec![fallback - fn_start]),
                                ("orig", vec![orig_word as i64]),
                                ("hud_off", vec![hud_off]),
                            ],
                            others: Vec::new(),
                        },
                    ));
                }
            }
        }
        pc += 4;
    }
    if matches.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 unchecked GetHUD site in {fn_start:#x}, found {}",
            matches.len()
        )));
    }
    Ok(matches.remove(0))
}

fn stub_lobby_disconnect_null_guard(ctx: &mut StubCtx) -> Res<()> {
    let site = ctx.base + ctx.found_get("site")?[0];
    let fallback = ctx.base + ctx.found_get("fallback")?[0];
    let orig_word = ctx.found_get("orig")?[0] as u32;
    let hud_off = ctx.found_get("hud_off")?[0];
    if !(0..0x8000).contains(&hud_off) || hud_off % 8 != 0 {
        return Err(Fail::new("AssertionError"));
    }
    ctx.site(site, &word_hex(orig_word))?;
    let stub = ctx.here();
    let w = cbnzx(0, ctx.here(), ctx.here() + 8)?;
    ctx.emit(w);
    let w = b(ctx.here(), fallback)?;
    ctx.emit(w);
    ctx.emit(ldrx(0, 0, (hud_off / 8) as u32));
    let w = b(ctx.here(), site + 4)?;
    ctx.emit(w);
    let w = b(site, stub)?;
    ctx.put(
        site,
        &[w],
        "lobby disconnect: guard null player controller before GetHUD",
    );
    Ok(())
}
