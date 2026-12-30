//! Rewrite blocks of each kind (`site_*` of `patch_nso.py`): what is emitted into the patch area for an x18 access, a
//! system register access, an svc or timer read, an observation gate, and so on. Each returns the address of its block.

use crate::ins::{dis, has18, last_imm, pick, regs_in, sp_delta, subst};
use crate::rewriter::{Gate, KEY_K18, KEY_KTLS, ObsRow, Rw};
use crate::{Fail, Res};
use ibuilder_a64::asm::{self, NOP};
use ibuilder_a64::cs::Ins;

/// the dispatch of the x18 sites in `patch_nso.py` (lines 1714-1724): the block's start and the name of its stat
pub fn x18_site(rw: &mut Rw, ins: &Ins) -> Res<(i64, &'static str)> {
    let a = ins.address;
    let m = ins.mn();
    if m == "br" && rw.tailcalls.contains(&a) {
        return Ok((site_br_call(rw)?, "br_call"));
    }
    if m == "br" {
        let st = if let Some(t) = rw.tabjumps.get(a).cloned() {
            site_br_tab(rw, &t)?
        } else if let Some(&(base, count)) = rw.jumps.get(a) {
            site_br(rw, base, count)?
        } else {
            return Err(Fail::new(format!("KeyError: {a}")));
        };
        return Ok((st, "br"));
    }
    if matches!(m, "cbz" | "cbnz" | "tbz" | "tbnz") {
        return Ok((site_cond(rw, ins)?, "cond"));
    }
    if matches!(m, "adr" | "adrp") {
        return Ok((site_pcrel(rw, ins)?, "pcrel"));
    }
    if m == "blr" {
        return Ok((site_blr(rw, ins)?, "blr"));
    }
    if ins.op_str.starts_with("sp,") || ins.op_str.starts_with("wsp,") {
        return Ok((site_sp(rw, ins)?, "sp"));
    }
    if casp_pair18(ins) {
        return Ok((site_casp(rw, ins)?, "casp"));
    }
    if let Some(&(args, temp)) = rw.selects.get(&a) {
        return Ok((crate::select::site_select(rw, ins, args, temp)?, "select"));
    }
    if matches!(m, "ret" | "b" | "bl") || (m == "ldr" && !ins.op_str.contains('[')) {
        return Err(Fail::new(format!("{a:x} {m} {}", ins.op_str)));
    }
    Ok((site_plain(rw, ins)?, "plain"))
}

pub fn site_plain(rw: &mut Rw, ins: &Ins) -> Res<i64> {
    let st = pick(&regs_in(ins), 2)?;
    let (s, t) = (st[0], st[1]);
    let dlt = sp_delta(ins)?; // instructions that modify sp write below sp, so the scratch save is placed deep in the reserved area
    if dlt > 16 && dlt % 8 == 0 && dlt <= 4095 {
        // a pop past 16 would leave the save below the 128-byte red zone: access without writeback, then move sp
        return site_plain_pop(rw, ins, s, t, dlt);
    }
    let save: i64 = if dlt == 0 { -16 } else { -112 };
    if dlt % 8 != 0 || !(-96..=16).contains(&dlt) {
        return Err(Fail::new(format!("sp delta {dlt} at {:x}", ins.address)));
    }
    let start = rw.here();
    rw.emit(asm::stp(s, t, 31, save));
    rw.emit(asm::mrs_tpidrro(t));
    rw.emit_slot_addr(t, s, KEY_K18)?;
    rw.emit(asm::ldrx(s, t, 0));
    let w = subst(ins, s)?;
    rw.emit(w);
    rw.emit(asm::strx(s, t, 0)); // always write back: capstone can miss reporting a write (the adds w18 instance)
    rw.emit(asm::ldp(s, t, 31, save - dlt));
    rw.emit_bx(ins.address + 4)?;
    Ok(start)
}

/// `site_plain` for an sp-based access that raises sp by more than 16 (`ldp x18, x19, [sp], #0x20`): the access is
/// emitted without writeback, so the scratch save stays just below an unchanged sp, and `add sp, sp, #dlt` follows.
fn site_plain_pop(rw: &mut Rw, ins: &Ins, s: u32, t: u32, dlt: i64) -> Res<i64> {
    let w = subst(ins, s)?;
    let nw = without_writeback(w)
        .and_then(|nw| dis(nw, ins.address).ok())
        .filter(|d| d.op_str.contains("[sp") && sp_delta(d).ok() == Some(0))
        .map(|d| d.word)
        .ok_or_else(|| Fail::new(format!("sp delta {dlt} at {:x}", ins.address)))?;
    let start = rw.here();
    rw.emit(asm::stp(s, t, 31, -16));
    rw.emit(asm::mrs_tpidrro(t));
    rw.emit_slot_addr(t, s, KEY_K18)?;
    rw.emit(asm::ldrx(s, t, 0));
    rw.emit(nw);
    rw.emit(asm::strx(s, t, 0)); // always write back, as site_plain
    rw.emit(asm::ldp(s, t, 31, -16));
    rw.emit(asm::addi(31, 31, dlt as u32, 0)); // add sp, sp, #dlt (in add immediate, 31 is sp)
    rw.emit_bx(ins.address + 4)?;
    Ok(start)
}

