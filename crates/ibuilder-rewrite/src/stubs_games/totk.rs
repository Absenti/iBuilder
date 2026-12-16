//! The Legend of Zelda: Tears of the Kingdom (0100F2C0115B6000): `MATCH_FRAME_STEP` of `dm/games/0100F2C0115B6000/patches.py`, an anchored rule. The game (1.4.x) picks a
//! present interval each frame and steps its game time by 60 / fps; the stub replaces that logic with the host's step (int fps = 60 / step, and the float fps the same), by the
//! measured frame time until the host has decided one, with the lead paid back by later frames; prerendered movies hold 30, the D-pad menu fade starts at full rate and the
//! swapchain argument becomes 1 (FPSLocker's fixes), and the render scale (state +0x10) sizes each view.
//!
//! All six functions are located without fixed addresses or whole-function fingerprints: anchored on the one caller of nn::oe::TryPopNotificationMessage (read1, which calls
//! the frame step directly right before reading timing +0x250), `find_frame_step` locates the other five structurally and verifies every site's instructions, branches and dead
//! registers in that build's code, and returns the function-relative sites and registers (`ctx.found`) with the five starts (`ctx.others`), all or nothing.

use crate::matching::{Function, Image, MatchError};
use crate::stubs::{Found, RulePort, StubCtx};
use crate::stubs_games::{GamePort, word_hex};
use crate::{Fail, Res, hx};
use ibuilder_a64::asm::{self, NOP, b, bl, cbnzw, stp_pre};
use ibuilder_a64::cs;

pub static PORT: GamePort = GamePort {
    profile: "0100F2C0115B6000",
    digest: "21e5c5e4aa49bf57",
    frame_step: &[],
    stubs: &[],
    match_frame_step: &[(
        "main",
        &[RulePort {
            stub,
            find: Some(find_frame_step),
            locate: None,
        }],
    )],
    match_stubs: &[],
};

type Found6 = Result<Found, MatchError>;

fn signed(n: u32, bits: u32) -> i64 {
    let n = n as i64;
    if n & (1 << (bits - 1)) != 0 {
        n - (1 << bits)
    } else {
        n
    }
}

/// `img.find(pat, pos, end)`: the first offset >= pos at which pat lies wholly before end
fn find_bytes(img: &[u8], pat: &[u8], pos: usize, end: usize) -> Option<usize> {
    let end = end.min(img.len());
    if pos >= end {
        return None;
    }
    img[pos..end]
        .windows(pat.len())
        .position(|w| w == pat)
        .map(|i| pos + i)
}

/// `_find_word`: the aligned offsets of word in the text (a search resumes 4 bytes after any hit, aligned or not, as the Python's)
fn find_word(img: &[u8], te: i64, word: u32) -> Vec<i64> {
    let pat = word.to_le_bytes();
    let (mut out, mut pos) = (Vec::new(), 0usize);
    while let Some(i) = find_bytes(img, &pat, pos, te.max(0) as usize) {
        if i % 4 == 0 {
            out.push(i as i64);
        }
        pos = i + 4;
    }
    out
}

/// the register names an instruction reads and writes (`regs_access()`); the Python raises where Capstone cannot list them, here that is a `MatchError`
fn regs_of(op: &cs::Ins) -> Result<(Vec<&'static str>, Vec<&'static str>), MatchError> {
    let Some((read, written)) = &op.regs else {
        return Err(MatchError(format!(
            "cannot read the registers of {} at {}",
            op.mn(),
            hx(op.address)
        )));
    };
    Ok((
        read.iter().map(|&r| cs::reg_name(r)).collect(),
        written.iter().map(|&r| cs::reg_name(r)).collect(),
    ))
}

/// `_overwrites_reg`: true when the instruction at addr writes one of names without reading any of them
fn overwrites_reg(module: &Image, addr: i64, names: &[&str]) -> Result<bool, MatchError> {
    let lo = (addr.max(0) as usize).min(module.image.len());
    let hi = ((addr + 4).max(0) as usize).min(module.image.len());
    let ins = cs::disasm(&module.image[lo..hi], addr);
    if ins.len() != 1 {
        return Ok(false);
    }
    let (read, written) = regs_of(&ins[0])?;
    let any = |v: &[&str]| v.iter().any(|r| names.contains(r));
    Ok(any(&written) && !any(&read))
}

/// `fn._decoded()`: the function's instructions (the rewriter's trap word read as a brk), or a `MatchError` when one does not decode
fn decoded(f: &Function) -> Result<Vec<cs::Ins>, MatchError> {
    const TRAP_WORD: u32 = 0xe7ffdefe;
    const BRK: u32 = 0xd4200000;
    let code: Vec<u8> = f
        .words
        .iter()
        .flat_map(|&w| (if w == TRAP_WORD { BRK } else { w }).to_le_bytes())
        .collect();
    let ins = cs::disasm(&code, f.start);
    if ins.len() != f.words.len() {
        return Err(MatchError(format!(
            "undecodable function at {}",
            hx(f.start)
        )));
    }
    Ok(ins)
}

