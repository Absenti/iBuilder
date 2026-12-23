//! Valkyria Chronicles 4 (01005C600AC68000): `MATCH_FRAME_STEP` of `dm/games/01005C600AC68000/patches.py`.

use crate::Res;
use crate::matching::{Image, MatchError};
use crate::stubs::{Found, RulePort, StubCtx};
use crate::stubs_games::GamePort;
use ibuilder_a64::asm::{self, b, bl, ldrx};

pub static PORT: GamePort = GamePort {
    profile: "01005C600AC68000",
    digest: "5f06d0f2b818103a",
    frame_step: &[],
    stubs: &[],
    match_frame_step: &[(
        "main",
        &[RulePort {
            stub: frame_step,
            find: None,
            locate: Some(locate_fenrir_frame_step),
        }],
    )],
    match_stubs: &[],
};

fn rd_u32(img: &[u8], off: i64) -> Option<u32> {
    let o = usize::try_from(off).ok()?;
    let b = img.get(o..o.checked_add(4)?)?;
    Some(u32::from_le_bytes(b.try_into().unwrap()))
}

fn bl_target(img: &[u8], pc: i64) -> Option<i64> {
    let w = rd_u32(img, pc)?;
    if (w & 0xfc000000) != 0x94000000 {
        return None;
    }
    let mut imm = (w & 0x3ffffff) as i64;
    if imm & (1 << 25) != 0 {
        imm -= 1 << 26;
    }
    Some(pc + imm * 4)
}

fn signed21(w: u32) -> i64 {
    let v = ((((w >> 5) & 0x7ffff) << 2) | ((w >> 29) & 3)) as i64;
    if v & (1 << 20) != 0 { v - (1 << 21) } else { v }
}

fn adrp_ldr64_got(img: &[u8], pc_adrp: i64, pc_ldr: i64) -> Option<i64> {
    let w0 = rd_u32(img, pc_adrp)?;
    let w1 = rd_u32(img, pc_ldr)?;
    if (w0 & 0x9f000000) != 0x90000000 || (w1 & 0xffc00000) != 0xf9400000 {
        return None;
    }
    let rd = w0 & 31;
    if ((w1 >> 5) & 31) != rd {
        return None;
    }
    Some((pc_adrp & !0xfff) + (signed21(w0) << 12) + (((w1 >> 10) & 0xfff) as i64) * 8)
}

fn locate_fenrir_frame_step(module: &mut Image) -> Result<(i64, Found), MatchError> {
    let img = module.image;
    let te = (module.text_end.max(0) as usize).min(img.len());
    let mut starts: Vec<i64> = module.function_list.iter().map(|&(s, _)| s).collect();
    starts.sort_unstable();

    let fn_of = |addr: i64| -> Option<i64> {
        let i = starts.partition_point(|&s| s <= addr);
        if i == 0 {
            return None;
        }
        let s = starts[i - 1];
        (addr < module.functions[&s]).then_some(s)
    };

    // 1. `interval storage`: unique `str w19, [x8, #0x34]; str s0, [x8, #0x38]` inside a small leaf-setter.
    let pat_store: [u8; 8] = [0x13, 0x35, 0x00, 0xb9, 0x00, 0x39, 0x00, 0xbd];
    let mut st_hits = Vec::new();
    let mut pos = 0usize;
    while pos + pat_store.len() <= te {
        let Some(rel) = img[pos..te]
            .windows(pat_store.len())
            .position(|w| w == pat_store)
        else {
            break;
        };
        let idx = pos + rel;
        st_hits.push(idx as i64);
        pos = idx + 4;
    }
    if st_hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 Fenrir interval storage site, found {}",
            st_hits.len()
        )));
    }
    let Some(write_interval) = fn_of(st_hits[0]) else {
        return Err(MatchError(
            "Fenrir interval storage structure mismatch".into(),
        ));
    };
    if st_hits[0] - write_interval != 0x24 {
        return Err(MatchError(
            "Fenrir interval storage structure mismatch".into(),
        ));
    }
    if rd_u32(img, write_interval + 0x18).is_none_or(|w| (w & 0x9f00001f) != 0x90000008) {
        return Err(MatchError(
            "Fenrir interval storage missing adrp x8 at +0x18".into(),
        ));
    }

    // 2. `interval setter`: unique caller of `interval storage` starting with `str x19...; bl write_interval; ucvtf s0, w19`.
    let setter_cands: Vec<i64> = module
        .function_list
        .iter()
        .filter_map(|&(s, e)| {
            if !(0x40..=0x100).contains(&(e - s)) {
                return None;
            }
            let w_bl = rd_u32(img, s + 0x10)?;
            let w_ucvtf = rd_u32(img, s + 0x14)?;
            ((w_bl & 0xfc000000) == 0x94000000
                && bl_target(img, s + 0x10) == Some(write_interval)
                && w_ucvtf == 0x1e230260)
                .then_some(s)
        })
        .collect();
    if setter_cands.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 Fenrir interval setter, found {}",
            setter_cands.len()
        )));
    }
    let set_interval = setter_cands[0];
    let (Some(got_mult), Some(got_base), Some(got_scaled)) = (
        adrp_ldr64_got(img, set_interval + 0x18, set_interval + 0x1c),
        adrp_ldr64_got(img, set_interval + 0x20, set_interval + 0x24),
        adrp_ldr64_got(img, set_interval + 0x2c, set_interval + 0x30),
    ) else {
        return Err(MatchError(
            "Fenrir interval setter GOT layout mismatch".into(),
        ));
    };

    // 3. `step setter`: unique function writing both `got_base` (`str s0, [x8]`) and `s0 * *got_mult` (`str s0, [x8]`) to `got_scaled`.
    let step_cands: Vec<i64> = module
        .function_list
        .iter()
        .filter_map(|&(s, e)| {
            if s == set_interval || !(0x20..=0x40).contains(&(e - s)) {
                return None;
            }
            (adrp_ldr64_got(img, s, s + 8) == Some(got_base)
                && adrp_ldr64_got(img, s + 4, s + 12) == Some(got_mult)
                && adrp_ldr64_got(img, s + 0x18, s + 0x1c) == Some(got_scaled)
                && rd_u32(img, s + 0x20) == Some(0x1e200820)
                && rd_u32(img, s + 0x24) == Some(0xbd000100))
            .then_some(s)
        })
        .collect();
    if step_cands.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 Fenrir step setter, found {}",
            step_cands.len()
        )));
    }
    let set_step = step_cands[0];

    // 4. Main frame loop: unique `cmp w20, #0; csinc w2, w20, wzr, ne` calling NVN present and returning 0.
    let pat_frame: [u8; 8] = [0x9f, 0x02, 0x00, 0x71, 0x82, 0x16, 0x9f, 0x1a];
    let mut frm_hits = Vec::new();
    let mut pos = 0usize;
    while pos + pat_frame.len() <= te {
        let Some(rel) = img[pos..te]
            .windows(pat_frame.len())
            .position(|w| w == pat_frame)
        else {
            break;
        };
        let idx = pos + rel;
        frm_hits.push(idx as i64);
        pos = idx + 4;
    }
    if frm_hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 Fenrir frame loop, found {}",
            frm_hits.len()
        )));
    }
    let Some(frame_fn) = fn_of(frm_hits[0]) else {
        return Err(MatchError(
            "Fenrir frame loop outside unwind function".into(),
        ));
    };
    let end = module.functions[&frame_fn];
    if rd_u32(img, end - 4) != Some(0xd65f03c0) {
        return Err(MatchError("Fenrir frame loop epilogue ret missing".into()));
    }
    Ok((
        frame_fn,
        Found {
            values: vec![("end_off", vec![end - 4 - frame_fn])],
            others: vec![
                ("interval setter", set_interval),
                ("step setter", set_step),
                ("interval storage", write_interval),
            ],
        },
    ))
}

