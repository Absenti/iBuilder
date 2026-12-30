//! Xenoblade Chronicles 2: Torna ~ The Golden Country (0100C9F009F7A000) and Xenoblade Chronicles 2 (0100E95004038000): the two `MATCH_STUBS` rules both import from
//! `engine_patches.py`, which keep the game at its speed at one vsync per frame. The player camera's orbit routine (`bf2_camera_step`, matched through its one direct caller)
//! adds its stick turn once per update with a time argument that stays at 1/30 s: the stub halves yaw and pitch. The simulation (`bf2_simulation_step`) counts on 30 Hz in
//! `FieldManager::preUpdate`, `SceneView::setTimeScale`, the cutscene player and the Tiger! Tiger! minigame. Both have `fps_required`: native engine frame targets stay off
//! unless both stubs install (`ctx.fps_ready`).

use crate::detect::find;
use crate::detect::monolith::{locate_interval_setter, setter_current_got_offsets};
use crate::fde::try_got_values;
use crate::matching::{Image, MatchError, adrp_of, ldr64_of};
use crate::stubs::{Found, RulePort, StubCtx};
use crate::stubs_games::{GamePort, word_hex};
use crate::{Fail, Res};
use ibuilder_a64::asm::{self, b, beq, ldrx};
use ibuilder_a64::bits::{rd32, sx};
use std::collections::{BTreeSet, HashMap};

const RULES: &[(&str, &[RulePort])] = &[(
    "main",
    &[
        RulePort {
            stub: camera_step,
            find: None,
            locate: Some(locate_bf2_camera_step),
        },
        RulePort {
            stub: simulation_step,
            find: None,
            locate: Some(locate_bf2_simulation_step),
        },
    ],
)];

pub static PORT: GamePort = GamePort {
    profile: "0100C9F009F7A000",
    digest: "ef4ba90783fbc14d",
    frame_step: &[],
    stubs: &[],
    match_frame_step: &[],
    match_stubs: RULES,
};

pub static PORT_XC2: GamePort = GamePort {
    profile: "0100E95004038000",
    digest: "ef4ba90783fbc14d",
    frame_step: &[],
    stubs: &[],
    match_frame_step: &[],
    match_stubs: RULES,
};

/// `_locate_bf2_camera_step` (engine_patches.py): locate BF2's player camera orbit routine and Monolith interval setter structurally.
fn locate_bf2_camera_step(module: &mut Image) -> Result<(i64, Found), MatchError> {
    let img = module.image;
    let text_end = module.text_end;
    let needle: [u8; 8] = [0x09, 0x5c, 0x8a, 0x52, 0x00, 0x69, 0x69, 0xbc];
    let mut hits: Vec<(i64, i64)> = Vec::new();
    let mut pos = find(img, &needle, 0, text_end);
    while let Some(p) = pos {
        let pi = p as i64;
        if pi % 4 == 0
            && pi + 40 <= text_end
            && rd32(img, p + 20) == 0x1e20_0929
            && rd32(img, p + 24) == 0xbd40_ba60
            && rd32(img, p + 28) == 0x1e20_2900
            && rd32(img, p + 32) == 0xbd00_be60
            && rd32(img, p + 36) == 0x1e21_2000
            && let Some((fs, _)) = module.fn_of(pi)
        {
            hits.push((fs, pi + 20));
        }
        pos = find(img, &needle, pi + 1, text_end);
    }
    if hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 BF2 camera orbit step, found {}",
            hits.len()
        )));
    }
    let (orbit_s, step_at) = hits[0];

    let mut callers: BTreeSet<i64> = BTreeSet::new();
    let n_words = (text_end / 4) as usize;
    for i in 0..n_words {
        let w = rd32(img, i * 4);
        if (w & 0xfc00_0000) == 0x9400_0000 {
            let mut imm = (w & 0x03ff_ffff) as i64;
            if imm & (1 << 25) != 0 {
                imm -= 1 << 26;
            }
            let pc = (i as i64) * 4;
            if pc + (imm << 2) == orbit_s
                && let Some((cfn_s, _)) = module.fn_of(pc)
            {
                callers.insert(cfn_s);
            }
        }
    }
    if callers.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 direct caller of BF2 camera orbit, found {}",
            callers.len()
        )));
    }

    let setter_s = locate_interval_setter(module, None)?;
    Ok((
        orbit_s,
        Found {
            values: vec![("step_delta", vec![step_at - orbit_s])],
            others: vec![("Monolith interval setter", setter_s)],
        },
    ))
}