/// `_check_reader`: ldr s0,[xR,#0x250] at site_off inside f converts the integer fps to 60.0 / float(fps) * 0.5 with s0 untouched before scvtf s0,s0: (site_off, cvt_off, R)
fn check_reader(
    module: &Image,
    f: &Function,
    site_off: i64,
) -> Result<(i64, i64, u32), MatchError> {
    let words = &f.words;
    let i = (site_off / 4) as usize;
    let w = words[i];
    if w & 0xfffffc1f != 0xbd425000 {
        return Err(MatchError(format!(
            "expected ldr s0,[xR,#0x250] at {}",
            hx(f.start + site_off)
        )));
    }
    let r = (w >> 5) & 31;
    if matches!(r, 16 | 17 | 31) {
        return Err(MatchError(format!(
            "reader at {} uses stub register x{r}",
            hx(f.start + site_off)
        )));
    }
    let Some(cvt_i) = (i + 1..words.len().min(i + 16)).find(|&j| words[j] == 0x5e21d800) else {
        return Err(MatchError(format!(
            "no scvtf s0,s0 after reader at {}",
            hx(f.start + site_off)
        )));
    };
    let win = &words[(i + 1).min(words.len())..words.len().min(cvt_i + 12)];
    let has_60 = words[i.saturating_sub(6)..words.len().min(cvt_i + 12)]
        .iter()
        .any(|u| u & 0xffffffe0 == 0x52a84e00);
    if !has_60 || !win.iter().any(|u| u & 0xfffffc1f == 0x1e201800) || !win.contains(&0x1e2c1001) {
        return Err(MatchError(format!(
            "reader at {} does not compute 60.0 / fps * 0.5",
            hx(f.start + site_off)
        )));
    }
    // s0 must stay untouched and control must not branch out or land between the load and scvtf.
    let mid_addr = f.start + site_off + 4;
    let mid_bytes = &module.image[mid_addr as usize..(f.start + 4 * cvt_i as i64) as usize];
    let ins = cs::disasm(mid_bytes, mid_addr);
    if ins.len() * 4 != mid_bytes.len() {
        return Err(MatchError(format!(
            "undecodable instructions after reader at {}",
            hx(f.start + site_off)
        )));
    }
    const S0_REGS: [&str; 6] = ["s0", "d0", "q0", "v0", "b0", "h0"];
    for op in &ins {
        let mn = op.mn();
        if mn.starts_with('b')
            || mn.starts_with("cb")
            || mn.starts_with("tb")
            || mn.starts_with("ret")
        {
            return Err(MatchError(format!(
                "branch {mn} between reader and scvtf at {}",
                hx(op.address)
            )));
        }
        let (read, written) = regs_of(op)?;
        if read.iter().chain(&written).any(|r| S0_REGS.contains(r)) {
            return Err(MatchError(format!(
                "s0 touched between reader and scvtf at {}",
                hx(op.address)
            )));
        }
    }
    let (lo, hi) = (f.start + site_off, f.start + 4 * cvt_i as i64);
    if f.branch_targets().iter().any(|&t| lo < t && t <= hi) {
        return Err(MatchError(format!(
            "branch target lands between reader and scvtf at {}",
            hx(f.start + site_off)
        )));
    }
    Ok((site_off, 4 * cvt_i as i64, r))
}

/// `_parse_step`: verify the frame-step function at start: (site_off, epilogue_off)
fn parse_step(module: &Image, start: i64) -> Result<(i64, i64), MatchError> {
    if !module.functions.contains_key(&start) {
        return Err(MatchError(format!(
            "frame step target {} is not a verified unwind function",
            hx(start)
        )));
    }
    let f = module.function(start, Vec::new());
    let words = &f.words;
    let n = words.len();
    if n < 16 || words[0] & 0xffc003ff != 0xd10003ff {
        return Err(MatchError(format!(
            "frame step at {} does not start with sub sp,sp,#frame",
            hx(start)
        )));
    }
    let frame = (words[0] >> 10) & 0xfff;
    // Walk the prologue saves (stp/str onto sp and add x29,sp,#fp) to find the first body instruction.
    let (mut saves, mut idx): (Vec<(&str, u32)>, usize) = (Vec::new(), 1);
    while idx < n.min(12) {
        let w = words[idx];
        if w & 0xffc003e0 == 0xa90003e0 {
            saves.push(("stp", w & 0x3fffff)); // stp xRt,xRt2,[sp,#imm]
        } else if w & 0xffc003e0 == 0xf90003e0 {
            saves.push(("str", w & 0x3fffff)); // str xRt,[sp,#imm]
        } else if w & 0xffc003ff == 0x910003fd {
            // add x29,sp,#fp
        } else {
            break;
        }
        idx += 1;
    }
    if saves.is_empty() || words[idx] != 0x39416009 {
        return Err(MatchError(format!(
            "frame step at {} lacks ldrb w9,[x0,#0x58] after prologue",
            hx(start)
        )));
    }
    let site_off = 4 * idx as i64;
    let head = &words[idx + 1..n.min(idx + 8)];
    let fw_reg = head
        .iter()
        .find(|&&u| u & 0xffffffe0 == 0xaa0103e0)
        .map(|u| u & 31);
    let tm_reg = head
        .iter()
        .find(|&&u| u & 0xffffffe0 == 0xaa0003e0)
        .map(|u| u & 31);
    let (Some(_), Some(tm_reg), true) = (fw_reg, tm_reg, head.contains(&0xf9408c28)) else {
        return Err(MatchError(format!(
            "frame step at {} does not match expected x0/x1 timing setup",
            hx(start)
        )));
    };
    // Confirm timing +0x50 receives 60 / interval and timing +0x24 is never referenced on x0 / x<tm_reg>.
    let has_fps_store = (idx..n).any(|k| {
        words[k] & 0xffffffe0 == 0x52800780
            && words[k + 1..n.min(k + 8)]
                .iter()
                .any(|u| u & 0xffe0fc00 == 0x1ac00c00)
            && words[k + 1..n.min(k + 10)]
                .iter()
                .any(|u| u & 0xffffffe0 == (0xb9005000 | (tm_reg << 5)))
    });
    if !has_fps_store {
        return Err(MatchError(format!(
            "frame step at {} does not store 60 / interval to [x{tm_reg},#0x50]",
            hx(start)
        )));
    }
    let tm_base = format!("[x{tm_reg},");
    for op in decoded(&f)? {
        let s = op.op_str.as_str();
        if s.contains("#0x24") && (s.contains("[x0,") || s.contains(tm_base.as_str())) {
            return Err(MatchError(format!(
                "frame step at {} uses timing +0x24 at {}",
                hx(start),
                hx(op.address)
            )));
        }
    }
    if !f.uses(&["v16", "v17", "v18", "v19"])?.is_empty() {
        return Err(MatchError(format!(
            "frame step at {} uses scratch vector registers",
            hx(start)
        )));
    }
    let rets: Vec<usize> = (0..n).filter(|&k| words[k] == 0xd65f03c0).collect();
    if rets.len() != 1 {
        return Err(MatchError(format!(
            "frame step at {} has {} returns (need one)",
            hx(start),
            rets.len()
        )));
    }
    let ret_i = rets[0];
    if ret_i < saves.len() + 1 || words[ret_i - 1] != (0x910003ff | (frame << 10)) {
        return Err(MatchError(format!(
            "frame step at {} epilogue does not restore sp frame {frame:#x}",
            hx(start)
        )));
    }
    let (mut restores, mut ep_i): (Vec<(&str, u32)>, i64) = (Vec::new(), ret_i as i64 - 2);
    while ep_i >= idx as i64 {
        let w = words[ep_i as usize];
        if w & 0xffc003e0 == 0xa94003e0 {
            restores.push(("stp", w & 0x3fffff));
        } else if w & 0xffc003e0 == 0xf94003e0 {
            restores.push(("str", w & 0x3fffff));
        } else {
            break;
        }
        ep_i -= 1;
    }
    restores.sort();
    saves.sort();
    if restores != saves {
        return Err(MatchError(format!(
            "frame step at {} epilogue restores do not match prologue saves",
            hx(start)
        )));
    }
    Ok((site_off, 4 * (ep_i + 1)))
}

