//! The engine-wide stubs of `dm/tools/engine_patches.py`: its `MATCH_STUBS` (applied to every game's module of the named kind, `SDK_MATCH_STUBS` of `patch_nso.py`,
//! located by `nso_match.locate_stubs` with a plain line where nothing matches), and the shared rules profiles import into their own `MATCH_STUBS`.
//!
//! * REDengine 3 (The Witcher 3: Wild Hunt) clears its 256-bin luminance histogram SSBO with a compute shader and dispatches the atomic fill into the same SSBO with no
//!   `nvnCommandBufferBarrier` between them; Metal 4's concurrent compute encoder can overlap the two (GitHub issue #3048). 4.04's ClearBuffer (a standalone helper)
//!   tail-calls the game's own Barrier(0x21) wrapper; 3.7's eye adaptation (ClearBuffer and the barrier inlined) calls nvnCommandBufferBarrier(cmd, 0x21) before the fill.
//! * METAL GEAR SOLID: Peace Walker (Master Collection, Western and Japanese Program 1 profiles import it): its render thread handshake (kick_render / wait_render on two
//!   manual-clear events) is made to keep "+0x480 == 1 iff RenderThread is idle", and the kick is deferred past set_resolve.

use crate::matching::{Function, Image, MatchError};
use crate::stubs::{Found, RulePort, StubCtx};
use crate::stubs_games::{GamePort, word_hex};
use crate::{Fail, Res};
use ibuilder_a64::asm::{self, b, beq, bl, cbnzw, cmpr, ldrx, ldur, subi};

pub static PORT: GamePort = GamePort {
    profile: "engine_patches.py",
    digest: "8edf9688bc22d7bd",
    frame_step: &[],
    stubs: &[],
    match_frame_step: &[],
    match_stubs: &[(
        "main",
        &[
            RulePort {
                stub: idtech_adaptive_present,
                find: Some(find_idtech_adaptive_present),
                locate: None,
            },
            RulePort {
                stub: idtech_immediate_tick_scale,
                find: Some(find_idtech_immediate_tick_scale),
                locate: None,
            },
            RulePort {
                stub: gsys_model_cmd_pool_round,
                find: None,
                locate: None,
            },
            RulePort {
                stub: ktgl_batch_inflate_tasks,
                find: None,
                locate: None,
            },
            RulePort {
                stub: hal_basil_initialize_base_system_80,
                find: None,
                locate: None,
            },
            RulePort {
                stub: hal_basil_initialize_base_system_88,
                find: None,
                locate: None,
            },
            RulePort {
                stub: unity_wait_before_renderer_release,
                find: None,
                locate: None,
            },
            RulePort {
                stub: anvil_indirect_count_barrier,
                find: None,
                locate: None,
            },
            RulePort {
                stub: redengine_histogram_clear_barrier_404,
                find: None,
                locate: None,
            },
            RulePort {
                stub: redengine_histogram_clear_barrier_37,
                find: None,
                locate: None,
            },
        ],
    )],
};

/// 4.04: ClearBuffer's final `ret` (+0xb8) becomes `b Barrier0x21`, a 0-arg tail-call wrapper of nvnCommandBufferBarrier(cmd, 0x21)
fn redengine_histogram_clear_barrier_404(ctx: &mut StubCtx) -> Res<()> {
    let Some(barrier) = ctx.other("barrier") else {
        return Ok(());
    };
    ctx.site(ctx.base + 0xac, "f44f43a9fe5742a9ff030191c0035fd6")?;
    ctx.site(barrier + 0x0c, "2104805200010191")?;
    ctx.site(barrier + 0x1c, "020140f9fe0741f840001fd6")?;
    let ret_off = ctx.base + 0xb8;
    let w = b(ret_off, barrier)?;
    ctx.put(
        ret_off,
        &[w],
        "REDengine 3 ClearBuffer: tail-call nvnCommandBufferBarrier(0x21) after compute clear",
    );
    Ok(())
}

