use ibuilder_shadersplit::archive::{UE3_TAG, UE3_WRAPPED, ue3_body, ue3_package_ext, ue3_shaders};
use ibuilder_shadersplit::ctl::{CTL_MAGIC, GFX_MAGIC, St};
use ibuilder_shadersplit::error::Failure;

/// Bulletstorm: Duke of Switch Edition UE3 package header (file version 888, licensee 41).
const BULLETSTORM_HDR: [u8; 8] = [0xc1, 0x83, 0x2a, 0x9e, 0x78, 0x03, 0x29, 0x00];

fn make_nvn_shader(stage_nibble: u8, code_len: usize, ctl_len: usize) -> (Vec<u8>, Vec<u8>) {
    assert!(code_len >= 0x80 && ctl_len >= 0x880);
    let mut code = vec![0u8; code_len];
    code[..4].copy_from_slice(&GFX_MAGIC);
    // Graphics SPH at +0x30: type=1 (bits 0..5), version=3 (bits 5..10), stage in bits 10..14
    let sph0: u32 = 1 | (3 << 5) | ((stage_nibble as u32) << 10);
    code[0x30..0x34].copy_from_slice(&sph0.to_le_bytes());

    let mut ctl = vec![0u8; ctl_len];
    ctl[..4].copy_from_slice(&CTL_MAGIC);
    ctl[0x20..0x24].copy_from_slice(&(ctl_len as u32).to_le_bytes());
    ctl[0x704..0x708].copy_from_slice(&(code_len as u32).to_le_bytes());
    (code, ctl)
}

fn append_two_array_record(out: &mut Vec<u8>, code: &[u8], ctl: &[u8]) {
    out.extend_from_slice(&(code.len() as u32).to_le_bytes());
    out.extend_from_slice(code);
    out.extend_from_slice(&(ctl.len() as u32).to_le_bytes());
    out.extend_from_slice(ctl);
}

fn lz4_chunk(blocks: &[(&[u8], bool)], block_size: u32) -> Vec<u8> {
    let mut compressed_blocks = Vec::with_capacity(blocks.len());
    let mut total_c = 0u32;
    let mut total_u = 0u32;
    for &(raw, force_stored) in blocks {
        let comp = if force_stored {
            raw.to_vec()
        } else {
            lz4_flex::block::compress(raw)
        };
        assert!(comp.len() <= raw.len() || force_stored);
        total_c += comp.len() as u32;
        total_u += raw.len() as u32;
        compressed_blocks.push((comp, raw.len() as u32));
    }
    let mut out = Vec::new();
    out.extend_from_slice(&UE3_TAG);
    out.extend_from_slice(&block_size.to_le_bytes());
    out.extend_from_slice(&total_c.to_le_bytes());
    out.extend_from_slice(&total_u.to_le_bytes());
    for (comp, u) in &compressed_blocks {
        out.extend_from_slice(&(comp.len() as u32).to_le_bytes());
        out.extend_from_slice(&u.to_le_bytes());
    }
    for (comp, _) in &compressed_blocks {
        out.extend_from_slice(comp);
    }
    out
}