/// `find_frame_step`: locate all six Tears of the Kingdom 1.4.x timing and render-scale functions and verify every site's instructions, branches and dead registers: (found, others)
/// `_variable_sites`: find the frame boundary, four secondary clock sites and four integer fades.
/// Returns `None` when a different actor implementation is present (retains ordinary frame step).
fn variable_sites(
    module: &mut Image,
    f: &Function,
    reader: (i64, i64, u32),
    reader2: i64,
    starts: &[i64],
) -> Option<Vec<i64>> {
    const CLOTH_ACTORS: [(usize, &str); 3] = [
        (
            0x7694,
            "107f0d7720f5c85c98ef0fd683aeab8423e95ef18619a730cb1921648581f5c2",
        ),
        (
            0x2088,
            "46cf1298f237f743d710787b1e24cdbeab4ea1bec628a9bb54a785479450eba4",
        ),
        (
            0x0ee4,
            "7d4529f36cc6038924f4be63a49ad34a2f86396e426b04a8a5d0bc85bb2f1add",
        ),
    ];
    const FADE_ACTORS: [([u32; 4], &str); 3] = [
        (
            [0x1e380008, 0x3942792a, 0x0b080148, 0x39027928],
            "50ae647e52a957b9bfaac8062bdaabbf64b912bcecdbb15336942ad82a7f1713",
        ),
        (
            [0x1e380008, 0x0b080128, 0x39027a88, 0xfd401be8],
            "19aa05da4276bc998aff0dcc9e945140f3a84729fa78d0f18fb2f094869a65d1",
        ),
        (
            [0x1e38000a, 0x0b0a012b, 0xd503201f, 0x885f7e8c],
            "c5a78f17fb2286d8a75cb3b34fd0b539dc8446ade05b6ca14433a5ad7e74f33e",
        ),
    ];
    let (off, _, r) = reader;
    let i = (off / 4) as usize;
    if i < 4
        || f.words.get(i - 4..i - 1)
            != Some(&[0x54000080, 0x91080000 | (r << 5), 0xaa0003e1 | (r << 16)])
        || f.words.get(i + 1) != Some(&0x52a84e08)
    {
        return None;
    }
    let actor = module
        .locate(CLOTH_ACTORS[0].0, &[CLOTH_ACTORS[0].1])
        .ok()?;
    let inline = module
        .locate(CLOTH_ACTORS[1].0, &[CLOTH_ACTORS[1].1])
        .ok()?;
    let outline = module
        .locate(CLOTH_ACTORS[2].0, &[CLOTH_ACTORS[2].1])
        .ok()?;
    if !f.uses(&["v31"]).ok()?.is_empty() {
        return None;
    }
    let te = module.text_end.max(0) as usize;
    let mut fades = [0i64; 3];
    for (idx, (words, fp)) in FADE_ACTORS.iter().enumerate() {
        let mut seq = [0u8; 16];
        for (k, w) in words.iter().enumerate() {
            seq[k * 4..(k + 1) * 4].copy_from_slice(&w.to_le_bytes());
        }
        let at = find_bytes(module.image, &seq, 0, te)?;
        if at % 4 != 0 {
            return None;
        }
        let at_i = at as i64;
        let pos = starts.partition_point(|&s| s <= at_i);
        let start = (pos > 0)
            .then(|| starts[pos - 1])
            .filter(|&s| s <= at_i && at_i < module.functions[&s])?;
        if find_bytes(module.image, &seq, at + 1, te).is_some() {
            return None;
        }
        if module.fingerprint(start).ok().as_deref() != Some(*fp) {
            return None;
        }
        fades[idx] = at as i64;
    }
    let text_word = |at: i64| -> Option<u32> {
        let o = usize::try_from(at).ok()?;
        let b = module.image.get(o..o.checked_add(4)?)?;
        Some(u32::from_le_bytes(b.try_into().unwrap()))
    };
    let address = |page_at: i64, load_at: i64, width: i64| -> Option<i64> {
        let page = text_word(page_at)?;
        let load = text_word(load_at)?;
        let disp = signed((((page >> 5) & 0x7ffff) << 2) | ((page >> 29) & 3), 21);
        Some((page_at & !0xfff) + disp * 4096 + (((load >> 10) & 0xfff) as i64) * width)
    };
    let [first, second, pre_actor] = fades;
    for (page, load, value) in [
        (actor + 0x43a4, actor + 0x43ac, 1.0f32 / 30.0f32),
        (outline + 0x750, outline + 0x758, 1.0f32 / 30.0f32),
        (first - 12, first - 8, 2.1f32),
        (second - 16, second - 8, 2.1f32),
        (pre_actor - 12, pre_actor - 8, 2.1f32),
        (pre_actor + 0x70, pre_actor + 0x74, 2.1f32),
    ] {
        let literal = address(page, load, 4)?;
        let lo = usize::try_from(literal).ok()?;
        if literal < module.text_end
            || module.image.get(lo..lo.checked_add(4)?) != Some(&value.to_le_bytes()[..])
        {
            return None;
        }
    }
    if text_word(reader2 - 16)? & 0x9f00001f != 0x90000008
        || text_word(reader2 - 4)? & 0xffc003ff != 0xf9400108
        || text_word(reader2 + 4)? != 0xf9400114
    {
        return None;
    }
    let mgr = address(reader2 - 16, reader2 - 4, 8)?;
    for (page, load) in [
        (first - 0x13c, first - 0x134),
        (second - 0x124, second - 0x11c),
        (pre_actor - 0x94, pre_actor - 0x8c),
    ] {
        if address(page, load, 8)? != mgr {
            return None;
        }
    }
    let (call_a, call_b) = (actor + 0x441c, outline + 0x788);
    let target_a = call_a + 4 * signed(text_word(call_a)? & 0x3ffffff, 26);
    let target_b = call_b + 4 * signed(text_word(call_b)? & 0x3ffffff, 26);
    if target_a != target_b {
        return None;
    }
    Some(
        [
            actor + 0x1e7c,
            inline + 0x698,
            call_a,
            call_b,
            target_a,
            first,
            second,
            pre_actor,
            pre_actor + 0x7c,
        ]
        .into_iter()
        .map(|at| at - f.start)
        .collect(),
    )
}