/// 3.7: the fill's call (+0x6f4) goes through a trampoline that calls nvnCommandBufferBarrier(cmd, 0x21) first, with the command-buffer lookup the game uses after
/// the fill (+0x798..+0x7cc), then makes the original call with its arguments and return address
fn redengine_histogram_clear_barrier_37(ctx: &mut StubCtx) -> Res<()> {
    let base = ctx.base;
    let fill_call = base + 0x6f4;
    ctx.site(
        base + 0x6dc,
        "00555af9080040f9083540f9e1031b2ae2030032e303003200013fd6",
    )?;
    ctx.site(
        base + 0x798,
        "09e386522900a0720a5e8452096969b8290500512821aa9b096c9e52c90ea072086969f800010191",
    )?;
    ctx.site(base + 0x7c8, "2104805200013fd6")?;
    let device_state = ctx.address(base + 0x708, None)?;
    let barrier = ctx.address(base + 0x7c0, None)?;
    let start = ctx.here();

    ctx.emit(asm::stp_pre(0, 1, 31, -0x30));
    ctx.emit(asm::stp(2, 3, 31, 0x10));
    ctx.emit(asm::stp(8, 30, 31, 0x20));

    // The same current-command-buffer lookup the game uses after the fill.
    let w = asm::adrp(8, ctx.here(), device_state)?;
    ctx.emit(w);
    ctx.emit(asm::ldrx(8, 8, ((device_state & 0xFFF) / 8) as u32));
    for word in [
        0x5286E309u32, // mov w9, #0x3718
        0x72A00029,    // movk w9, #1, lsl #16
        0x52845E0A,    // mov w10, #0x22f0
        0xB8696909,    // ldr w9, [x8, x9]
        0x51000529,    // sub w9, w9, #1
        0x9BAA2128,    // umaddl x8, w9, w10, x8
        0x529E6C09,    // mov w9, #0xf360
        0x72A00EC9,    // movk w9, #0x76, lsl #16
        0xF8696908,    // ldr x8, [x8, x9]
    ] {
        ctx.emit(word);
    }
    ctx.emit(asm::addi(0, 8, 0x40, 0));
    let w = asm::adrp(8, ctx.here(), barrier)?;
    ctx.emit(w);
    ctx.emit(asm::ldrx(8, 8, ((barrier & 0xFFF) / 8) as u32));
    ctx.emit(0x52800421); // mov w1, #0x21
    ctx.emit(asm::blr(8));

    ctx.emit(asm::ldp(8, 30, 31, 0x20));
    ctx.emit(asm::ldp(2, 3, 31, 0x10));
    ctx.emit(asm::ldp_post(0, 1, 31, 0x30));
    ctx.emit(asm::br(8)); // Original fill call with its arguments and return address.
    let w = bl(fill_call, start)?;
    ctx.put(
        fill_call,
        &[w],
        "REDengine 3 histogram: wait for luminance histogram clear before dispatching fill",
    );
    Ok(())
}