/// The same load/store as `w` without base writeback: post-indexed `[xn], #imm` becomes `[xn]`, pre-indexed
/// `[xn, #imm]!` becomes `[xn, #imm]`. Covers the single register (imm9) and pair (imm7) classes, `None` otherwise.
fn without_writeback(w: u32) -> Option<u32> {
    if w & 0x3B20_0000 == 0x3800_0000 && w & 0x400 != 0 {
        // ldr/str (imm9), bits 11:10 = 01 post or 11 pre -> 00 (ldur/stur); a post-indexed access is at offset 0
        let imm9 = if w & 0x800 != 0 { w & 0x001F_F000 } else { 0 };
        return Some((w & !0x001F_FC00) | imm9);
    }
    if w & 0x3A00_0000 == 0x2800_0000 && w & 0x0080_0000 != 0 {
        // ldp/stp/ldpsw, bits 24:23 = 01 post or 11 pre -> 10 (signed offset)
        let imm7 = if w & 0x0100_0000 != 0 {
            w & 0x003F_8000
        } else {
            0
        };
        return Some((w & !0x01BF_8000) | 0x0100_0000 | imm7);
    }
    None
}

/// Destination is sp and a source is x18 (Engage's alloca: mov x18, sp; sub x18, x18, x0; mov sp, x18).
pub fn site_sp(rw: &mut Rw, ins: &Ins) -> Res<i64> {
    let st = pick(&regs_in(ins), 2)?;
    let (s, t) = (st[0], st[1]);
    let start = rw.here();
    rw.emit(asm::stp(s, t, 31, -16));
    rw.emit(asm::mrs_tpidrro(t));
    rw.emit_slot_addr(t, s, KEY_K18)?;
    rw.emit(asm::ldrx(s, t, 0));
    rw.emit(asm::addi(t, 31, 0, 0)); // mov T, sp (in add immediate, 31 is sp)
    let w = subst(ins, s)?;
    rw.emit(w);
    rw.emit(asm::ldp(s, t, t, -16));
    rw.emit_bx(ins.address + 4)?;
    Ok(start)
}

/// Whether ins is a compare and swap of a register pair (casp, caspa, caspl, caspal; x or w) whose compare pair (Rs) or
/// new-value pair (Rt) is x18, x19
pub fn casp_pair18(ins: &Ins) -> bool {
    let w = ins.word;
    w & 0xBFA07C00 == 0x08207C00 && [(w >> 16) & 31, w & 31].contains(&18)
}

pub fn site_casp(rw: &mut Rw, ins: &Ins) -> Res<i64> {
    let w = ins.word;
    let (rs, rn, rt) = ((w >> 16) & 31, (w >> 5) & 31, w & 31);
    if rn == 18 {
        return Err(Fail::new(format!(
            "casp with x18 as its base and in a pair {:x} {}",
            ins.address, ins.op_str
        )));
    }
    let mut used = regs_in(ins);
    used.insert(18);
    used.insert(19);
    let p = (0..16u32)
        .step_by(2)
        .find(|r| !used.contains(r) && !used.contains(&(r + 1)))
        .ok_or_else(|| Fail::new("StopIteration"))?;
    let mut avoid = used.clone();
    avoid.insert(p);
    avoid.insert(p + 1);
    let t = (0..16u32)
        .find(|r| !avoid.contains(r))
        .ok_or_else(|| Fail::new("StopIteration"))?;
    let mut nw = w;
    if rs == 18 {
        nw = (nw & !(31 << 16)) | (p << 16);
    }
    if rt == 18 {
        nw = (nw & !31) | p;
    }
    // want = re.sub(r'\b([xw])(18|19)\b', ...)
    let b = ins.op_str.as_bytes();
    let wc = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    let mut want = String::new();
    let mut i = 0;
    while i < b.len() {
        if (b[i] == b'x' || b[i] == b'w')
            && i + 2 < b.len()
            && b[i + 1] == b'1'
            && (b[i + 2] == b'8' || b[i + 2] == b'9')
            && (i == 0 || !wc(b[i - 1]))
            && (i + 3 == b.len() || !wc(b[i + 3]))
        {
            want.push(b[i] as char);
            want.push_str(&(p + (b[i + 2] == b'9') as u32).to_string());
            i += 3;
        } else {
            want.push(b[i] as char);
            i += 1;
        }
    }
    let dd = dis(nw, ins.address)?;
    if !(dd.mnemonic == ins.mnemonic && *dd.op_str == *want) {
        return Err(Fail::new(format!(
            "casp subst fail {:x} {} {}: {} {}",
            ins.address, ins.mnemonic, ins.op_str, dd.mnemonic, dd.op_str
        )));
    }
    let start = rw.here();
    rw.emit(asm::stp(p, p + 1, 31, -16));
    rw.emit(asm::stur(t, 31, -24));
    rw.emit(asm::mrs_tpidrro(t));
    rw.emit_slot_addr(t, p, KEY_K18)?;
    rw.emit(asm::ldrx(p, t, 0));
    rw.emit(asm::movx(p + 1, 19));
    rw.emit(nw);
    if rs == 18 {
        rw.emit(asm::strx(p, t, 0));
        rw.emit(asm::movx(19, p + 1));
    }
    rw.emit(asm::ldur(t, 31, -24));
    rw.emit(asm::ldp(p, p + 1, 31, -16));
    rw.emit_bx(ins.address + 4)?;
    Ok(start)
}