fn find_frame_step(module: &mut Image, f: &Function) -> Found6 {
    let (img, te) = (module.image, module.text_end);
    let text: Vec<u32> = f.text_words().collect();
    let mut starts: Vec<i64> = module.functions.keys().copied().collect();
    starts.sort();
    let fn_of = |addr: i64| -> Option<i64> {
        let pos = starts.partition_point(|&s| s <= addr);
        if pos >= 1 {
            let s = starts[pos - 1];
            if s <= addr && addr < module.functions[&s] {
                return Some(s);
            }
        }
        None
    };
    let bl_target = |at: i64, w: u32| at + signed(w & 0x3ffffff, 26) * 4;

    // 1 & 2. read1 (this anchor, the one caller of nn::oe::TryPopNotificationMessage) and step (its direct bl target).
    let mut r1_hits = Vec::new();
    for i in 0..f.words.len().saturating_sub(1) {
        let (w_bl, w_ld) = (f.words[i], f.words[i + 1]);
        if w_bl & 0xfc000000 != 0x94000000 || w_ld & 0xfffffc1f != 0xbd425000 {
            continue;
        }
        let r = (w_ld >> 5) & 31;
        let pre = &f.words[i.saturating_sub(4)..i];
        if !pre.contains(&(0x91080000 | (r << 5))) || !pre.contains(&(0xaa0003e1 | (r << 16))) {
            continue;
        }
        let step_start = bl_target(f.start + 4 * i as i64, w_bl);
        r1_hits.push((step_start, check_reader(module, f, 4 * (i as i64 + 1))?));
    }
    if r1_hits.len() != 1 {
        return Err(MatchError(format!(
            "{} step-call + fps-reader sites in {} (need one)",
            r1_hits.len(),
            hx(f.start)
        )));
    }
    let (step_start, read1_info) = r1_hits[0];
    let step_info = parse_step(module, step_start)?;

    // 3. read2: the one other ldr s0,[xR,#0x250] + 60.0 / float(fps) * 0.5 site in main.
    let mut r2_hits = Vec::new();
    for cvt_addr in find_word(img, te, 0x5e21d800) {
        // scvtf s0,s0
        let Some(s) = fn_of(cvt_addr) else { continue };
        if s == f.start {
            continue;
        }
        let cvt_i = cvt_addr / 4;
        let mut sf = None;
        for j in (s / 4).max(cvt_i - 15)..cvt_i {
            if text[j as usize] & 0xfffffc1f != 0xbd425000 {
                continue;
            }
            let sfn = sf.get_or_insert_with(|| module.function(s, Vec::new()));
            let Ok(info) = check_reader(module, sfn, 4 * j - s) else {
                continue;
            };
            if info.1 == cvt_addr - s {
                r2_hits.push((s, info));
            }
        }
    }
    if r2_hits.len() != 1 {
        return Err(MatchError(format!(
            "{} second fps-reader sites in main (need one)",
            r2_hits.len()
        )));
    }
    let (read2_start, read2_info) = r2_hits[0];

    // 4. D-pad menu fade: unique 5-instruction pattern; base register (x24 on 1.4.3, x25 on 1.4.2) and destination (s10 / s9) are read from the code.
    let mut fade_hits = Vec::new();
    for and_addr in find_word(img, te, 0x121c6d08) {
        // and w8,w8,#0xfffffff0
        let i = and_addr / 4 - 3;
        if i < 0 || i + 5 > text.len() as i64 {
            continue;
        }
        let iu = i as usize;
        if text[iu] != 0x1e202008
            || text[iu + 1] & 0xffffffe0 != 0x1f080400
            || text[iu + 2] & 0xfffffc1f != 0x79402808
        {
            continue;
        }
        let (base, dst) = ((text[iu + 2] >> 5) & 31, text[iu + 1] & 31);
        if base == 8 || base == 31 || text[iu + 4] != (0x79002808 | (base << 5)) {
            continue;
        }
        let Some(s) = fn_of(4 * i) else { continue };
        if 4 * (i + 5) > module.functions[&s] {
            continue;
        }
        let fade_fn = module.function(s, Vec::new());
        let rel_i = ((4 * i - s) / 4) as usize;
        let fw = &fade_fn.words;
        if !fw[rel_i.saturating_sub(8)..rel_i].contains(&(0xbc5e0001 | (base << 5))) {
            continue;
        }
        if !fw[(rel_i + 5).min(fw.len())..fw.len().min(rel_i + 24)]
            .contains(&(0xbc1e0000 | (base << 5) | dst))
        {
            continue;
        }
        if fade_fn.branch_targets().contains(&(4 * i + 4)) {
            continue;
        }
        fade_hits.push((s, (4 * i - s, base, dst)));
    }
    if fade_hits.len() != 1 {
        return Err(MatchError(format!(
            "{} D-pad menu fade sites in main (need one)",
            fade_hits.len()
        )));
    }
    let (fade_start, fade_info) = fade_hits[0];

    // 5. Swapchain argument: unique 20-byte triple-buffer setter (2 vs 3 buffers) and its one direct caller.
    let mut setters = Vec::new();
    for &(s, e) in &module.function_list {
        if e - s != 20 {
            continue;
        }
        let i = (s / 4) as usize;
        if text[i] != 0x7200003f
            || text[i + 1] & 0xffffffe0 != 0x52800040
            || text[i + 4] != 0xd65f03c0
        {
            continue;
        }
        let t = text[i + 1] & 31;
        if text[i + 2] == (0x1a800400 | (t << 16) | (t << 5) | t)
            && text[i + 3] & 0xffc003ff == (0x39000000 | t)
        {
            let buf_off = (text[i + 3] >> 10) & 0xfff;
            if buf_off > 0 {
                setters.push((s, buf_off));
            }
        }
    }
    if setters.len() != 1 {
        return Err(MatchError(format!(
            "{} triple-buffer setters in main (need one)",
            setters.len()
        )));
    }
    let (setter_start, buf_off) = setters[0];
    let mut swap_hits = Vec::new();
    for (i, &w) in text.iter().enumerate() {
        if w & 0xfc000000 != 0x94000000 {
            continue;
        }
        let at = 4 * i as i64;
        if bl_target(at, w) != setter_start {
            continue;
        }
        let Some(s) = fn_of(at) else { continue };
        if at - 4 < s {
            continue;
        }
        let prev = text[i - 1];
        if prev & 0xfffffc1f != 0x3940a001 || ((prev >> 5) & 31) == 16 {
            continue;
        }
        // Confirm setPresentInterval (reading [x0, buf_off - 1]) is called right after.
        let mut iv_ok = false;
        for k in i + 1..((module.functions[&s] / 4) as usize).min(i + 5) {
            if text[k] & 0xfc000000 != 0x94000000 {
                continue;
            }
            let t2 = bl_target(4 * k as i64, text[k]);
            if module.functions.contains_key(&t2)
                && text[(t2 / 4) as usize] & 0xfffffc00 == (0x39400000 | ((buf_off - 1) << 10))
            {
                iv_ok = true;
                break;
            }
        }
        if iv_ok {
            swap_hits.push((s, (at - 4 - s, prev)));
        }
    }
    if swap_hits.len() != 1 {
        return Err(MatchError(format!(
            "{} swapchain argument callers in main (need one)",
            swap_hits.len()
        )));
    }
    let (swap_start, swap_info) = swap_hits[0];

    // 6. View render size + dynamic resolution multiplier inside the same unwind function.
    const VIEW_PAT: [u8; 20] = [
        0x08, 0xd0, 0xa8, 0x52, 0x40, 0x08, 0x25, 0x1e, 0x61, 0x08, 0x24, 0x1e, 0x04, 0x01, 0x27,
        0x1e, 0x06, 0x10, 0x24, 0x1e,
    ];
    let (mut view_hits, mut pos) = (Vec::new(), 0usize);
    while let Some(at) = find_bytes(img, &VIEW_PAT, pos, te.max(0) as usize) {
        if at % 4 == 0 {
            view_hits.push(at as i64);
        }
        pos = at + 4;
    }
    if view_hits.len() != 1 {
        return Err(MatchError(format!(
            "{} view render size sites in main (need one)",
            view_hits.len()
        )));
    }
    let view_addr = view_hits[0];
    let view_start = match fn_of(view_addr) {
        Some(vs) if view_addr + 0x18 <= module.functions[&vs] => vs,
        _ => {
            return Err(MatchError(format!(
                "view render size at {} is not inside a verified unwind function",
                hx(view_addr)
            )));
        }
    };
    let view_fn = module.function(view_start, Vec::new());
    if view_fn
        .branch_targets()
        .iter()
        .any(|&t| view_addr < t && t < view_addr + 0x10)
    {
        return Err(MatchError(format!(
            "branch lands inside view render size block at {}",
            hx(view_addr)
        )));
    }
    if !overwrites_reg(module, view_addr + 0x14, &["x8", "w8"])? {
        return Err(MatchError(format!(
            "w8 is not overwritten after view render size at {}",
            hx(view_addr)
        )));
    }
    if !view_fn.uses(&["v7", "v16"])?.is_empty() {
        return Err(MatchError(format!(
            "view render size at {} uses stub registers v7/v16",
            hx(view_start)
        )));
    }
    let mut dyn_hits = Vec::new();
    let vw = &view_fn.words;
    for j in 0..vw.len().saturating_sub(3) {
        if vw[j..j + 3] != [0xbd402906, 0x1e2608a5, 0x1e260884] {
            continue;
        }
        let wb = vw[j + 3];
        if wb & 0xfc000000 != 0x14000000 {
            continue;
        }
        let target = bl_target(view_start + 4 * (j as i64 + 3), wb);
        if view_start <= target
            && target < view_fn.end
            && overwrites_reg(module, target, &["x8", "w8"])?
        {
            dyn_hits.push(4 * j as i64);
        }
    }
    if dyn_hits.len() != 1 {
        return Err(MatchError(format!(
            "{} dynamic-resolution sites in view render size at {} (need one)",
            dyn_hits.len(),
            hx(view_start)
        )));
    }
    let view_info = (view_addr - view_start, dyn_hits[0]);

    let (r1, r2) = (read1_info, read2_info);
    let mut values = vec![
        ("step", vec![step_info.0, step_info.1]),
        ("read1", vec![r1.0, r1.1, r1.2 as i64]),
        ("read2", vec![r2.0, r2.1, r2.2 as i64]),
        (
            "fade",
            vec![fade_info.0, fade_info.1 as i64, fade_info.2 as i64],
        ),
        ("swap", vec![swap_info.0, swap_info.1 as i64]),
        ("view", vec![view_info.0, view_info.1]),
    ];
    if let Some(var) = variable_sites(module, f, r1, read2_start + r2.0, &starts) {
        values.push(("variable", var));
    }
    Ok(Found {
        values,
        others: vec![
            ("frame step", step_start),
            ("game step reader 2", read2_start),
            ("menu fade", fade_start),
            ("swapchain argument", swap_start),
            ("view render size", view_start),
        ],
    })
}