/// `peace_walker_render_thread_sync_stub` (engine_patches.py), imported by both METAL GEAR SOLID: Peace Walker - Master Collection Version Program 1 profiles
/// (010099801C4FA001, 0100C6F01C4F8001) into their `MATCH_STUBS`: ctx.base is kick_render.
pub fn peace_walker_render_thread_sync_stub(ctx: &mut StubCtx) -> Res<()> {
    let wait_fn = ctx.other("wait_render");
    let render_fn = ctx.other("render_thread");
    let sig_ev = ctx.other("nn_signal_event");
    let wait_ev = ctx.other("nn_wait_event");
    let clr_ev = ctx.other("nn_clear_event");
    let (Some(wait_fn), Some(_render_fn), Some(sig_ev), Some(wait_ev), Some(clr_ev)) =
        (wait_fn, render_fn, sig_ev, wait_ev, clr_ev)
    else {
        return Ok(());
    };
    let kick = ctx.base;
    ctx.site(kick + 0x18, "01501139")?; // strb w1, [x0, #0x454]
    ctx.site(kick + 0x190, "f44f43a9")?; // ldp x20, x19, [sp, #0x30]
    ctx.site(wait_fn + 0x60, "e00313aaf44f41a9fd7bc2a8")?; // mov x0, x19; ldp x20, x19, [sp, #0x10]; ldp x29, x30, [sp], #0x20

    let begin = ctx.here();
    ctx.emit(asm::movx(20, 1)); // save do_render flag (x20 is callee-saved, dead until kick + 0x2c)
    ctx.emit(asm::ldrx(0, 19, 0x480 / 8)); // ldr x0, [x19, #0x480] (done EventType*)
    let w = bl(ctx.here(), wait_ev)?; // wait until RenderThread is idle (+0x480 == 1)
    ctx.emit(w);
    ctx.emit(asm::ldrx(0, 19, 0x480 / 8)); // ldr x0, [x19, #0x480]
    let w = bl(ctx.here(), clr_ev)?; // mark RenderThread busy (+0x480 = 0)
    ctx.emit(w);
    ctx.emit(0x39115274); // strb w20, [x19, #0x454] (original instruction while RenderThread is idle)
    let w = b(ctx.here(), kick + 0x24)?; // skip original add x0, x0, #0x470; bl SignalEvent
    ctx.emit(w);

    let end = ctx.here();
    ctx.emit(asm::ldrx(0, 23, 0x2f0 / 8)); // ldr x0, [x23, #0x2f0] (x23 == mgr + 0x180 -> kick EventType* at +0x470)
    let w = bl(ctx.here(), sig_ev)?; // wake RenderThread after set_resolve has published resolve target
    ctx.emit(w);
    ctx.emit(asm::ldp(20, 19, 31, 0x30)); // ldp x20, x19, [sp, #0x30] (original instruction)
    let w = b(ctx.here(), kick + 0x194)?;
    ctx.emit(w);

    let w = b(kick + 0x18, begin)?;
    ctx.put(
        kick + 0x18,
        &[w],
        "kick_render: wait+clear done event (+0x480) before writing frame state, defer kick (+0x470)",
    );
    let w = b(kick + 0x190, end)?;
    ctx.put(
        kick + 0x190,
        &[w],
        "kick_render: signal RenderThread (+0x470) after set_resolve",
    );
    ctx.put(
        wait_fn + 0x60,
        &[
            asm::ldp(20, 19, 31, 0x10),
            asm::ldp_post(29, 30, 31, 0x20),
            0xD65F03C0,
        ],
        "wait_render: keep done event (+0x480) signaled while RenderThread is idle",
    );
    Ok(())
}

fn rd_u32(img: &[u8], off: i64) -> Result<u32, MatchError> {
    usize::try_from(off)
        .ok()
        .and_then(|o| img.get(o..o.checked_add(4)?))
        .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
        .ok_or_else(|| MatchError(format!("cannot read word at {off:#x}")))
}

fn adrp_decode(w: u32, pc: i64) -> Option<(u32, i64)> {
    if w & 0x9f000000 != 0x90000000 {
        return None;
    }
    let mut imm = (((((w >> 5) & 0x7ffff) << 2) | ((w >> 29) & 3)) as i64) << 12;
    if imm & (1 << 32) != 0 {
        imm -= 1 << 33;
    }
    Some((w & 31, (pc & !0xfff) + imm))
}