/// `sub sp, sp, xN` (no shift): the register is rounded up to 16 first, which the add then gives back too.
pub fn site_sp_align(rw: &mut Rw, ins: &Ins, n: u32) -> Res<i64> {
    let start = rw.here();
    rw.emit(asm::addi(n, n, 15, 0));
    rw.emit(0x927CEC00 | n << 5 | n); // add xN, xN, #15; and xN, xN, #~15
    rw.emit(ins.word);
    rw.emit_bx(ins.address + 4)?;
    Ok(start)
}

pub fn site_cond(rw: &mut Rw, ins: &Ins) -> Res<i64> {
    let w = ins.word;
    let st = pick(&regs_in(ins), 2)?;
    let (s, t) = (st[0], st[1]);
    let tgt = last_imm(ins);
    let start = rw.here();
    rw.emit(asm::stp(s, t, 31, -16));
    rw.emit(asm::mrs_tpidrro(t));
    rw.emit_slot_addr(t, s, KEY_K18)?;
    rw.emit(asm::ldrx(s, t, 0));
    let m = ins.mn();
    let taken = rw.here() + 4 * 3;
    let off = ((taken - rw.here()) >> 2) as u32;
    let nw = if matches!(m, "cbz" | "cbnz") {
        (w & 0xFF000000) | ((off & 0x7FFFF) << 5) | s
    } else {
        (w & 0xFFF80000) | ((off & 0x3FFF) << 5) | s
    };
    let pc = rw.here();
    rw.emit(nw);
    let dd = dis(nw, pc)?;
    if !(dd.mn() == m && last_imm(&dd) == taken) {
        return Err(Fail::new(
            "assert dd.mnemonic == m and dd.operands[-1].imm == taken",
        ));
    }
    rw.emit(asm::ldp(s, t, 31, -16));
    rw.emit_bx(ins.address + 4)?;
    if rw.here() != taken {
        return Err(Fail::new("assert here() == taken"));
    }
    rw.emit(asm::ldp(s, t, 31, -16));
    rw.emit_bx(tgt)?;
    Ok(start)
}

pub fn site_pcrel(rw: &mut Rw, ins: &Ins) -> Res<i64> {
    let tgt = ins.ops[1].imm;
    let st = pick(&Default::default(), 2)?;
    let (s, t) = (st[0], st[1]);
    let start = rw.here();
    rw.emit(asm::stp(s, t, 31, -16));
    rw.emit(asm::mrs_tpidrro(t));
    rw.emit_slot_addr(t, s, KEY_K18)?; // S first serves as a temporary for the key page offset; the next instruction then loads the target value
    let pc = rw.here();
    let w = asm::adrp(s, pc, tgt)?;
    rw.emit(w);
    if ins.mn() == "adr" {
        rw.emit(asm::addi(s, s, (tgt & 0xFFF) as u32, 0));
    }
    rw.emit(asm::strx(s, t, 0));
    rw.emit(asm::ldp(s, t, 31, -16));
    rw.emit_bx(ins.address + 4)?;
    Ok(start)
}

/// `x16 += delta`, then x17 back from the red zone (it held the thread slot's offset): the words of [`site_br`] between the load of the guest x18 and the `br`.
/// Up to 12 `add` / `sub`, the words are `patch_nso.py`'s. Past that (175.96 MiB; `patch_nso.py` stops there) the distance goes through x17, which is loaded back after it.
fn br_rebase(delta: i64) -> Vec<u32> {
    let mut words = vec![asm::ldur(17, 31, -24)];
    let dl = delta.abs();
    let mut ops: Vec<u32> = Vec::new();
    let (mut hi, lo) = (dl >> 12, dl & 0xFFF);
    while hi != 0 {
        let h = hi.min(0xFFF);
        ops.push(if delta >= 0 {
            asm::addi(16, 16, h as u32, 1)
        } else {
            asm::subi(16, 16, h as u32, 1)
        });
        hi -= h;
    }
    if lo != 0 {
        ops.push(if delta >= 0 {
            asm::addi(16, 16, lo as u32, 0)
        } else {
            asm::subi(16, 16, lo as u32, 0)
        });
    }
    if ops.len() > 12 {
        // `movz x17`, `movk x17, lsl #16`, `add` / `sub x16, x16, x17` (a hop joins 256 MiB at most: 32 bits hold the distance)
        let by_x17 = if delta >= 0 {
            asm::addr(16, 16, 17)
        } else {
            0xCB11_0210
        };
        let dl = dl as u32;
        let movz = 0xD280_0000 | ((dl & 0xFFFF) << 5) | 17;
        let movk = 0xF2A0_0000 | ((dl >> 16) << 5) | 17;
        return vec![movz, movk, by_x17, asm::ldur(17, 31, -24)];
    }
    words.extend(ops);
    words
}