const B1: [u32; 16] = [
    0xbd400200, // ldr s0,[x16]           target fps
    0x1e202008, // fcmp s0,#0.0
    0x54000640, // b.eq off (+50)        target 0: original path
    0xb9402202, // ldr w2,[x16,#0x20]     step in vsyncs
    0x340001a2, // cbz w2,elapsed (+13)   not decided yet: by the measured frame time
    0x1e230041, // ucvtf s1,w2
    0x1e27d003, // fmov s3,#30.0
    0x1e211872, // fdiv s18,s3,s1
    0x1e322a52, // fadd s18,s18,s18       fps = 60 / step
    0xbd002412, // str s18,[x0,#0x24]     float fps
    0x52800785, // mov w5,#60
    0x1ac208a5, // udiv w5,w5,w2
    0xb9005005, // str w5,[x0,#0x50]      integer fps
    0xf9401a04, // ldr x4,[x16,#0x30]
    0x8b224084, // add x4,x4,w2,uxtw
    0xf9001a04, // str x4,[x16,#0x30]     vsyncs stepped
];
const B2: [u32; 34] = [
    0xf9406c22, // elapsed: ldr x2,[x1,#0xd8]  last frame time in 19.2 MHz ticks
    0x9e630041, // ucvtf d1,x2
    0x529f0003, // mov w3,#0xf800
    0x72a02483, // movk w3,#0x124,lsl #16 (19,200,000)
    0x1e630062, // ucvtf d2,w3
    0x1e621821, // fdiv d1,d1,d2          elapsed seconds
    0xb9400604, // ldr w4,[x16,#4]        movie flag
    0x1e27d003, // fmov s3,#30.0
    0x7100009f, // cmp w4,#0
    0x1e201c60, // fcsel s0,s3,s0,ne      cap = movie ? 30 : target
    0x1e22c000, // fcvt d0,s0
    0x1e6e1003, // fmov d3,#1.0
    0x1e601864, // fdiv d4,d3,d0          shortest step 1 / cap
    0x1e65d005, // fmov d5,#15.0
    0x1e651865, // fdiv d5,d3,d5          longest step 1 / 15
    0xfd400606, // ldr d6,[x16,#8]        lead
    0x1e663827, // fsub d7,d1,d6
    0x1e6448e7, // fmax d7,d7,d4
    0x1e6558e7, // fmin d7,d7,d5          step = clamp(elapsed - lead)
    0x1e6728c6, // fadd d6,d6,d7
    0x1e6138c6, // fsub d6,d6,d1          lead += step - elapsed
    0x2f00e410, // movi d16,#0
    0x1e7048c6, // fmax d6,d6,d16
    0x1e6a1011, // fmov d17,#0.25
    0x1e7158c6, // fmin d6,d6,d17         lead in [0, 0.25]
    0xfd000606, // str d6,[x16,#8]
    0x1e671872, // fdiv d18,d3,d7         fps = 1 / step
    0x1e624252, // fcvt s18,d18
    0xbd002412, // str s18,[x0,#0x24]     float fps
    0x1e380245, // fcvtzs w5,s18
    0xb9005005, // str w5,[x0,#0x50]      integer fps
    0xfd400e13, // ldr d19,[x16,#0x18]
    0x1e672a73, // fadd d19,d19,d7
    0xfd000e13, // str d19,[x16,#0x18]    game seconds stepped
];
const B4: [u32; 9] = [
    0xbd401106, // ldr s6,[x8,#0x10]   render scale
    0x1e250840, // fmul s0,s2,s5       (original)
    0x1e240861, // fmul s1,s3,s4       (original)
    0x1e2020c8, // fcmp s6,#0.0
    0x5400006d, // b.le skip (+12)     not set
    0x1e260800, // fmul s0,s0,s6
    0x1e260821, // fmul s1,s1,s6
    0x52a8d008, // skip: mov w8,#0x46800000 (original)
    0x1e270104, // fmov s4,w8          (original)
];
const B5: [u32; 7] = [
    0xbd401107, // ldr s7,[x8,#0x10]
    0x1e2e1010, // fmov s16,#1.0
    0x1e3020e0, // fcmp s7,s16
    0x54000080, // b.eq done (+16)     scale 1: the game's dynamic resolution
    0x1e2020e8, // fcmp s7,#0.0
    0x5400004d, // b.le done (+8)      not set
    0x1e204206, // fmov s6,s16         a fixed scale: no dynamic multiplier
];