fn find_idtech_adaptive_present(module: &mut Image, _f: &Function) -> Result<Found, MatchError> {
    let clock = module.locate(
        0xa88,
        &["23fc73b11f406acc55ed8f4d23e6f6de8301da3a8eeb1ea7fb6b4debc7dc0601"],
    )?;
    let getter = module.locate(
        0x30,
        &["4511499b7c620e17d9ab4427b66705f94cc46cb6b78648ac8f52c9c947dee319"],
    )?;
    let page_word = rd_u32(module.image, getter + 0xc)?;
    let low = rd_u32(module.image, getter + 0x10)?;
    let Some((rd, page)) = adrp_decode(page_word, getter + 0xc) else {
        return Err(MatchError(
            "id Tech session-state table load does not match".into(),
        ));
    };
    if rd != 9 || low & 0xffc003ff != 0x91000129 {
        return Err(MatchError(
            "id Tech session-state table load does not match".into(),
        ));
    }
    let table = page + ((low >> 10) & 0xfff) as i64;
    if !(module.text_end <= table && table <= module.image.len() as i64 - 21 * 4) {
        return Err(MatchError(
            "id Tech session-state table is outside the data segments".into(),
        ));
    }
    let mut states = [0u32; 21];
    for (i, slot) in states.iter_mut().enumerate() {
        *slot = rd_u32(module.image, table + (i as i64) * 4)?;
    }
    if states.iter().filter(|&&v| v == 6).count() != 1 {
        return Err(MatchError(
            "id Tech session-state table has no unique live-play state".into(),
        ));
    }
    let idx = states.iter().position(|&v| v == 6).unwrap() as i64;
    Ok(Found {
        values: vec![("", vec![idx])],
        others: vec![("clock", clock), ("session getter", getter)],
    })
}

fn idtech_adaptive_present(ctx: &mut StubCtx) -> Res<()> {
    let clock = ctx
        .other("clock")
        .ok_or_else(|| Fail::new("KeyError: 'clock'"))?;
    let getter = ctx
        .other("session getter")
        .ok_or_else(|| Fail::new("KeyError: 'session getter'"))?;
    let live_play = ctx.found_tuple()?[0] as u32;
    let fixed_tic = ctx.address(clock + 0x11c, None)?;
    let adaptive_tick = ctx.address(clock + 0x130, None)?;
    let session = ctx.address(clock + 0x140, None)?;
    let timing = ctx.address(clock + 0x160, None)?;
    let site = ctx.base + 0xf4;
    ctx.site(site, "e8031f32")?;
    let start = ctx.here();
    let mut words: Vec<u32> = Vec::new();
    let mut branches: Vec<(usize, u32)> = Vec::new();
    let keep_floor_if = |words: &mut Vec<u32>, branches: &mut Vec<(usize, u32)>, cond: u32| {
        branches.push((words.len(), cond));
        words.push(0);
    };
    let load_got = |words: &mut Vec<u32>, address: i64| -> Res<()> {
        let w = asm::adrp(10, start + 4 * words.len() as i64, address)?;
        words.push(w);
        words.push(ldrx(10, 10, ((address & 0xfff) / 8) as u32));
        Ok(())
    };
    words.push(0x52800048);
    keep_floor_if(&mut words, &mut branches, 0);
    words.push(0x7100053f);
    keep_floor_if(&mut words, &mut branches, 1);
    for setting in [fixed_tic, adaptive_tick] {
        load_got(&mut words, setting)?;
        words.extend([0xb940314a, 0x7100015f]);
        keep_floor_if(&mut words, &mut branches, 0);
    }
    load_got(&mut words, timing)?;
    words.extend([ldrx(10, 10, 0), 0x3940914a, 0x7100015f]);
    keep_floor_if(&mut words, &mut branches, 0);
    load_got(&mut words, session)?;
    words.extend([ldrx(10, 10, 0), 0xf100015f]);
    keep_floor_if(&mut words, &mut branches, 0);
    words.extend([ldrx(11, 10, 0), ldrx(11, 11, 0x60 / 8)]);
    let w = asm::adrp(12, start + 4 * words.len() as i64, getter)?;
    words.push(w);
    words.extend([asm::addi(12, 12, (getter & 0xfff) as u32, 0), cmpr(11, 12)]);
    keep_floor_if(&mut words, &mut branches, 1);
    words.push(0xb940f14a);
    words.push(0x7100015f | (live_play << 10));
    keep_floor_if(&mut words, &mut branches, 1);
    words.push(0x52800008);
    let done = start + 4 * words.len() as i64;
    words.push(0x7200029f);
    words.push(b(done + 4, site + 4)?);
    for (index, condition) in branches {
        words[index] = beq(start + 4 * index as i64, done)? | condition;
    }
    for word in words {
        ctx.emit(word);
    }
    let w = b(site, start)?;
    ctx.put(
        site,
        &[w],
        "id Tech: honor one refresh only while the gameplay clock is adaptive",
    );
    Ok(())
}