#[test]
fn bulletstorm_chunked_lz4_package_and_two_array_shaders() {
    let mut summary = BULLETSTORM_HDR.to_vec();
    // Minimal summary padding (e.g. "None\0" + flags) before the first compressed chunk
    summary.extend_from_slice(&[0u8; 0x60]);

    let (vs_code, vs_ctl) = make_nvn_shader(1, 0x100, 0x980); // VS (stage nibble 1 -> Vs)
    let (fs_code, fs_ctl) = make_nvn_shader(5, 0x200, 0x980); // FS (stage nibble 5 -> Fs)

    let mut payload = vec![0xaa; 0x40];
    append_two_array_record(&mut payload, &vs_code, &vs_ctl);
    payload.extend_from_slice(&[0xbb; 0x20]);
    append_two_array_record(&mut payload, &fs_code, &fs_ctl);

    let bs = 0x1000u32;
    let b0 = &payload[..payload.len().min(bs as usize)];
    let b1 = &payload[b0.len()..];
    let mut pkg = summary.clone();
    if b1.is_empty() {
        pkg.extend_from_slice(&lz4_chunk(&[(b0, false)], bs));
    } else {
        pkg.extend_from_slice(&lz4_chunk(&[(b0, false), (b1, false)], bs));
    }
    // Trailing zero padding (like cooked Switch packages)
    pkg.extend_from_slice(&[0u8; 64]);

    assert!(ue3_package_ext(&pkg, ".xxx"));
    let body = ue3_body(&pkg, "/StormGame/CookedSwitch/BSStart.xxx", None).unwrap();
    assert_eq!(&body[..summary.len()], &summary[..]);
    assert_eq!(&body[summary.len()..], &payload[..]);

    let shaders = ue3_shaders(&body, "/StormGame/CookedSwitch/BSStart.xxx").unwrap();
    assert_eq!(shaders.len(), 2);
    assert_eq!(shaders[0].st, St::Vs);
    assert_eq!(shaders[0].code, vs_code);
    assert_eq!(shaders[0].ctl, vs_ctl);
    assert_eq!(shaders[1].st, St::Ps);
    assert_eq!(shaders[1].code, fs_code);
    assert_eq!(shaders[1].ctl, fs_ctl);
}

#[test]
fn bulletstorm_wrapped_lz4_package_probes_block0_and_decodes_all_blocks() {
    let (vs_code, vs_ctl) = make_nvn_shader(1, 0x100, 0x980);
    let bs = 0x20000usize;

    let mut blk0 = BULLETSTORM_HDR.to_vec();
    blk0.resize(bs, 0x11);
    let mut blk1 = vec![0x22u8; 0x100];
    append_two_array_record(&mut blk1, &vs_code, &vs_ctl);
    blk1.resize(0x2000, 0x33);

    let pkg = lz4_chunk(&[(&blk0, false), (&blk1, false)], bs as u32);
    assert!(pkg.starts_with(&UE3_WRAPPED));
    assert!(ue3_package_ext(&pkg, ".xxx"));

    let body = ue3_body(&pkg, "/StormGame/CookedSwitch/Engine.xxx", None).unwrap();
    assert_eq!(body.len(), blk0.len() + blk1.len());
    assert_eq!(&body[..blk0.len()], &blk0[..]);
    assert_eq!(&body[blk0.len()..], &blk1[..]);

    let shaders = ue3_shaders(&body, "/StormGame/CookedSwitch/Engine.xxx").unwrap();
    assert_eq!(shaders.len(), 1);
    assert_eq!(shaders[0].st, St::Vs);
    assert_eq!(shaders[0].code, vs_code);
    assert_eq!(shaders[0].ctl, vs_ctl);
}

#[test]
fn wrapped_non_lz4_package_still_requests_oodle() {
    let fake_oodle = vec![0x8c, 0x0a, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06];
    let bs = 0x20000u32;
    let raw_len = 0x100u32;
    let mut pkg = Vec::new();
    pkg.extend_from_slice(&UE3_TAG);
    pkg.extend_from_slice(&bs.to_le_bytes());
    pkg.extend_from_slice(&(fake_oodle.len() as u32).to_le_bytes());
    pkg.extend_from_slice(&raw_len.to_le_bytes());
    pkg.extend_from_slice(&(fake_oodle.len() as u32).to_le_bytes());
    pkg.extend_from_slice(&raw_len.to_le_bytes());
    pkg.extend_from_slice(&fake_oodle);

    let err = ue3_body(&pkg, "/BmGame/CookedSwitch/BmGame.xxx", None).unwrap_err();
    assert!(
        matches!(err, Failure::Unsupported(_)),
        "expected Unsupported (Oodle), got {err:?}"
    );
}