/// `ctx.others[label]` of the anchored rule (all five are there once it matched)
fn other(ctx: &StubCtx, label: &str) -> Res<i64> {
    ctx.other(label)
        .ok_or_else(|| Fail::new(format!("KeyError: {}", crate::matching::py_repr(label))))
}

/// `ctx.found[key]` as n values
fn found<const N: usize>(ctx: &StubCtx, key: &str) -> Res<[i64; N]> {
    let v = ctx.found_get(key)?;
    <[i64; N]>::try_from(v).map_err(|_| Fail::new("ValueError: wrong number of values to unpack"))
}

fn variable_step(ctx: &mut StubCtx, reader: [i64; 3], sites: &[i64]) -> Res<()> {
    let [off, _, r] = reader;
    let r = r as u32;
    let join = ctx.base + off;
    let decision = join - 16;
    ctx.site(decision, "80000054")?; // b.eq join, over the optional setter
    let legacy = ctx.here();
    ctx.emit(0xf901861f); // str xzr,[x16,#0x308]
    ctx.emit(0xa8c147f0); // ldp x16,x17,[sp],#16
    ctx.emit(0x54000041); // b.ne +8
    let w = b(ctx.here(), join)?;
    ctx.emit(w);
    let w = b(ctx.here(), decision + 4)?;
    ctx.emit(w);
    let start = ctx.here();
    ctx.emit(stp_pre(16, 17, 31, -16));
    let w = asm::adrp(16, ctx.here(), ctx.state)?;
    ctx.emit(w);
    ctx.emit(0xb9400211);
    let w = cbnzw(17, ctx.here(), legacy)? ^ 0x01000000;
    ctx.emit(w);
    ctx.emit(0xb9400611);
    let w = cbnzw(17, ctx.here(), legacy)?;
    ctx.emit(w);
    ctx.emit(0xf9418211);
    let w = cbnzw(17, ctx.here(), legacy)? ^ 0x01000000;
    ctx.emit(w);
    for w in [
        0x1e270220u32,
        0xd360fe28,
        0xb9430a11,
        0x4a510631,
        0x12000231,
        0x0b080631,
        0x1e260008,
        0xaa088231,
        0xf9018611,
        0x1e27d01f,
        0x1e201bff,
        0xbd02241f | (r << 5),
        0x1e3803f1,
        0xb9025011 | (r << 5),
        0x1e22c000,
        0x1e67d01f,
        0x1e7f1800,
        0xfd400e1f,
        0x1e602be0,
        0xfd000e00,
        0xa8c147f0,
    ] {
        ctx.emit(w);
    }
    let w = b(ctx.here(), join)?;
    ctx.emit(w);
    let w = b(decision, start)?;
    ctx.put(
        decision,
        &[w],
        "latch measured game time once before the two frame-step readers",
    );

    if sites.len() != 9 {
        return Err(Fail::new("ValueError: wrong number of variable sites"));
    }
    let inline_a = ctx.base + sites[0];
    let inline_b = ctx.base + sites[1];
    let call_a = ctx.base + sites[2];
    let call_b = ctx.base + sites[3];
    let callee = ctx.base + sites[4];
    let fades = [
        ctx.base + sites[5],
        ctx.base + sites[6],
        ctx.base + sites[7],
        ctx.base + sites[8],
    ];
    for (site, mul, seconds, ratio, store) in [
        (
            inline_a,
            0x1e200940u32,
            0x1e3f0800u32,
            0x1e3f095fu32,
            0xbd0367ffu32,
        ),
        (inline_b, 0x1e210801, 0x1e3f0821, 0x1e3f081f, 0xbd0117ff),
    ] {
        ctx.site(site, &word_hex(mul))?;
        let start = ctx.here();
        let w = asm::adrp(8, ctx.here(), ctx.state)?;
        ctx.emit(w);
        for w in [
            0xb9430d08, 0x340000a8, 0x1e27011f, seconds, ratio, store, mul,
        ] {
            ctx.emit(w);
        }
        let w = b(ctx.here(), site + 4)?;
        ctx.emit(w);
        let w = b(site, start)?;
        ctx.put(
            site,
            &[w],
            "advance the inline cloth and hair clock by the latched interval",
        );
    }
    let start = ctx.here();
    let w = asm::adrp(8, ctx.here(), ctx.state)?;
    ctx.emit(w);
    for w in [
        0xb9430d08u32,
        0x34000088,
        0x1e270104,
        0x1e240842,
        0x1e240863,
    ] {
        ctx.emit(w);
    }
    let w = b(ctx.here(), callee)?;
    ctx.emit(w);
    for site in [call_a, call_b] {
        let orig = bl(site, callee)?;
        ctx.site(site, &word_hex(orig))?;
        let w = bl(site, start)?;
        ctx.put(
            site,
            &[w],
            "advance only the explicit actor animation clock by the latched interval",
        );
    }
    for (site, rd) in fades.into_iter().zip([8u32, 8, 10, 10]) {
        let convert = 0x1e380000 | rd;
        ctx.site(site, &word_hex(convert))?;
        let start = ctx.here();
        let w = asm::adrp(16, ctx.here(), ctx.state)?;
        ctx.emit(w);
        for w in [
            0xf9418610u32,
            0xd360fe11,
            0x34000151,
            0x1e27023f,
            0x1e3f181f,
            0x1e3803e0 | rd,
            0x53017e11,
            0x0a000210 | (rd << 16),
            0x12000210,
            0x1b114000 | (rd << 5) | rd,
            0x13017c00 | (rd << 5) | rd,
        ] {
            ctx.emit(w);
        }
        let w = b(ctx.here(), site + 4)?;
        ctx.emit(w);
        ctx.emit(convert);
        let w = b(ctx.here(), site + 4)?;
        ctx.emit(w);
        let w = b(site, start)?;
        ctx.put(
            site,
            &[w],
            "advance the integer fade across elapsed clock ticks",
        );
    }
    ctx.add_capability("FRAME_STEP_VARIABLE");
    Ok(())
}