fn find_idtech_immediate_tick_scale(module: &mut Image, f: &Function) -> Result<Found, MatchError> {
    let page_word = rd_u32(module.image, f.start + 0x74)?;
    let load_word = rd_u32(module.image, f.start + 0x78)?;
    let Some((rd, page)) = adrp_decode(page_word, f.start + 0x74) else {
        return Err(MatchError(
            "id Tech immediate adaptive tick scale load does not match".into(),
        ));
    };
    if rd != 8 || load_word & 0xffc003ff != 0xbd400101 {
        return Err(MatchError(
            "id Tech immediate adaptive tick scale load does not match".into(),
        ));
    }
    let literal = page + (((load_word >> 10) & 0xfff) as i64) * 4;
    if !(module.text_end <= literal && literal <= module.image.len() as i64 - 4) {
        return Err(MatchError(
            "id Tech immediate adaptive tick scale literal is outside the data segments".into(),
        ));
    }
    if rd_u32(module.image, literal)? != 0x3f75c290 {
        return Err(MatchError(
            "id Tech immediate adaptive tick scale literal is not 0.96f".into(),
        ));
    }
    Ok(Found::tuple(&[load_word as i64]))
}

fn idtech_immediate_tick_scale(ctx: &mut StubCtx) -> Res<()> {
    let site = ctx.base + 0x78;
    let load_word = ctx.found_tuple()?[0] as u32;
    ctx.site(site, &word_hex(load_word))?;
    ctx.put(
        site,
        &[0x1e2e1001],
        "id Tech: replace 0.96f scale with 1.0f in immediate adaptive tick",
    );
    Ok(())
}

fn gsys_model_cmd_pool_round(ctx: &mut StubCtx) -> Res<()> {
    let (Some(alloc_impl), Some(_)) = (
        ctx.other("GPUMemBlockBase::allocImpl"),
        ctx.other("GPUMemMgr::alloc"),
    ) else {
        return Ok(());
    };
    let gpumem_got = ctx.address(alloc_impl + 0x2c, Some(alloc_impl + 0x34))?;
    if gpumem_got % 8 != 0 {
        return Err(Fail::new("AssertionError"));
    }
    let site = ctx.base + 0xc1c;
    ctx.site(site, "01f57e92")?;
    let start = ctx.here();
    ctx.emit(0x927ef501);
    ctx.emit(0x913ffc28);
    ctx.emit(0x9274cd08);
    let w = asm::adrp(9, ctx.here(), gpumem_got)?;
    ctx.emit(w);
    ctx.emit(ldrx(9, 9, ((gpumem_got & 0xfff) / 8) as u32));
    ctx.emit(0xf9400129);
    let cbz_at = ctx.here();
    ctx.emit(0xb4000109);
    ctx.emit(0x3942012a);
    let tbnz_at = ctx.here();
    ctx.emit(0x370000ca);
    ctx.emit(0xf9403d29);
    ctx.emit(0x913ffd29);
    ctx.emit(0x9274cd29);
    ctx.emit(0xeb09011f);
    ctx.emit(0x9a898101);
    if ctx.here() != cbz_at + 32 || ctx.here() != tbnz_at + 24 {
        return Err(Fail::new("AssertionError"));
    }
    let w = b(ctx.here(), site + 4)?;
    ctx.emit(w);
    let w = b(site, start)?;
    ctx.put(
        site,
        &[w],
        "gsys::ModelResource::create: round one-shot command pool request to pool size to avoid unused GPUMemMgr free-list metadata",
    );
    Ok(())
}