/// Jump table `br x18`: target = base + 4i. Stash x16 in the red zone, equally spaced landing pads, restore x16,
/// original target.
pub fn site_br(rw: &mut Rw, base: i64, count: i64) -> Res<i64> {
    let start = rw.here();
    rw.emit(asm::stur(16, 31, -16));
    rw.emit(asm::stur(17, 31, -24));
    rw.emit(asm::mrs_tpidrro(16));
    rw.emit_slot_addr(16, 17, KEY_K18)?;
    rw.emit(asm::ldrx(16, 16, 0));
    let padbase = start + 4 * 24;
    for w in br_rebase(padbase - base) {
        rw.emit(w);
    }
    rw.emit(asm::br(16));
    while rw.here() < padbase {
        rw.emit(NOP);
    }
    let tails = padbase + 4 * count;
    for i in 0..count {
        rw.emit_bx(tails + 8 * i)?;
    }
    for i in 0..count {
        rw.emit(0xF85F0000 | (31 << 5) | 16); // ldur x16,[sp,#-16]
        rw.emit_bx(base + 4 * i)?;
    }
    Ok(start)
}

/// Offset-table `br x18`: the table is constant, so all targets are read at rewrite time.
pub fn site_br_tab(rw: &mut Rw, targets: &[i64]) -> Res<i64> {
    let start = rw.here();
    rw.emit(asm::stur(16, 31, -16));
    rw.emit(asm::stur(17, 31, -24));
    rw.emit(asm::mrs_tpidrro(16));
    rw.emit_slot_addr(16, 17, KEY_K18)?;
    rw.emit(asm::ldrx(16, 16, 0));
    let mut uniq: Vec<i64> = targets.to_vec();
    uniq.sort();
    uniq.dedup();
    let pads = rw.here() + 4 * (4 * uniq.len() as i64 + 1);
    for (k, &t) in uniq.iter().enumerate() {
        let w = asm::adrp(17, rw.here(), t)?;
        rw.emit(w);
        rw.emit(asm::addi(17, 17, (t & 0xFFF) as u32, 0));
        rw.emit(asm::cmpr(16, 17));
        let w = asm::beq(rw.here(), pads + 12 * k as i64)?;
        rw.emit(w);
    }
    rw.emit(asm::brk(0x18));
    for &t in &uniq {
        rw.emit(asm::ldur(16, 31, -16));
        rw.emit(asm::ldur(17, 31, -24));
        rw.emit_bx(t)?;
    }
    Ok(start)
}

/// `blr x18`: x16 = guest x18, x30 = the instruction after the original blr, br x16
pub fn site_blr(rw: &mut Rw, ins: &Ins) -> Res<i64> {
    let start = rw.here();
    rw.emit(asm::mrs_tpidrro(16));
    rw.emit_slot_addr(16, 17, KEY_K18)?;
    rw.emit(asm::ldrx(16, 16, 0));
    let ret = ins.address + 4;
    let w = asm::adrp(30, rw.here(), ret)?;
    rw.emit(w);
    rw.emit(asm::addi(30, 30, (ret & 0xFFF) as u32, 0));
    rw.emit(asm::br(16));
    Ok(start)
}

/// `br x18` as an indirect tail call: x16 = guest x18, br x16
pub fn site_br_call(rw: &mut Rw) -> Res<i64> {
    let start = rw.here();
    rw.emit(asm::mrs_tpidrro(16));
    rw.emit_slot_addr(16, 17, KEY_K18)?;
    rw.emit(asm::ldrx(16, 16, 0));
    rw.emit(asm::br(16));
    Ok(start)
}

/// where a slot copy takes its value from: a thread slot, or a word that puts the value in x15 (`mrs x18, ctr_el0`)
pub enum Src {
    Key(u32),
    Word(u32),
}

/// A system register access whose general-purpose register is x18: a copy from one thread slot to another
pub fn site_slot_copy(rw: &mut Rw, ins: &Ins, src: Src, dst: u32) -> Res<i64> {
    let start = rw.here();
    rw.emit(asm::stp(16, 17, 31, -16));
    rw.emit(asm::stur(15, 31, -24));
    match src {
        Src::Key(k) => {
            rw.emit(asm::mrs_tpidrro(16));
            rw.emit_slot_addr(16, 17, k)?;
            rw.emit(asm::ldrx(15, 16, 0));
        }
        Src::Word(w) => rw.emit(w),
    }
    rw.emit(asm::mrs_tpidrro(16));
    rw.emit_slot_addr(16, 17, dst)?;
    rw.emit(asm::strx(15, 16, 0));
    rw.emit(asm::ldur(15, 31, -24));
    rw.emit(asm::ldp(16, 17, 31, -16));
    rw.emit_bx(ins.address + 4)?;
    Ok(start)
}

/// `mrs xN, tpidr_el0 / tpidrro_el0` -> xN = thread slot value
pub fn site_sysreg_read(rw: &mut Rw, ins: &Ins, kind: u32) -> Res<i64> {
    let n = ins.word & 31;
    if n == 18 {
        return site_slot_copy(rw, ins, Src::Key(kind), KEY_K18);
    }
    let tmp = if n != 16 { 16 } else { 17 };
    let start = rw.here();
    rw.emit(asm::stur(tmp, 31, -16));
    rw.emit(asm::mrs_tpidrro(n));
    rw.emit_slot_addr(n, tmp, kind)?;
    rw.emit(asm::ldrx(n, n, 0));
    rw.emit(asm::ldur(tmp, 31, -16)); // tmp is saved by borrowing the red zone
    rw.emit_bx(ins.address + 4)?;
    Ok(start)
}