/// Keep the 30 Hz stick sensitivity at the native 60 Hz interval.
fn camera_step(ctx: &mut StubCtx) -> Res<()> {
    let Some(setter) = ctx.other("Monolith interval setter") else {
        return Ok(());
    };
    let interval = ctx.address(setter, None)?; // GOT slot for the live interval
    if interval % 8 != 0 {
        return Err(Fail::new("AssertionError"));
    }
    let step_delta = ctx
        .found
        .as_ref()
        .and_then(|f| f.get("step_delta"))
        .map(|v| v[0])
        .unwrap_or(0x8b4);
    let angular_step = ctx.base + step_delta;
    ctx.site(angular_step, "2909201e")?; // fmul s9, s9, s0

    // Both velocities have already passed through the stick response curve and the configured gain. The camera update's time argument stays at 1/30 s even at 60 Hz.
    // Only the native one-vsync mode halves the step. x9, s2 and the condition flags are dead here. x8 must keep its page.
    let step = ctx.here();
    ctx.emit(0x1e200929); // fmul s9, s9, s0
    let w = asm::adrp(9, ctx.here(), interval)?;
    ctx.emit(w);
    ctx.emit(ldrx(9, 9, ((interval & 0xfff) / 8) as u32));
    ctx.emit(0xb9400129); // ldr w9, [x9]
    ctx.emit(0x7100053f); // cmp w9, #1
    let w = beq(ctx.here(), ctx.here() + 16)? | 1; // b.ne to the return branch
    ctx.emit(w);
    ctx.emit(0x1e2c1002); // fmov s2, #0.5
    ctx.emit(0x1e220908); // fmul s8, s8, s2
    ctx.emit(0x1e220929); // fmul s9, s9, s2
    let w = b(ctx.here(), angular_step + 4)?;
    ctx.emit(w);
    let w = b(angular_step, step)?;
    ctx.put(
        angular_step,
        &[w],
        "player camera: scale yaw and pitch for a one-vsync interval",
    );
    ctx.fps_ready = true;
    Ok(())
}

fn words(img: &[u8], start: i64, end: i64) -> Vec<u32> {
    (start..end)
        .step_by(4)
        .map(|at| rd32(img, at as usize))
        .collect()
}