/// Assemble the frame-step and render-scale stubs at the six verified functions (ctx.base = read1, ctx.others = the other five, ctx.found = function-relative sites and registers)
fn stub(ctx: &mut StubCtx) -> Res<()> {
    let st = ctx.state;
    let (step, read1, read2, fade, swap, view) = (
        other(ctx, "frame step")?,
        ctx.base,
        other(ctx, "game step reader 2")?,
        other(ctx, "menu fade")?,
        other(ctx, "swapchain argument")?,
        other(ctx, "view render size")?,
    );
    let [step_off, epilogue_off] = found::<2>(ctx, "step")?;
    if let Ok(var) = ctx.found_get("variable").map(|v| v.to_vec()) {
        let r1 = found::<3>(ctx, "read1")?;
        variable_step(ctx, r1, &var)?;
    }
    // frame step (replaces ldrb w9,[x0,#0x58], the first instruction after the prologue)
    ctx.site(step + step_off, "09604139")?;
    let start = ctx.here();
    let w = asm::adrp(16, ctx.here(), st)?;
    ctx.emit(w);
    for w in B1 {
        ctx.emit(w);
    }
    let w = b(ctx.here(), step + epilogue_off)?; // the original epilogue
    ctx.emit(w);
    for w in B2 {
        ctx.emit(w);
    }
    let w = b(ctx.here(), step + epilogue_off)?; // the original epilogue
    ctx.emit(w);
    ctx.emit(0x39416009);
    let w = b(ctx.here(), step + step_off + 4)?; // off: ldrb w9,[x0,#0x58]; back
    ctx.emit(w);
    let w = b(step + step_off, start)?;
    ctx.put(step + step_off, &[w], "frame step from the host in whole vsyncs, by elapsed time until it has decided one (state page target fps; 0 = original interval logic)");
    // the two readers of the integer fps: float fps when on; the scvtf a few instructions later moves into the stub (s0 is not touched in between)
    let [r1_off, r1_cvt, r1] = found::<3>(ctx, "read1")?;
    let [r2_off, r2_cvt, r2] = found::<3>(ctx, "read2")?;
    for (site, cvt, r) in [
        (read1 + r1_off, read1 + r1_cvt, r1 as u32),
        (read2 + r2_off, read2 + r2_cvt, r2 as u32),
    ] {
        ctx.site(site, &word_hex(0xbd425000 | r << 5))?;
        ctx.site(cvt, "00d8215e")?;
        let start = ctx.here();
        ctx.emit(stp_pre(16, 17, 31, -16));
        let w = asm::adrp(16, ctx.here(), st)?;
        ctx.emit(w);
        for w in [
            0xb9400211u32,       // ldr w17,[x16]
            0x34000071,          // cbz w17,off (+12)
            0xbd422400 | r << 5, // ldr s0,[xR,#0x224]  float fps
            0x14000003,          // b done (+12)
            0xbd425000 | r << 5, // off: ldr s0,[xR,#0x250]  integer fps
            0x5e21d800,          // scvtf s0,s0
            0xa8c147f0,          // done: ldp x16,x17,[sp],#16
        ] {
            ctx.emit(w);
        }
        let w = b(ctx.here(), site + 4)?;
        ctx.emit(w);
        let w = b(site, start)?;
        ctx.put(
            site,
            &[w],
            "game step reads the float fps (original integer fps and scvtf when off)",
        );
        ctx.put(cvt, &[NOP], "scvtf moved into the stub at the load");
    }
    // D-pad menu fade (w8 is overwritten right after the site; base and dst vary by build: x24/s10 on 1.4.3, x25/s9 on 1.4.2)
    let [fade_off, fade_base, fade_dst] = found::<3>(ctx, "fade")?;
    let (fade_base, fade_dst) = (fade_base as u32, fade_dst as u32);
    let fmadd = 0x1f080400 | fade_dst;
    ctx.site(
        fade + fade_off,
        &(String::from("0820201e") + &word_hex(fmadd)),
    )?;
    let start = ctx.here();
    let w = asm::adrp(8, ctx.here(), st)?;
    ctx.emit(w);
    for w in [
        0xb9400108u32,
        0x340001a8, // ldr w8,[x8]; cbz w8,off (+52)
        0x1e202028,
        0x54000101, // fcmp s1,#0.0; b.ne go
        0x785fa008 | fade_base << 5,
        0x7100151f,
        0x540000a1, // ldurh w8,[x<base>,#-6]; cmp w8,#5; b.ne go
        0x785f8008 | fade_base << 5,
        0x7100151f,
        0x54000041, // ldurh w8,[x<base>,#-8]; cmp w8,#5; b.ne go
        0x1e2e1008, // fmov s8,#1.0
        fmadd,
        0x1e202008,
        0x14000003, // go: fmadd s<dst>,s0,s8,s1; fcmp s0,#0.0; b end
        0x1e202008,
        fmadd, // off: the original fcmp s0,#0.0; fmadd s<dst>,s0,s8,s1
    ] {
        ctx.emit(w);
    }
    let w = b(ctx.here(), fade + fade_off + 8)?;
    ctx.emit(w);
    let w = b(fade + fade_off, start)?;
    ctx.put(
        fade + fade_off,
        &[w, NOP],
        "D-pad menu fade starts at full rate under fractional steps (FPSLocker)",
    );
    // swapchain argument (x16 is dead before the bl that follows)
    let [swap_off, swap_word] = found::<2>(ctx, "swap")?;
    let swap_word = swap_word as u32;
    ctx.site(swap + swap_off, &word_hex(swap_word))?;
    let start = ctx.here();
    let w = asm::adrp(16, ctx.here(), st)?;
    ctx.emit(w);
    // ldr w16,[x16]; cbz w16,off; mov w1,#1; b end; off: original ldrb w1,[xR,#0x28]
    for w in [0xb9400210u32, 0x34000070, 0x52800021, 0x14000002, swap_word] {
        ctx.emit(w);
    }
    let w = b(ctx.here(), swap + swap_off + 4)?;
    ctx.emit(w);
    let w = b(swap + swap_off, start)?;
    ctx.put(
        swap + swap_off,
        &[w],
        "swapchain argument 1 when on (FPSLocker)",
    );
    // Render scale (state +0x10, float written by the loader: DM_RENDER_SCALE, 1.0 by default). view sizes each view: screen size x the view's scale (5/6 for the scene: 1600x896
    // docked) x the dynamic-resolution multiplier, clamped to 8..16384 and floored to the view's alignment. The stub multiplies both extents by the factor (s6, w8 and the flags are dead
    // at view_off: s6 is set to 8.0 right after); any factor but 1.0 also replaces the dynamic multiplier (dyn_off) with 1, so the size is fixed. 1.0 = bit-exact original
    let [view_off, dyn_off] = found::<2>(ctx, "view")?;
    ctx.site(view + view_off, "08d0a8524008251e6108241e0401271e")?;
    ctx.site(view + dyn_off, "062940bd")?;
    let start = ctx.here();
    let w = asm::adrp(8, ctx.here(), st)?;
    ctx.emit(w);
    for w in B4 {
        ctx.emit(w);
    }
    let w = b(ctx.here(), view + view_off + 0x10)?;
    ctx.emit(w);
    let w = b(view + view_off, start)?;
    ctx.put(
        view + view_off,
        &[w],
        "view render size x the host render scale (1.0 = original)",
    );
    ctx.render_scale = 1;
    let start = ctx.here();
    ctx.emit(0xbd402906); // ldr s6,[x8,#0x28] (original: the dynamic multiplier); x8 is dead after it
    let w = asm::adrp(8, ctx.here(), st)?;
    ctx.emit(w);
    for w in B5 {
        ctx.emit(w);
    }
    let w = b(ctx.here(), view + dyn_off + 4)?;
    ctx.emit(w);
    let w = b(view + dyn_off, start)?;
    ctx.put(
        view + dyn_off,
        &[w],
        "dynamic resolution only at render scale 1.0",
    );
    Ok(())
}