pub fn site_tpidr_write(rw: &mut Rw, ins: &Ins) -> Res<i64> {
    let n = ins.word & 31;
    if n == 18 {
        return site_slot_copy(rw, ins, Src::Key(KEY_K18), KEY_KTLS);
    }
    let mut avoid = std::collections::BTreeSet::new();
    avoid.insert(n);
    let t = pick(&avoid, 1)?[0];
    let start = rw.here();
    rw.emit(0xF81F0000 | (31 << 5) | t); // stur xT,[sp,#-16]
    let tmp = [16u32, 17]
        .into_iter()
        .find(|x| *x != n && *x != t)
        .ok_or_else(|| Fail::new("StopIteration"))?;
    rw.emit(asm::stur(tmp, 31, -24));
    rw.emit(asm::mrs_tpidrro(t));
    rw.emit_slot_addr(t, tmp, KEY_KTLS)?;
    rw.emit(asm::strx(n, t, 0));
    rw.emit(asm::ldur(tmp, 31, -24));
    rw.emit(0xF85F0000 | (31 << 5) | t); // ldur xT,[sp,#-16]
    rw.emit_bx(ins.address + 4)?;
    Ok(start)
}

/// svc / mrs cntpct_el0 -> host gate. The gate address is taken from thread slot KGATE; the gate looks up gates.tsv by
/// return point (the address of this block's ldp).
pub fn site_gate(rw: &mut Rw, ins: &Ins, kind: &'static str, arg: i64) -> Res<i64> {
    let start = rw.here();
    rw.emit(asm::stp_pre(29, 30, 31, -16));
    rw.emit_gate_call()?;
    rw.emit(asm::blr(30));
    let ret = rw.here();
    rw.emit(asm::ldp_post(29, 30, 31, 16));
    rw.emit_bx(ins.address + 4)?;
    rw.gates.push(Gate {
        ret,
        kind,
        arg,
        orig: ins.address,
    });
    Ok(start)
}

/// What `site_obs` emits after returning from the host gate callback.
#[derive(Clone, Copy, Debug)]
pub enum ObsReplay {
    /// Replay the original instruction `word`.
    Original,
    /// Do not replay the original instruction (the callback writes the target register(s) directly).
    Skip,
    /// `emit_ue_malloc_publication`: publish the host-initialized object `(allocator, got_slot)`.
    UePublish(i64, i64),
}

/// Observation gate: original entry instruction -> enter the host gate (arg = observation number) -> restore x29/x30 ->
/// execute `replay` -> jump back to off+4.
pub fn site_obs(rw: &mut Rw, off: i64, oid: i64, word: u32, replay: ObsReplay) -> Res<i64> {
    let ins = dis(word, off)?;
    let m = ins.mn();
    if matches!(
        m,
        "adr" | "adrp" | "b" | "bl" | "br" | "blr" | "ret" | "cbz" | "cbnz" | "tbz" | "tbnz"
    ) || m.starts_with("b.")
        || (m.starts_with("ldr") && !ins.op_str.contains('['))
        || has18(&ins)
    {
        return Err(Fail::new(format!(
            "observation gate original instruction cannot be relocated {off:#x} {m} {}",
            ins.op_str
        )));
    }
    let start = rw.here();
    rw.emit(asm::stp_pre(29, 30, 31, -16));
    rw.emit_gate_call()?;
    rw.emit(asm::blr(30));
    let ret = rw.here();
    rw.emit(asm::ldp_post(29, 30, 31, 16));
    match replay {
        ObsReplay::Original => rw.emit(word),
        ObsReplay::Skip => {}
        ObsReplay::UePublish(allocator, got) => {
            // The skipped BL may clobber x16/x17. Publish the host-initialized object in x0, then the address of its slot through the guest's relocated GOT entry.
            let w = asm::adrp(16, rw.here(), allocator)?;
            rw.emit(w);
            rw.emit(asm::strx(0, 16, ((allocator & 0xfff) / 8) as u32));
            rw.emit(asm::addi(16, 16, (allocator & 0xfff) as u32, 0));
            let w = asm::adrp(17, rw.here(), got)?;
            rw.emit(w);
            rw.emit(asm::ldrx(17, 17, ((got & 0xfff) / 8) as u32));
            rw.emit(asm::strx(16, 17, 0));
        }
    }
    rw.emit_bx(off + 4)?;
    rw.gates.push(Gate {
        ret,
        kind: "obs",
        arg: oid,
        orig: off,
    });
    Ok(start)
}

// ---- Address regions (every module that defines the SDK's VammManager: sdk) ----