/// `_locate_bf2_simulation_step`: BF2's FieldManager::preUpdate, SceneView, EventManager, DevGraph::wait and Tiger! Tiger!, by their code.
fn locate_bf2_simulation_step(module: &mut Image) -> Result<(i64, Found), MatchError> {
    let one = |hits: &[i64], what: &str| match hits {
        [s] => Ok(*s),
        _ => Err(MatchError(format!(
            "expected 1 {what}, found {}",
            hits.len()
        ))),
    };
    let (img, text_end) = (module.image, module.text_end);
    let relocs = try_got_values(img).map_err(MatchError)?;

    // 1) Monolith interval setter and live interval global.
    let setter = locate_interval_setter(module, None)?;
    let (itv_adrp, itv_ldr) = setter_current_got_offsets(module, setter)?;
    let page = adrp_of(rd32(img, (setter + itv_adrp) as usize), setter + itv_adrp);
    let load = ldr64_of(rd32(img, (setter + itv_ldr) as usize));
    let (Some((rd, page)), Some((_, rn, lo))) = (page, load) else {
        return Err(MatchError(
            "Monolith interval setter has no valid current GOT load".into(),
        ));
    };
    if rn != rd {
        return Err(MatchError(
            "Monolith interval setter has no valid current GOT load".into(),
        ));
    }
    let interval = relocs.get(page + lo).ok_or_else(|| {
        MatchError("Monolith interval setter GOT slot has no relative relocation".into())
    })?;

    // 2) FieldManager::preUpdate: entry + unchanged-scale UpdateInfo update block.
    let mut pre_hits = Vec::new();
    for &(s, e) in &module.function_list {
        if e - s < 0xec
            || words(img, s, s + 0x14)
                != [0x39400028, 0x34000548, 0xbd401400, 0x1e2e1001, 0x1e201820]
        {
            continue;
        }
        let block = words(img, s + 0xac, s + 0xec);
        if block[..3] == [0xbd408c01, 0xbd408000, 0x1e203822]
            && adrp_of(block[3], s + 0xb8).is_some()
            && block[4] & 0xffc003ff == 0xbd400103
            && block[5..]
                == [
                    0x1e20c042, 0x1e232040, 0x5400010d, 0xbd401400, 0x1e2e1002, 0x1e201840,
                    0x1e200822, 0xbd007800, 0x4ea11c20, 0x2d0f8402, 0xaa1f03e8,
                ]
        {
            pre_hits.push(s);
        }
    }
    let pre = one(&pre_hits, "BF2 FieldManager::preUpdate")?;

    // SceneView::setTimeScale (12-byte virtual setter writing [SceneView + 0x1c84]) and its +0x1c84 * +0x1c88 -> +0x1c8c consumer.
    let sv_hits: Vec<i64> = module
        .function_list
        .iter()
        .filter(|&&(s, e)| e - s == 12 && words(img, s, e) == [0xf9400808, 0xbd1c8500, 0xd65f03c0])
        .map(|&(s, _)| s)
        .collect();
    let sv_set = one(&sv_hits, "BF2 SceneView::setTimeScale")?;
    let mul: Vec<u8> = [0xbd5c8660u32, 0xbd5c8a61, 0x1e210800] // ldr s0,[x19,#0x1c84]; ldr s1,[x19,#0x1c88]; fmul s0,s0,s1
        .iter()
        .flat_map(|w| w.to_le_bytes())
        .collect();
    if find(img, &mul, 0, text_end).is_none() {
        return Err(MatchError(
            "BF2 SceneView +0x1c84/+0x1c88 step multiplier not found".into(),
        ));
    }

    // 3) EventManager singleton via the "setupSceneEnd" script binding + +0x1c flag check.
    let len = img.len() as i64;
    let name = b"setupSceneEnd\0";
    let script = find(img, name, text_end, len)
        .map(|p| p as i64)
        .filter(|p| find(img, name, p + 1, len).is_none())
        .ok_or_else(|| MatchError("expected 1 BF2 setupSceneEnd script name".into()))?;
    let bindings: Vec<i64> = relocs
        .iter()
        .filter(|&(_, target)| target == script)
        .filter_map(|(slot, _)| relocs.get(slot + 8))
        .filter(|f| module.functions.contains_key(f))
        .collect();
    let bind = one(&bindings, "BF2 setupSceneEnd binding")?;
    let bind_end = module.functions[&bind];
    let mut loads = Vec::new();
    let mut pages: HashMap<u32, (i64, i64)> = HashMap::new();
    for at in (bind..bind_end).step_by(4) {
        let w = rd32(img, at as usize);
        if let Some((rd, page)) = adrp_of(w, at) {
            pages.insert(rd, (at, page));
        } else if let Some((rt, rn, lo)) = ldr64_of(w) {
            if let Some(&(adrp_at, page)) = pages.get(&rn)
                && relocs.get(page + lo).is_some()
            {
                loads.push((adrp_at - bind, at - bind));
            }
            pages.remove(&rt);
        }
    }
    let [(em_adrp, em_ldr)] = loads[..] else {
        return Err(MatchError(format!(
            "expected 1 EventManager GOT load in setupSceneEnd binding, found {}",
            loads.len()
        )));
    };
    // the binding calls an EventManager method checking [x19, #0x1c] bit 1
    let checks_flag = (bind + em_ldr + 4..bind_end).step_by(4).any(|at| {
        let w = rd32(img, at as usize);
        let callee = at + sx(w & 0x3ffffff, 26) * 4;
        w & 0xfc000000 == 0x94000000
            && module.functions.get(&callee).is_some_and(|&end| {
                words(img, callee, end)
                    .windows(2)
                    .any(|w| w[0] == 0xb9401e68 && w[1] & 0xfff8001f == 0x37080008)
            })
    });
    if !checks_flag {
        return Err(MatchError(
            "setupSceneEnd target does not test EventManager +0x1c flags".into(),
        ));
    }

    // 4) ml::DevGraph::wait: the live interval global through the GOT, and the tail cbz wR, +0x14 -> fadd s0, s0, s0.
    let reads_interval = |s: i64, e: i64| {
        let mut pages: HashMap<u32, i64> = HashMap::new();
        (s..e).step_by(4).any(|at| {
            let w = rd32(img, at as usize);
            if let Some((rd, page)) = adrp_of(w, at) {
                pages.insert(rd, page);
                return false;
            }
            ldr64_of(w).is_some_and(|(_, rn, lo)| {
                pages
                    .get(&rn)
                    .is_some_and(|p| relocs.get(p + lo) == Some(interval))
            })
        })
    };
    let mut waits = Vec::new();
    for &(s, e) in &module.function_list {
        if e - s < 0x80 {
            continue;
        }
        let ws = words(img, s, e);
        let tail = ws.windows(9).position(|w| {
            w[0] == 0xd63f0100
                && w[1] & 0xffffffe0 == 0x340000a0
                && w[2] & 0xfffffc1f == 0xbd400001
                && w[3..7] == [0x5e21d821, 0x1e210800, 0x14000002, 0x1e202800]
                && w[7] & 0xffe0fc1f == 0x1e200800
                && w[8] & 0xffe0fc1f == 0x1e202000
        });
        if let Some(k) = tail
            && reads_interval(s, e)
        {
            waits.push((s, 4 * (k as i64 + 1), ws[k + 1]));
        }
    }
    let [(wait, wait_cbz_delta, wait_cbz)] = waits[..] else {
        return Err(MatchError(format!(
            "expected 1 Monolith frame wait, found {}",
            waits.len()
        )));
    };

    // 5) Tiger! Tiger! update (minigame/tora.bin): unique entry with stp x28, xR, [sp, #-imm]!.
    if find(img, b"minigame/tora.bin\0", text_end, len).is_none() {
        return Err(MatchError("BF2 minigame/tora.bin string not found".into()));
    }
    let mut tora_hits = Vec::new();
    let mut pos = 0;
    while let Some(p) = find(
        img,
        &[0x08, 0x4d, 0x46, 0xb9, 0x1f, 0x29, 0x00, 0x71], // ldr w8,[x8,#0x64c]; cmp w8,#0xa
        pos,
        text_end,
    ) {
        let p = p as i64;
        pos = p + 1;
        if p % 4 == 0
            && let Some((s, _)) = module.fn_of(p)
            && rd32(img, s as usize) & 0xffc003ff == 0xa98003fc
            && words(img, s, p).contains(&0xf9407a60)
        {
            tora_hits.push(s);
        }
    }
    let tora = one(&tora_hits, "BF2 Tiger! Tiger! update")?;

    Ok((
        pre,
        Found {
            values: vec![
                ("interval", vec![itv_adrp, itv_ldr]),
                ("event manager", vec![em_adrp, em_ldr]),
                ("wait", vec![wait_cbz_delta, wait_cbz as i64]),
                ("tora", vec![rd32(img, tora as usize) as i64]),
            ],
            others: vec![
                ("Monolith interval setter", setter),
                ("BF2 EventManager binding", bind),
                ("BF2 SceneView setTimeScale", sv_set),
                ("Monolith frame wait", wait),
                ("BF2 Tiger! Tiger! update", tora),
            ],
        },
    ))
}