fn frame_step(ctx: &mut StubCtx) -> Res<()> {
    let (Some(set_interval), Some(set_step), Some(write_interval)) = (
        ctx.other("interval setter"),
        ctx.other("step setter"),
        ctx.other("interval storage"),
    ) else {
        return Ok(());
    };
    let interval = ctx.address(write_interval + 0x18, Some(write_interval + 0x20))? + 0x34;
    let base_step_slot = ctx.address(set_step, Some(set_step + 8))?;
    let end = ctx.base + ctx.found_get("end_off")?[0];
    ctx.site(end, "c0035fd6")?; // ret
    ctx.step_max = 2;

    let start = ctx.here();
    let w = asm::adrp(16, ctx.here(), ctx.state)?;
    ctx.emit(w);
    for word in [0xb9402211u32, 0x35000051, 0xd65f03c0] {
        ctx.emit(word);
    }
    let w = asm::adrp(8, ctx.here(), interval)?;
    ctx.emit(w);
    for word in [
        0xb9400108u32 | ((((interval & 0xfff) / 4) as u32) << 10),
        0x51000509,
        0x7100053f,
        0x54000049,
        0xd65f03c0,
        0xf9401a09,
        0x8b314129,
        0xf9001a09,
        0x6b11011f,
        0x54000041,
        0xd65f03c0,
    ] {
        ctx.emit(word);
    }
    let w = asm::adrp(9, ctx.here(), base_step_slot)?;
    ctx.emit(w);
    ctx.emit(ldrx(9, 9, ((base_step_slot & 0xfff) / 8) as u32));
    for word in [
        0xbd400120u32,
        0x1e230221,
        0x1e230102,
        0x1e221821,
        0x1e210800,
        0xa9be7bfd,
        0x910003fd,
        0xbd0013e0,
        0x2a1103e0,
    ] {
        ctx.emit(word);
    }
    let w = bl(ctx.here(), set_interval)?;
    ctx.emit(w);
    ctx.emit(0xbd4013e0);
    let w = bl(ctx.here(), set_step)?;
    ctx.emit(w);
    for word in [0xa8c27bfdu32, 0x2a1f03e0, 0xd65f03c0] {
        ctx.emit(word);
    }
    let w = b(end, start)?;
    ctx.put(
        end,
        &[w],
        "Fenrir frame step: apply the next hold through its timing setters after presenting",
    );
    Ok(())
}