/// The three observation gates found by the SDK's own symbols, or why not
pub fn region_gates(rw: &mut Rw) -> Res<(Vec<ObsRow>, Option<String>)> {
    let sym = crate::fde::defined(&rw.img.b);
    let ask = sym
        .get("_ZN2nn2os6detail11VammManager21AllocateAddressRegionEPmm")
        .copied();
    let free = sym
        .get("_ZN2nn2os6detail11VammManager17FreeAddressRegionEm")
        .copied();
    let (Some(ask), Some(free)) = (ask, free) else {
        return Ok((vec![], None));
    };
    let (got, reg) = match crate::fde::out_store(&rw.img.b, ask.0, ask.1) {
        Ok(x) => x,
        Err(e) => return Ok((vec![], Some(e))),
    };
    let sites = [
        (
            ask.0,
            crate::rewriter::OBS_REGION_ASK,
            "VammManager::AllocateAddressRegion entry: the size in x2".to_string(),
        ),
        (
            got,
            crate::rewriter::OBS_REGION_GOT | (reg as i64) << 8,
            format!(
                "VammManager::AllocateAddressRegion: the new region's address in x{reg}, stored through the out pointer"
            ),
        ),
        (
            free.0,
            crate::rewriter::OBS_REGION_FREE,
            "VammManager::FreeAddressRegion entry: the address in x1".to_string(),
        ),
    ];
    for (off, _, _) in &sites {
        if *off >= rw.text_end || rw.kind_at(*off).is_some() || rw.in_window(*off) {
            return Ok((
                vec![],
                Some(format!("no observation gate possible at {off:#x}")),
            ));
        }
    }
    Ok((
        sites
            .into_iter()
            .map(|(off, number, why)| ObsRow {
                off,
                number,
                word: format!("{:08x}", rw.img.w(off)),
                why,
            })
            .collect(),
        None,
    ))
}