fn ktgl_batch_inflate_tasks(ctx: &mut StubCtx) -> Res<()> {
    let cap_site = ctx.base + 0x84;
    let loop_entry = ctx.base + 0x140;
    let next_site = ctx.base + 0x2a0;
    ctx.site(cap_site, "1aff4ed3")?;
    ctx.site(loop_entry, "981a60f9")?;
    ctx.site(next_site, "f70213eb")?;

    let batch = 512u32;
    let lsr_x26_x24_14 = 0xd34eff1au32;
    let cmp_x26_batch = 0xf100001f | (batch << 10) | (26 << 5);
    let bls_skip_mov = 0x54000049u32;
    let mov_w26_batch = 0x52800000 | (batch << 5) | 26;
    let sub_x24_x23_x19 = 0xcb1302f8u32;
    let subs_x23_x23_x19 = 0xeb1302f7u32;

    let cap_stub = ctx.here();
    ctx.emit(lsr_x26_x24_14);
    ctx.emit(cmp_x26_batch);
    ctx.emit(bls_skip_mov);
    ctx.emit(mov_w26_batch);
    let w = b(ctx.here(), cap_site + 4)?;
    ctx.emit(w);

    let next_stub = ctx.here();
    ctx.emit(sub_x24_x23_x19);
    ctx.emit(lsr_x26_x24_14);
    let cbz_at = ctx.here();
    ctx.emit(0xb4000000 | (5 << 5) | 26);
    ctx.emit(cmp_x26_batch);
    ctx.emit(bls_skip_mov);
    ctx.emit(mov_w26_batch);
    let w = b(ctx.here(), loop_entry)?;
    ctx.emit(w);
    if ctx.here() != cbz_at + 20 {
        return Err(Fail::new("AssertionError"));
    }
    ctx.emit(subs_x23_x23_x19);
    let w = b(ctx.here(), next_site + 4)?;
    ctx.emit(w);

    let w = b(cap_site, cap_stub)?;
    ctx.put(
        cap_site,
        &[w],
        "KTGL: cap parallel CInflateTask batch to 512 chunks",
    );
    let w = b(next_site, next_stub)?;
    ctx.put(
        next_site,
        &[w],
        "KTGL: loop remaining 16 KiB chunks after draining CInflateTask batch",
    );
    Ok(())
}

