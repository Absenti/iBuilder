//! Pikmin 4 main (0100B7C00933A000): `MATCH_STUBS` of `dm/games/0100B7C00933A000/patches.py`.

use crate::Res;
use crate::matching::{Image, MatchError};
use crate::stubs::{Found, RulePort, StubCtx};
use crate::stubs_games::{GamePort, word_hex};
use ibuilder_a64::asm::{self, b};
use ibuilder_a64::bits::rd32;

pub static PORT: GamePort = GamePort {
    profile: "0100B7C00933A000",
    digest: "8b2a14873f48a9d4",
    frame_step: &[],
    stubs: &[],
    match_frame_step: &[],
    match_stubs: &[(
        "main",
        &[RulePort {
            stub: sequence_fade_rate,
            find: None,
            locate: Some(locate_sequence_fade_rate),
        }],
    )],
};

fn locate_sequence_fade_rate(module: &mut Image) -> Result<(i64, Found), MatchError> {
    // Locate the cutscene fade duration scheduler (no FDE in 1.1.1 / 1.0.0):
    // verify the sequence-player null check (ldr x9, [x19, #0x38]; cbz x9), the
    // neighboring CurrentTime/EndTime accesses (+0x474/+0x478/+0x594), and the
    // 7-instruction engine-rate window before truncation.
    let img = module.image;
    let text_end = (module.text_end as usize).min(img.len());
    let mut hits = Vec::new();
    let mut at = 0x48usize;
    while at + 28 <= text_end {
        if rd32(img, at) == 0x1e22_4c29 && rd32(img, at + 4) == 0xb940_0115 {
            let adrp_w = rd32(img, at + 8);
            let ldr_w = rd32(img, at + 12);
            let w4 = rd32(img, at + 16);
            let w5 = rd32(img, at + 20);
            let w6 = rd32(img, at + 24);
            if (adrp_w & 0x9f00_001f) == 0x9000_0008
                && (ldr_w & 0xffc0_03ff) == 0xf940_0108
                && (w4, w5, w6) == (0xbd47_a901, 0x1e21_0800, 0x1e38_0016)
            {
                let mut pre = [0u32; 18];
                for (k, slot) in pre.iter_mut().enumerate() {
                    *slot = rd32(img, at - 0x48 + k * 4);
                }
                let has_player = pre
                    .windows(2)
                    .any(|w| w[0] == 0xf940_1e69 && (w[1] & 0xff00_001f) == 0xb400_0009);
                if has_player
                    && pre.contains(&0x9116_5128)
                    && pre.contains(&0xbd44_7921)
                    && pre.contains(&0x9111_d128)
                {
                    hits.push(at as i64);
                }
            }
        }
        at += 4;
    }
    if hits.len() != 1 {
        return Err(MatchError(format!(
            "expected 1 Pikmin 4 sequence fade scheduler site, found {}",
            hits.len()
        )));
    }
    let site = hits[0];
    let orig: Vec<i64> = (0..7)
        .map(|k| rd32(img, site as usize + k * 4) as i64)
        .collect();
    Ok((
        site,
        Found {
            values: vec![("orig", orig)],
            others: Vec::new(),
        },
    ))
}

/// The fade duration is in seconds. The end and current positions are in sequence frames, so use the playback position's input FFrameRate.
/// Enter before the two instructions that prepare the normal sequence end. The alternate path joins at the second instruction and keeps its clock.
fn sequence_fade_rate(ctx: &mut StubCtx) -> Res<()> {
    let site = ctx.base;
    let orig_hex: String = ctx
        .found_get("orig")?
        .iter()
        .map(|&w| word_hex(w as u32))
        .collect();
    ctx.site(site, &orig_hex)?;
    let start = ctx.here();
    ctx.emit(0x1e224c29); // fcsel s9,s1,s2,mi: original end subframe
    ctx.emit(0xb9400115); // ldr w21,[x8]: original end frame
    ctx.emit(asm::ldrx(8, 19, 0x38 / 8)); // the sequence player tested above
    for word in [
        0xb9458109u32, // ldr w9,[x8,#0x580]: numerator
        0xb9458508,    // ldr w8,[x8,#0x584]: denominator
        0x1e220121,    // scvtf s1,w9
        0x1e220102,    // scvtf s2,w8
        0x1e221821,    // fdiv s1,s1,s2
        0x1e210800,    // fmul s0,s0,s1: fade duration in sequence frames
    ] {
        ctx.emit(word);
    }
    let w = b(ctx.here(), site + 0x18)?; // original truncation and comparison
    ctx.emit(w);
    let w = b(site, start)?;
    ctx.put(
        site,
        &[w],
        "cutscene fade scheduling uses the sequence frame rate",
    );
    Ok(())
}