/// nn::mem::StandardAllocator::Initialize(this, void *address, size_t size[, bool]): at its entry the host gives a
/// region of virtual address memory no more address space than the alias region has room for
pub fn stdalloc_gates(rw: &mut Rw) -> Vec<ObsRow> {
    let sym = crate::fde::defined(&rw.img.b);
    let mut out = Vec::new();
    let name = rw.name.clone();
    for n in [
        "_ZN2nn3mem17StandardAllocator10InitializeEPvm",
        "_ZN2nn3mem17StandardAllocator10InitializeEPvmb",
    ] {
        let Some(&(off, _)) = sym.get(n) else {
            continue;
        };
        if off >= rw.text_end || rw.kind_at(off).is_some() || rw.in_window(off) {
            rw.say(format!(
                "{name}: no StandardAllocator gate at {off:#x}: a rewrite site"
            ));
            continue;
        }
        out.push(ObsRow {
            off,
            number: crate::rewriter::OBS_STDALLOC_INIT,
            word: format!("{:08x}", rw.img.w(off)),
            why: format!("StandardAllocator::Initialize(void *, size_t{}) entry: the size in x2, capped when the address in x1 is null", if n.ends_with('b') { ", bool" } else { "" }),
        });
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::detect::unity_fps::UnityFps;
    use crate::rewriter::{Img, Options, OrdMap};
    use std::collections::{HashMap, HashSet};

    pub(crate) fn minimal_rw<'o>(opts: &'o Options) -> Rw<'o> {
        Rw {
            opts,
            name: "test".into(),
            build_id: String::new(),
            text_end: 0x4000,
            ro_off: 0x4000,
            data_off: 0x8000,
            bss: 0,
            data_end: 0xC000,
            img: Img::new(vec![0u8; 0xC000], 0x4000),
            far: false,
            front: 0,
            big_text: false,
            two: false,
            back_min: 0,
            gap: false,
            split: None,
            key_page_off: 0xC000,
            image_size: 0,
            patch_off: 0x10000,
            back_off: 0,
            file_image_len: 0,
            cuts: Vec::new(),
            obs: Vec::new(),
            patch_front: Vec::new(),
            patch_back: Vec::new(),
            in_back: false,
            fix: 0,
            gates: Vec::new(),
            stats: Vec::new(),
            log: Vec::new(),
            holes: None,
            hops: Vec::new(),
            starts: Vec::new(),
            data_blocks: Vec::new(),
            exefs_data_ranges: Vec::new(),
            code_ranges: Vec::new(),
            kinds: Vec::new(),
            done: HashSet::new(),
            windows: Vec::new(),
            split_windows: Vec::new(),
            retries: Vec::new(),
            jumps: OrdMap::default(),
            tabjumps: OrdMap::default(),
            tailcalls: HashSet::new(),
            selects: HashMap::new(),
            ordered: HashSet::new(),
            ue_cvars: Vec::new(),
            fps_target: None,
            fps_target_f32: false,
            lanoire_render_skip: None,
            fps_interval_u8: None,
            fromsoft_flipper: None,
            nlg_limit_ms: None,
            criterion_timing: None,
            cryengine_fps: None,
            liquid_sites: None,
            level5_startup: None,
            monolith_interval: None,
            ue_fixed: None,
            unity: UnityFps::default(),
            quality: Default::default(),
            wide: String::new(),
            ue_malloc: None,
            ue3_malloc: None,
            ue_region: None,
            ue_region_call: None,
            snowdrop_sites: None,
            monolith_region: None,
            re_engine_region: None,
            fs_state_off: 0,
            step_max: 0,
            no_step: false,
            render_scale: 0,
            fs_capabilities: Vec::new(),
            fs_match: None,
            stub_matches: Vec::new(),
            shared_stub_matches: Vec::new(),
            native_fps_blocked: false,
            match_tsv: None,
            cheat_state_off: 0,
            cheat_trampolines: None,
            cheat_path: None,
            alias_applied: Vec::new(),
            fps_cuts: Vec::new(),
            spin_sites: Vec::new(),
            spin_words: Vec::new(),
        }
    }

    /// What `site_plain` emits for `word`, one disassembled line per word (the final branch included).
    fn plain_text(opts: &Options, word: u32) -> Res<Vec<String>> {
        let mut rw = minimal_rw(opts);
        let start = site_plain(&mut rw, &dis(word, 0x100)?)?;
        let code = rw.patch_front.clone();
        Ok(code
            .chunks(4)
            .enumerate()
            .map(|(i, c)| {
                let w = u32::from_le_bytes(c.try_into().unwrap());
                let d = dis(w, start + 4 * i as i64).unwrap();
                format!("{} {}", d.mnemonic, d.op_str)
            })
            .collect())
    }

    #[test]
    fn site_plain_rejects_out_of_range_and_unaligned_sp_delta() {
        let opts = Options::default();
        let dis1 = |word: u32| dis(word, 0x100).unwrap();

        // ldr w18, [sp], #4 -> dlt = 4 (not 8-byte aligned for ldp/stp)
        let ldr_4 = dis1(0xB840_0400 | (4 << 12) | (31 << 5) | 18);
        let mut rw = minimal_rw(&opts);
        let err = site_plain(&mut rw, &ldr_4).unwrap_err();
        assert!(
            err.msg.contains("sp delta 4"),
            "unexpected error: {}",
            err.msg
        );

        // stp x18, x19, [sp, #-104]! -> dlt = -104 (< -96)
        let stp_m104 =
            dis1(0xA980_0000 | (((-13i32) as u32 & 0x7f) << 15) | (19 << 10) | (31 << 5) | 18);
        let mut rw = minimal_rw(&opts);
        let err = site_plain(&mut rw, &stp_m104).unwrap_err();
        assert!(
            err.msg.contains("sp delta -104"),
            "unexpected error: {}",
            err.msg
        );

        // Boundary valid cases: dlt = 16 and dlt = -16 keep the save at -112 (the pop's restore is at sp - 128)
        let ldp_16 =
            plain_text(&opts, 0xA8C0_0000 | (2 << 15) | (19 << 10) | (31 << 5) | 18).unwrap();
        assert_eq!(ldp_16[0], "stp x0, x1, [sp, #-0x70]");
        assert!(
            ldp_16.contains(&"ldp x0, x19, [sp], #0x10".to_string()),
            "{ldp_16:?}"
        );
        assert_eq!(ldp_16[ldp_16.len() - 2], "ldp x0, x1, [sp, #-0x80]");

        let stp_m16 =
            dis1(0xA980_0000 | (((-2i32) as u32 & 0x7f) << 15) | (19 << 10) | (31 << 5) | 18);
        let mut rw = minimal_rw(&opts);
        assert!(site_plain(&mut rw, &stp_m16).is_ok());
    }

    /// C-4.1: a pop past 16 (`ldp x18, x19, [sp], #0x20`) is accepted again: the access runs without writeback with
    /// the save just below an unchanged sp, then `add sp, sp, #dlt`.
    #[test]
    fn site_plain_pops_past_16_without_writeback_then_adds_sp() {
        let opts = Options::default();
        let cases: [(u32, &str, &str); 6] = [
            // ldp x18, x19, [sp], #24
            (
                0xA8C0_0000 | (3 << 15) | (19 << 10) | (31 << 5) | 18,
                "ldp x0, x19, [sp]",
                "#0x18",
            ),
            // ldp x18, x19, [sp], #32
            (
                0xA8C0_0000 | (4 << 15) | (19 << 10) | (31 << 5) | 18,
                "ldp x0, x19, [sp]",
                "#0x20",
            ),
            // ldp x18, x19, [sp], #408 (past what the old restore's imm7 could reach)
            (
                0xA8C0_0000 | (51 << 15) | (19 << 10) | (31 << 5) | 18,
                "ldp x0, x19, [sp]",
                "#0x198",
            ),
            // ldr x18, [sp], #32
            (
                0xF840_0400 | (32 << 12) | (31 << 5) | 18,
                "ldur x0, [sp]",
                "#0x20",
            ),
            // ldr x18, [sp, #32]!
            (
                0xF840_0C00 | (32 << 12) | (31 << 5) | 18,
                "ldur x0, [sp, #0x20]",
                "#0x20",
            ),
            // ldp x18, x19, [sp, #32]!
            (
                0xA9C0_0000 | (4 << 15) | (19 << 10) | (31 << 5) | 18,
                "ldp x0, x19, [sp, #0x20]",
                "#0x20",
            ),
        ];
        for (word, access, imm) in cases {
            let text = plain_text(&opts, word).unwrap();
            let n = text.len();
            assert_eq!(text[0], "stp x0, x1, [sp, #-0x10]", "{text:?}");
            assert!(text.contains(&access.to_string()), "{text:?}");
            assert_eq!(text[n - 3], "ldp x0, x1, [sp, #-0x10]", "{text:?}");
            assert_eq!(text[n - 2], format!("add sp, sp, {imm}"), "{text:?}");
            assert!(text[n - 1].starts_with("b "), "{text:?}");
            // only the final add moves sp
            assert!(
                text.iter().all(|l| !l.contains('!') && !l.contains("], #")),
                "{text:?}"
            );
        }
    }

    /// Runs the words of a `site_br` block from the load of the guest x18 to its `br x16` (only the instructions they may be)
    fn run_br(words: &[u32], guest: u64, saved_x17: u64) -> (u64, u64) {
        let mut x = [0u64; 32];
        (x[16], x[17]) = (guest, 0xDEAD_0000); // x17: the thread slot's offset, left by the slot's address
        for &w in words {
            if w == asm::br(16) {
                return (x[16], x[17]);
            }
            let (d, n, m) = (
                (w & 31) as usize,
                ((w >> 5) & 31) as usize,
                ((w >> 16) & 31) as usize,
            );
            let imm12 = u64::from((w >> 10) & 0xFFF) << (12 * ((w >> 22) & 1));
            let imm16 = u64::from((w >> 5) & 0xFFFF);
            let at = 16 * ((w >> 21) & 3);
            if w == asm::ldur(17, 31, -24) {
                x[17] = saved_x17;
            } else if w & 0xFF80_0000 == 0x9100_0000 {
                x[d] = x[n].wrapping_add(imm12);
            } else if w & 0xFF80_0000 == 0xD100_0000 {
                x[d] = x[n].wrapping_sub(imm12);
            } else if w & 0xFF80_0000 == 0xD280_0000 {
                x[d] = imm16 << at; // movz
            } else if w & 0xFF80_0000 == 0xF280_0000 {
                x[d] = x[d] & !(0xFFFF << at) | imm16 << at; // movk
            } else if w & 0xFFE0_FC00 == 0x8B00_0000 {
                x[d] = x[n].wrapping_add(x[m]);
            } else if w & 0xFFE0_FC00 == 0xCB00_0000 {
                x[d] = x[n].wrapping_sub(x[m]);
            } else {
                panic!("unexpected word {w:08x}");
            }
        }
        panic!("no br x16");
    }

    /// the longest distance 11 `add #imm, lsl #12` and one low `add` cover (175.96 MiB); distances are multiples of 4
    const SHORT: i64 = 11 * 0xFFF000 + 0xFFC;

    /// The block of `site_br` for a jump table `delta` bytes before (or after, negative) its landing pads
    fn br_block(opts: &Options, delta: i64) -> (Vec<u32>, i64, i64) {
        let mut rw = minimal_rw(opts);
        rw.patch_off = 0x1000_0000;
        let padbase = rw.patch_off + 4 * 24;
        let base = padbase - delta;
        // the way back to a table out of a `b`'s reach is a hop: one that is already there
        rw.hops = (0..2).map(|i| (base + 4 * i, vec![rw.patch_off])).collect();
        site_br(&mut rw, base, 2).unwrap_or_else(|e| panic!("{delta:#x}: {e}"));
        let words = rw
            .patch_front
            .chunks(4)
            .map(|c| u32::from_le_bytes(c.try_into().unwrap()))
            .collect();
        (words, base, padbase)
    }

    /// A jump table as far from its patch block as `reach_via` can join them (two branches of 128 MiB): x16 lands on the pad of the entry, x17 has the guest's
    /// value back, and the pads still start at the block's 24th word.
    #[test]
    fn site_br_reaches_every_distance_a_hop_joins() {
        let opts = Options::default();
        let reach = 2 * (1i64 << 27);
        let mut distances = vec![0, 4, 0xFFC, 0x1000, 0xFFF000, 164 << 20];
        // around the old limit, and around 12 `add` of whole 4 KiB pages (which did fit)
        for d in [SHORT, 12 * 0xFFF000, reach - 0x2000] {
            distances.extend([d - 4, d, d + 4, d + 8, d + 0x1000]);
        }
        for d in distances {
            for delta in [d, -d] {
                let (words, base, padbase) = br_block(&opts, delta);
                assert_eq!(words.len(), 24 + 2 + 2 * 2, "{delta:#x}");
                let guest_x18 = words.iter().position(|&w| w == asm::ldrx(16, 16, 0));
                let after = &words[guest_x18.unwrap() + 1..24];
                for i in [0i64, 1] {
                    // where the module is loaded has nothing to do with the offsets
                    let load = 0x3_4567_8000u64;
                    let at = |off: i64| load.wrapping_add(off as u64);
                    let (x16, x17) = run_br(after, at(base + 4 * i), 0x1122_3344_5566_7788);
                    assert_eq!(x16, at(padbase + 4 * i), "{delta:#x}");
                    assert_eq!(x17, 0x1122_3344_5566_7788, "{delta:#x}");
                }
            }
        }
    }

    /// A distance that fitted before gives the words `patch_nso.py` writes (`ldur x17`, then the `add` / `sub` chain)
    #[test]
    fn site_br_keeps_the_words_of_every_distance_that_fitted() {
        let opts = Options::default();
        let mut distances: Vec<i64> = (0..=SHORT).step_by(0x7_FFFC).collect();
        distances.extend([SHORT - 4, SHORT, 12 * 0xFFF000]);
        for d in distances {
            for delta in [d, -d] {
                let mut want = vec![asm::ldur(17, 31, -24)];
                let (mut hi, lo) = (d >> 12, d & 0xFFF);
                let op = if delta >= 0 { asm::addi } else { asm::subi };
                while hi != 0 {
                    want.push(op(16, 16, hi.min(0xFFF) as u32, 1));
                    hi -= hi.min(0xFFF);
                }
                if lo != 0 {
                    want.push(op(16, 16, lo as u32, 0));
                }
                want.push(asm::br(16));
                want.resize(24 - 7, NOP);
                let words = br_block(&opts, delta).0;
                assert_eq!(words[7..24], want[..], "{delta:#x}");
            }
        }
    }
}