fn hal_basil_initialize_base_system(
    ctx: &mut StubCtx,
    args_offset: u32,
    execute_prologue: &str,
) -> Res<()> {
    let (Some(execute), Some(_)) = (ctx.other("execute and wait"), ctx.other("task runner")) else {
        return Ok(());
    };
    let add = ctx.base;
    ctx.site(add, "ff0302d1")?;
    ctx.site(execute, execute_prologue)?;
    let start = ctx.here();

    enum W {
        Raw(u32),
        AdrpLabel(u32, &'static str),
        AddiLabel(u32, &'static str),
        BlLabel(&'static str),
        BneLabel(&'static str),
        CbnzwLabel(u32, &'static str),
        CbzxLabel(u32, &'static str),
        AdrpExec(u32),
        BAdd4,
    }
    let mut words: Vec<W> = Vec::new();
    let mut labels: std::collections::BTreeMap<&'static str, i64> =
        std::collections::BTreeMap::new();
    let push_match = |words: &mut Vec<W>,
                      labels: &mut std::collections::BTreeMap<&'static str, i64>,
                      name: &'static str,
                      loop_name: &'static str| {
        words.push(W::AdrpLabel(10, name));
        words.push(W::AddiLabel(10, name));
        labels.insert(loop_name, start + 4 * words.len() as i64);
        words.push(W::Raw(0x3840152b));
        words.push(W::Raw(0x3840154c));
        words.push(W::Raw(0x6b0c017f));
        words.push(W::BneLabel("return"));
        words.push(W::CbnzwLabel(11, loop_name));
    };

    words.push(W::Raw(asm::stp_pre(29, 30, 31, -0x20)));
    words.push(W::Raw(0x910003fd));
    words.push(W::Raw(asm::strx(0, 31, 2)));
    words.push(W::BlLabel("original"));
    words.push(W::Raw(ldrx(0, 31, 2)));
    words.push(W::Raw(ldrx(8, 0, 0)));
    words.push(W::Raw(ldrx(8, 8, args_offset / 8)));
    words.push(W::Raw(ldrx(9, 8, 2)));
    words.push(W::CbzxLabel(9, "return"));
    push_match(&mut words, &mut labels, "method", "method loop");
    words.push(W::Raw(ldrx(9, 8, 1)));
    words.push(W::CbzxLabel(9, "return"));
    words.push(W::Raw(ldur(9, 9, -8)));
    words.push(W::Raw(ldrx(9, 9, 1)));
    push_match(&mut words, &mut labels, "class", "class loop");
    words.push(W::Raw(ldrx(0, 31, 2)));
    words.push(W::AdrpExec(16));
    words.push(W::Raw(asm::addi(16, 16, (execute & 0xfff) as u32, 0)));
    words.push(W::Raw(asm::blr(16)));
    labels.insert("return", start + 4 * words.len() as i64);
    words.push(W::Raw(asm::ldp_post(29, 30, 31, 0x20)));
    words.push(W::Raw(0xd65f03c0));
    labels.insert("original", start + 4 * words.len() as i64);
    words.push(W::Raw(0xd10203ff));
    words.push(W::BAdd4);
    for (name, bytes) in [
        ("method", b"InitializeBaseSystem\0".as_slice()),
        ("class", b"Scn.Step.Modules\0".as_slice()),
    ] {
        labels.insert(name, start + 4 * words.len() as i64);
        let mut padded = bytes.to_vec();
        while !padded.len().is_multiple_of(4) {
            padded.push(0);
        }
        for chunk in padded.as_chunks::<4>().0 {
            words.push(W::Raw(u32::from_le_bytes(*chunk)));
        }
    }
    for item in words {
        let pc = ctx.here();
        let w = match item {
            W::Raw(v) => v,
            W::AdrpLabel(reg, name) => asm::adrp(reg, pc, labels[name])?,
            W::AddiLabel(reg, name) => asm::addi(reg, reg, (labels[name] & 0xfff) as u32, 0),
            W::BlLabel(name) => bl(pc, labels[name])?,
            W::BneLabel(name) => beq(pc, labels[name])? | 1,
            W::CbnzwLabel(reg, name) => cbnzw(reg, pc, labels[name])?,
            W::CbzxLabel(reg, name) => cbnzw(reg, pc, labels[name])? ^ 0x81000000,
            W::AdrpExec(reg) => asm::adrp(reg, pc, execute)?,
            W::BAdd4 => b(pc, add + 4)?,
        };
        ctx.emit(w);
    }
    let w = b(add, start)?;
    ctx.put(
        add,
        &[w],
        "HAL Basil: complete Modules.InitializeBaseSystem before Info/Decor are added",
    );
    Ok(())
}

fn hal_basil_initialize_base_system_80(ctx: &mut StubCtx) -> Res<()> {
    hal_basil_initialize_base_system(ctx, 0x80, "f657bda9")
}

fn hal_basil_initialize_base_system_88(ctx: &mut StubCtx) -> Res<()> {
    hal_basil_initialize_base_system(ctx, 0x88, "fd7bbda9")
}

fn unity_wait_before_renderer_release(ctx: &mut StubCtx) -> Res<()> {
    let (Some(render), Some(release), Some(cleanup), Some(free_results), Some(destroy), Some(wait)) = (
        ctx.other("render cameras"),
        ctx.other("release renderers"),
        ctx.other("cleanup frame"),
        ctx.other("free cull results"),
        ctx.other("destroy cull state"),
        ctx.other("wait for culling"),
    ) else {
        return Ok(());
    };
    let site = ctx.base + 0x14;
    ctx.site(
        cleanup + 0x2c,
        "082780522800a0727402088b082980522800a0727602088bc80240f9",
    )?;
    for (call, target) in [
        (site, render),
        (ctx.base + 0x40, release),
        (cleanup + 0x7c, free_results),
        (free_results + 0x5c, destroy),
        (destroy + 0x1c, wait),
    ] {
        let orig = bl(call, target)?;
        ctx.site(call, &word_hex(orig))?;
    }

    let entry = ctx.here();
    ctx.emit(asm::stp_pre(21, 30, 31, -32));
    ctx.emit(asm::stp(22, 23, 31, 16));
    ctx.emit(asm::addi(21, 0, 0x10, 1));
    let w = bl(ctx.here(), render)?;
    ctx.emit(w);
    ctx.emit(ldrx(22, 21, 0x138 / 8));
    ctx.emit(ldrx(23, 21, 0x148 / 8));
    ctx.emit(asm::movx(21, 0));
    let loop_pc = ctx.here();
    ctx.emit(cmpr(23, 31));
    let w = beq(ctx.here(), ctx.here() + 0x18)?;
    ctx.emit(w);
    ctx.emit(ldrx(0, 22, 0));
    let w = bl(ctx.here(), wait)?;
    ctx.emit(w);
    ctx.emit(asm::addi(22, 22, 8, 0));
    ctx.emit(subi(23, 23, 1, 0));
    let w = b(ctx.here(), loop_pc)?;
    ctx.emit(w);
    ctx.emit(asm::movx(0, 21));
    ctx.emit(asm::ldp(22, 23, 31, 16));
    ctx.emit(asm::ldp_post(21, 30, 31, 32));
    ctx.emit(0xd65f03c0);
    let w = bl(site, entry)?;
    ctx.put(
        site,
        &[w],
        "Unity: join camera culling jobs before releasing renderer caches",
    );
    Ok(())
}

fn anvil_indirect_count_barrier(ctx: &mut StubCtx) -> Res<()> {
    let (Some(clear), Some(cull)) = (ctx.other("clear"), ctx.other("cull")) else {
        return Ok(());
    };
    let clear_call = ctx.base + 0x4c;
    let cull_call = ctx.base + 0x7c;
    let barrier_path = clear + 0x7a0;
    ctx.site(clear_call - 0x10, "e10313aae5031faae6031faaf70300aa")?;
    let w = bl(clear_call, clear)?;
    ctx.site(clear_call, &word_hex(w))?;
    let w = bl(cull_call, cull)?;
    ctx.site(cull_call, &word_hex(w))?;
    ctx.site(clear + 0x590, "682e41f9150140f9")?;
    ctx.site(barrier_path + 4, "a00e40f908cd47f900013fd6")?;
    let barrier = ctx.address(barrier_path, Some(barrier_path + 8))?;
    let entry = ctx.here();
    ctx.emit(asm::stp_pre(31, 30, 31, -16));
    let w = bl(ctx.here(), clear)?;
    ctx.emit(w);
    ctx.emit(ldrx(8, 19, 0x258 / 8));
    ctx.emit(ldrx(8, 8, 0));
    ctx.emit(ldrx(0, 8, 0x18 / 8));
    ctx.emit(0x52800221);
    let w = asm::adrp(8, ctx.here(), barrier)?;
    ctx.emit(w);
    ctx.emit(ldrx(8, 8, ((barrier & 0xfff) / 8) as u32));
    ctx.emit(asm::blr(8));
    ctx.emit(asm::ldp_post(31, 30, 31, 16));
    ctx.emit(asm::br(30));
    let w = bl(clear_call, entry)?;
    ctx.put(
        clear_call,
        &[w],
        "Anvil: order the indirect count clear before culling",
    );
    Ok(())
}