/// Scale BF2's FieldManager and SceneView timing to the native interval, holding active events and Tiger! Tiger! at 30 Hz.
fn simulation_step(ctx: &mut StubCtx) -> Res<()> {
    /// `x9` = the pointer in the GOT slot
    fn got(ctx: &mut StubCtx, slot: i64) -> Res<()> {
        let w = asm::adrp(9, ctx.here(), slot)?;
        ctx.emit(w);
        ctx.emit(ldrx(9, 9, ((slot & 0xfff) / 8) as u32));
        Ok(())
    }
    fn emit(ctx: &mut StubCtx, words: &[u32]) {
        for &w in words {
            ctx.emit(w);
        }
    }
    fn back(ctx: &mut StubCtx, to: i64) -> Res<()> {
        let w = b(ctx.here(), to)?;
        ctx.emit(w);
        Ok(())
    }
    fn detour(ctx: &mut StubCtx, site: i64, entry: i64, why: &str) -> Res<()> {
        let w = b(site, entry)?;
        ctx.put(site, &[w], why);
        Ok(())
    }
    let [
        Some(setter),
        Some(bind),
        Some(sv_set),
        Some(wait),
        Some(tora),
    ] = [
        "Monolith interval setter",
        "BF2 EventManager binding",
        "BF2 SceneView setTimeScale",
        "Monolith frame wait",
        "BF2 Tiger! Tiger! update",
    ]
    .map(|label| ctx.other(label))
    else {
        return Ok(());
    };
    let pair = |ctx: &StubCtx, key: &str| ctx.found_get(key).map(|v| (v[0], v[1]));
    let (itv, em, cbz) = (
        pair(ctx, "interval")?,
        pair(ctx, "event manager")?,
        pair(ctx, "wait")?,
    );
    let tora_word = ctx.found_get("tora")?[0] as u32;
    let interval = ctx.address(setter + itv.0, Some(setter + itv.1))?;
    let events = ctx.address(bind + em.0, Some(bind + em.1))?;
    if interval % 8 != 0 || events % 8 != 0 {
        return Err(Fail::new("AssertionError"));
    }
    let (pre, scratch) = (ctx.base, ctx.scratch);
    let scale_branch = pre + 0xc8;
    let (wait_cbz, wait_reg) = (wait + cbz.0, cbz.1 as u32 & 31);

    ctx.site(pre, "28004039")?; // ldrb w8, [x1]
    ctx.site(scale_branch, "0d010054")?; // b.le +0x20
    ctx.site(sv_set, "080840f9")?; // ldr x8, [x0, #0x10]
    ctx.site(wait_cbz, &word_hex(cbz.1 as u32))?;
    ctx.site(tora, &word_hex(tora_word))?;

    // 1) FieldManager::preUpdate entry: the nominal fps (60 / 30) to [x0, #0x14]; active EventManager scenes ([EventManager + 0x1c] & 1) stay at 30 Hz.
    //    Only x8 (overwritten by the original ldrb), x9, x10 and the flags are clobbered.
    let entry = ctx.here();
    got(ctx, interval)?;
    emit(
        ctx,
        &[
            0xb9400129, // ldr w9, [x9]
            0x7100053f, // cmp w9, #1
            0x54000121, // b.ne mode_30
        ],
    );
    got(ctx, events)?;
    emit(
        ctx,
        &[
            0xf9400129, // ldr x9, [x9]            g_eventManager
            0xb4000069, // cbz x9, mode_60
            0x3940712a, // ldrb w10, [x9, #0x1c]
            0x3700006a, // tbnz w10, #0, mode_30
            0x52a84e09, // mode_60: mov w9, #0x42700000 (60.0f)
            0x14000002, // b apply
            0x52a83e09, // mode_30: mov w9, #0x41f00000 (30.0f)
            0xb9001409, // apply: str w9, [x0, #0x14]
            0x39400028, // ldrb w8, [x1]           (original)
        ],
    );
    back(ctx, pre + 4)?;
    detour(
        ctx,
        pre,
        entry,
        "FieldManager::preUpdate: update nominal fps from native interval",
    )?;

    // 2) FieldManager::preUpdate, unchanged scale: always refresh raw_dt (+0x78) and scaled_dt (+0x7c) from [x0, #0x14], keeping s0 (the current scale) and its 1e-6 deadband.
    let entry = ctx.here();
    emit(
        ctx,
        &[
            0x540000ec, // b.gt changed
            0xbd401402, // ldr s2, [x0, #0x14]
            0x1e2e1003, // fmov s3, #1.0
            0x1e221862, // fdiv s2, s3, s2
            0x1e220803, // fmul s3, s0, s2
            0x2d0f0c02, // stp s2, s3, [x0, #0x78]
        ],
    );
    back(ctx, scale_branch + 0x20)?;
    back(ctx, scale_branch + 4)?; // changed:
    detour(
        ctx,
        scale_branch,
        entry,
        "FieldManager::preUpdate: recompute UpdateInfo dt every frame",
    )?;

    // 3) SceneView::setTimeScale(x0, s0): halve the caller's time scale at a one-vsync interval outside active EventManager scenes, keeping pause (0.0) and slow motion.
    //    x8, x9, s1 and the flags are caller-saved scratch at the function's entry.
    let entry = ctx.here();
    got(ctx, interval)?;
    emit(ctx, &[0xb9400129, 0x7100053f, 0x54000121]); // ldr w9, [x9]; cmp w9, #1; b.ne store_sv
    got(ctx, events)?;
    emit(
        ctx,
        &[
            0xf9400129, // ldr x9, [x9]
            0xb4000069, // cbz x9, half_sv
            0x39407128, // ldrb w8, [x9, #0x1c]
            0x37000068, // tbnz w8, #0, store_sv
            0x1e2c1001, // half_sv: fmov s1, #0.5
            0x1e210800, // fmul s0, s0, s1
            0xf9400808, // store_sv: ldr x8, [x0, #0x10] (original)
        ],
    );
    back(ctx, sv_set + 4)?;
    detour(
        ctx,
        sv_set,
        entry,
        "SceneView::setTimeScale: halve renderer step at a one-vsync interval",
    )?;

    // 4) ml::DevGraph::wait: two vsyncs (30 fps) for active EventManager scenes at an interval of 1, the 30 Hz of the evt:: cutscene player.
    //    x8, x9 and the flags are dead right after context->period()'s blr x8.
    let entry = ctx.here();
    emit(
        ctx,
        &[
            0x34000140 | wait_reg,      // cbz wR, wait_two
            0x7100041f | wait_reg << 5, // cmp wR, #1
            0x540000e1,                 // b.ne wait_mul
        ],
    );
    got(ctx, events)?;
    emit(
        ctx,
        &[
            0xf9400129, // ldr x9, [x9]
            0xb4000069, // cbz x9, wait_mul
            0x39407128, // ldrb w8, [x9, #0x1c]
            0x37000048, // tbnz w8, #0, wait_two
        ],
    );
    back(ctx, wait_cbz + 4)?; // wait_mul:
    back(ctx, wait_cbz + 0x14)?; // wait_two:
    detour(
        ctx,
        wait_cbz,
        entry,
        "ml::DevGraph::wait: hold active BF2 events at 30 fps",
    )?;

    // 5) Tiger! Tiger!: every second frame at a one-vsync interval (as the Switch 2 Edition 3.0.1).
    let entry = ctx.here();
    got(ctx, interval)?;
    emit(ctx, &[0xb9400129, 0x7100053f, 0x540000c1]); // ldr w9, [x9]; cmp w9, #1; b.ne run_orig
    let w = asm::adrp(9, ctx.here(), scratch)?;
    let lo = ((scratch & 0xfff) as u32) << 10;
    emit(
        ctx,
        &[
            w,
            0x3940012a | lo, // ldrb w10, [x9, #scratch]
            0x5200014a,      // eor w10, w10, #1
            0x3900012a | lo, // strb w10, [x9, #scratch]
            0x3400006a,      // cbz w10, skip_ret
            tora_word,       // run_orig: (original)
        ],
    );
    back(ctx, tora + 4)?;
    ctx.emit(0xd65f03c0); // skip_ret: ret
    detour(
        ctx,
        tora,
        entry,
        "Tiger! Tiger!: throttle update to 30 Hz at a one-vsync interval",
    )?;
    ctx.fps_ready = true;
    Ok(())
}
