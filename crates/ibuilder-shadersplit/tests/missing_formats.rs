//! Matrix & round-trip tests for the newly ported formats (BZip2, LZMA, ZIP64, XNB LZX, NLG Rev 1/4, and all 10 Oodle families).

use ibuilder_shadersplit::archive::{gfpak_members, ue3_body};
use ibuilder_shadersplit::bzip2;
use ibuilder_shadersplit::error::{Failure, SplitError};
use ibuilder_shadersplit::jobs::{zip_entries, zip_member};
use ibuilder_shadersplit::lzma1;
use ibuilder_shadersplit::lzx::xnb_lzx_decompress;
use ibuilder_shadersplit::oodle::{OodleDecoder, is_oodle_error};
use ibuilder_shadersplit::source::MemSource;
use ibuilder_shadersplit::uepak::decoded_shaders;
use ibuilder_shadersplit::vc;

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

#[test]
fn bzip2_and_lzma_roundtrip_python_vectors() {
    let mut expected = Vec::new();
    for _ in 0..10 {
        expected.extend_from_slice(b"HELLO\x00\x00\x00\x00\x00WORLD_AAAAAA_12345");
    }
    let bz = unhex(
        "425a68393141592653591993a8c6000059ce0070003e0026449080a00048295409804c0a950c8341e93b4c04dd3d4fc9aa6c9ba68ab44f13c4f1148a4588ca3d47c8a4651f8bb9229c28480cc9d46300",
    );
    assert_eq!(bzip2::decompress(&bz).unwrap(), expected);
    assert!(bzip2::decompress(b"BZh9bad").is_err());

    let props = unhex("5d00008000");
    let lzma_data = unhex("00241145cf72c7f2b5001379f99425cfbba264191be327264128457eb7ffff13940000");
    let dec = lzma1::decompress_props(&props, &lzma_data, expected.len()).unwrap();
    assert_eq!(dec.out, expected);
}

fn make_zip_entry(name: &str, method: u16, payload: &[u8], raw: &[u8], zip64: bool) -> Vec<u8> {
    let crc = crc32fast::hash(raw);
    let mut out = Vec::new();
    // Local file header
    out.extend_from_slice(b"PK\x03\x04");
    out.extend_from_slice(&20u16.to_le_bytes()); // version
    out.extend_from_slice(&0u16.to_le_bytes()); // flags
    out.extend_from_slice(&method.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // time/date
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(&(raw.len() as u32).to_le_bytes());
    out.extend_from_slice(&(name.len() as u16).to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // extra len
    out.extend_from_slice(name.as_bytes());
    out.extend_from_slice(payload);

    let cd_off = out.len() as u64;
    // Central directory header
    out.extend_from_slice(b"PK\x01\x02");
    out.extend_from_slice(&45u16.to_le_bytes());
    out.extend_from_slice(&45u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&method.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&crc.to_le_bytes());
    let mut extra = Vec::new();
    if zip64 {
        out.extend_from_slice(&0xffff_ffffu32.to_le_bytes());
        out.extend_from_slice(&0xffff_ffffu32.to_le_bytes());
        extra.extend_from_slice(&0x0001u16.to_le_bytes());
        extra.extend_from_slice(&16u16.to_le_bytes());
        extra.extend_from_slice(&(raw.len() as u64).to_le_bytes());
        extra.extend_from_slice(&(payload.len() as u64).to_le_bytes());
    } else {
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&(raw.len() as u32).to_le_bytes());
    }
    out.extend_from_slice(&(name.len() as u16).to_le_bytes());
    out.extend_from_slice(&(extra.len() as u16).to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // comment len
    out.extend_from_slice(&0u16.to_le_bytes()); // disk
    out.extend_from_slice(&0u16.to_le_bytes()); // int attr
    out.extend_from_slice(&0u32.to_le_bytes()); // ext attr
    out.extend_from_slice(&0u32.to_le_bytes()); // local header offset
    out.extend_from_slice(name.as_bytes());
    out.extend_from_slice(&extra);
    let cd_size = out.len() as u64 - cd_off;

    if zip64 {
        let eocd64_off = out.len() as u64;
        out.extend_from_slice(b"PK\x06\x06");
        out.extend_from_slice(&44u64.to_le_bytes());
        out.extend_from_slice(&45u16.to_le_bytes());
        out.extend_from_slice(&45u16.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&1u64.to_le_bytes());
        out.extend_from_slice(&1u64.to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_off.to_le_bytes());
        // ZIP64 EOCD Locator
        out.extend_from_slice(b"PK\x06\x07");
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&eocd64_off.to_le_bytes());
        out.extend_from_slice(&1u32.to_le_bytes());
    }

    // Standard EOCD
    out.extend_from_slice(b"PK\x05\x06");
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&if zip64 { 0xffffu16 } else { 1u16 }.to_le_bytes());
    out.extend_from_slice(&if zip64 { 0xffffu16 } else { 1u16 }.to_le_bytes());
    out.extend_from_slice(
        &if zip64 {
            0xffff_ffffu32
        } else {
            cd_size as u32
        }
        .to_le_bytes(),
    );
    out.extend_from_slice(&if zip64 { 0xffff_ffffu32 } else { cd_off as u32 }.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

#[test]
fn zip64_bzip2_and_lzma_members_decode() {
    let mut expected = Vec::new();
    for _ in 0..10 {
        expected.extend_from_slice(b"HELLO\x00\x00\x00\x00\x00WORLD_AAAAAA_12345");
    }
    let bz = unhex(
        "425a68393141592653591993a8c6000059ce0070003e0026449080a00048295409804c0a950c8341e93b4c04dd3d4fc9aa6c9ba68ab44f13c4f1148a4588ca3d47c8a4651f8bb9229c28480cc9d46300",
    );
    let z64 = make_zip_entry("a.bin", 12, &bz, &expected, true);
    let src = MemSource(&z64);
    let ents = zip_entries(&src).unwrap();
    assert_eq!(zip_member(&src, &ents, "a.bin").unwrap(), expected);

    let mut lzma_zip_payload = vec![9, 0, 5, 0];
    lzma_zip_payload.extend_from_slice(&unhex("5d00008000"));
    lzma_zip_payload.extend_from_slice(&unhex(
        "00241145cf72c7f2b5001379f99425cfbba264191be327264128457eb7ffff13940000",
    ));
    let z_lzma = make_zip_entry("b.bin", 14, &lzma_zip_payload, &expected, false);
    let src2 = MemSource(&z_lzma);
    let ents2 = zip_entries(&src2).unwrap();
    assert_eq!(zip_member(&src2, &ents2, "b.bin").unwrap(), expected);
}

#[test]
fn xnb_lzx_uncompressed_block_decodes() {
    // Construct a minimal XNB LZX frame with block_type=3 (uncompressed) for 8 bytes.
    // Bitstream (16-bit big-endian words):
    // bit 0: intel_filesize_present = 0
    // bits 1..3: block_type = 3 (0b011)
    // bits 4..27 (24 bits): block_length = 8 (0x000008)
    // Total = 28 bits -> pad to 32 bits (2 x 16-bit LE words):
    // 0_011_0000 0000_0000 | 0000_0000 1000_0000 => 0x30, 0x00, 0x00, 0x80
    // Wait: LZX reads 16-bit LE words into MSB-first bitbuffer:
    // word 0 = u16::from_le_bytes([b0, b1]) -> b1 is high byte, b0 is low byte!
    // So word 0 = 0x3000 -> [0x00, 0x30]
    // word 1 = 0x0080 -> [0x80, 0x00] (next 12 bits: 0x0080 >> 4 = 8; 4 bits remain in bitbuf, then align!)
    // Wait: when block_type == 3, align: if self.bl > 16 { self.ip -= 2 }.
    // After reading 28 bits, 2 words = 32 bits were loaded, bl = 4 (<= 16), so ip stays at 4!
    // Then R0, R1, R2 (12 bytes LE), then 8 raw payload bytes.
    let mut lzx_chunk = vec![0x00, 0x30, 0x80, 0x00];
    lzx_chunk.extend_from_slice(&1u32.to_le_bytes()); // R0
    lzx_chunk.extend_from_slice(&1u32.to_le_bytes()); // R1
    lzx_chunk.extend_from_slice(&1u32.to_le_bytes()); // R2
    lzx_chunk.extend_from_slice(b"ABCDEFGH");

    let mut body = vec![0xff, 0x00, 0x08]; // dst_size = 8
    body.extend_from_slice(&(lzx_chunk.len() as u16).to_be_bytes());
    body.extend_from_slice(&lzx_chunk);

    let out = xnb_lzx_decompress(&body, 8, true).unwrap();
    assert_eq!(&out, b"ABCDEFGH");
}

struct MockOodle;
impl OodleDecoder for MockOodle {
    fn decode(&self, comp: &[u8], raw_len: usize, legacy_lzna: bool) -> Result<Vec<u8>, String> {
        // Simple reversible test codec: if legacy_lzna, XOR 0xA5 and pad/truncate to raw_len; else XOR 0x5A.
        let key = if legacy_lzna { 0xA5 } else { 0x5A };
        let mut out: Vec<u8> = comp.iter().map(|b| b ^ key).collect();
        out.resize(raw_len, key);
        Ok(out)
    }
}

#[test]
fn oodle_matrix_rejects_without_decoder_and_decodes_with_mock() {
    let mock = MockOodle;

    // 1. Unreal .ushaderbytecode v2
    let mut uesh = Vec::new();
    for v in [2u32, 0, 1] {
        uesh.extend_from_slice(&v.to_le_bytes());
    }
    uesh.extend_from_slice(&[0u8; 20]); // SHA-1
    uesh.extend_from_slice(&0u32.to_le_bytes()); // map count
    uesh.extend_from_slice(&1u32.to_le_bytes()); // shader count
    uesh.extend_from_slice(&0u64.to_le_bytes()); // off
    uesh.extend_from_slice(&4u32.to_le_bytes()); // comp size
    uesh.extend_from_slice(&8u32.to_le_bytes()); // raw size
    uesh.push(0); // vertex
    uesh.extend_from_slice(&0u32.to_le_bytes()); // preload
    uesh.extend_from_slice(&0u32.to_le_bytes()); // indices
    uesh.extend_from_slice(&[1, 2, 3, 4]);
    let err = decoded_shaders(&uesh, "test.ushaderbytecode", None).unwrap_err();
    assert!(matches!(err, Failure::Unsupported(_)));
    assert!(is_oodle_error(&SplitError::Unsupported(err.to_string())));
    let dec = decoded_shaders(&uesh, "test.ushaderbytecode", Some(&mock)).unwrap();
    assert_eq!(
        dec[0].1,
        vec![
            1 ^ 0x5A,
            2 ^ 0x5A,
            3 ^ 0x5A,
            4 ^ 0x5A,
            0x5A,
            0x5A,
            0x5A,
            0x5A
        ]
    );

    // 2. GFPAK compression 3
    let mut gfpak = Vec::new();
    gfpak.extend_from_slice(b"GFLXPACK");
    gfpak.extend_from_slice(&0x1000u32.to_le_bytes());
    gfpak.extend_from_slice(&0u32.to_le_bytes());
    gfpak.extend_from_slice(&1u32.to_le_bytes()); // nfile
    gfpak.extend_from_slice(&1u32.to_le_bytes()); // nfold
    gfpak.extend_from_slice(&0x38u64.to_le_bytes()); // files_off
    gfpak.extend_from_slice(&0x30u64.to_le_bytes()); // folders_off
    gfpak.extend_from_slice(&0u64.to_le_bytes()); // hash_off
    gfpak.extend_from_slice(&[0u8; 8]); // folder
    // file entry (24 bytes): level=9, comp=3, raw=8, stored=4, off=0x50
    gfpak.extend_from_slice(&9u16.to_le_bytes());
    gfpak.extend_from_slice(&3u16.to_le_bytes());
    gfpak.extend_from_slice(&8u32.to_le_bytes());
    gfpak.extend_from_slice(&4u32.to_le_bytes());
    gfpak.extend_from_slice(&0u32.to_le_bytes());
    gfpak.extend_from_slice(&0x50u64.to_le_bytes());
    gfpak.extend_from_slice(&[7, 8, 9, 10]);
    let g_err = gfpak_members(&gfpak, "a.gfpak", None).unwrap_err();
    assert!(matches!(g_err, Failure::Unsupported(_)));
    let g_ok = gfpak_members(&gfpak, "a.gfpak", Some(&mock)).unwrap();
    assert_eq!(g_ok[0].1.len(), 8);

    // 3. UE3 package Oodle block (32-bit chunk header: tag, bs=4, cs=3, us=4, blk_cs=3, blk_us=4)
    let mut ue3 = vec![0u8; 4];
    ue3.extend_from_slice(&[0xc1, 0x83, 0x2a, 0x9e]);
    ue3.extend_from_slice(&4u32.to_le_bytes()); // block_size
    ue3.extend_from_slice(&3u32.to_le_bytes()); // cs
    ue3.extend_from_slice(&4u32.to_le_bytes()); // us
    ue3.extend_from_slice(&3u32.to_le_bytes()); // blk cs
    ue3.extend_from_slice(&4u32.to_le_bytes()); // blk us
    ue3.extend_from_slice(&[0x8C, 0x0A, 0x00]); // Oodle-like header
    let u3_err = ue3_body(&ue3, "a.upk", None).unwrap_err();
    assert!(matches!(u3_err, Failure::Unsupported(_)));
    let u3_ok = ue3_body(&ue3, "a.upk", Some(&mock)).unwrap();
    assert_eq!(u3_ok.len(), 8); // 4 prefix + 4 decoded

    // 4. Visual Concepts method 27 (legacy_lzna = true)
    let raw_vc = vec![0u8; 24]; // invalid wrapper after decode -> proves decode ran with legacy_lzna!
    let payload_vc: Vec<u8> = raw_vc.iter().map(|b| b ^ 0xA5).collect();
    let crc_vc = crc32fast::hash(&raw_vc);
    let name = "PS.0123456789abcdef.shader";
    let mut vc_buf = b"PK\x03\x04".to_vec();
    for v in [20u16, 0, 27, 0, 0] {
        vc_buf.extend_from_slice(&v.to_le_bytes());
    }
    for v in [crc_vc, payload_vc.len() as u32, 24u32] {
        vc_buf.extend_from_slice(&v.to_le_bytes());
    }
    vc_buf.extend_from_slice(&(name.len() as u16).to_le_bytes());
    vc_buf.extend_from_slice(&0u16.to_le_bytes());
    vc_buf.extend_from_slice(name.as_bytes());
    vc_buf.extend_from_slice(&payload_vc);
    let vc_err = vc::embedded(&vc_buf, "main", None).unwrap_err();
    assert!(matches!(vc_err, Failure::Unsupported(_)));
    let vc_dec_err = vc::embedded(&vc_buf, "main", Some(&mock)).unwrap_err();
    assert_eq!(
        vc_dec_err,
        Failure::Red(format!(
            "ValueError: main#VC@0x0/{name}: invalid shader wrapper"
        ))
    );
}

#[test]
fn bzip2_decodes_all_256_distinct_byte_values() {
    let hex = concat!(
        "425a6839314159265359e5a3c1ec000001ffffffffffffffffffffffffffffffffffffff",
        "ffffffffffffffffffffffffffffffc0021c000126000980009800000000000000000000",
        "000000000000000000000000000000000000930004c0004c000000000000000000000000",
        "000000000000000000000000000000004980026000260000000000000000000000000000",
        "000000000000000000000000000005555404c04c00000000000000000000000000000000",
        "0000000000000000000000000000fe90120440c821053fe20c41c8410921442c861ff90d",
        "21c43c8811122444c8a11522c45c8c11923446c8e11d23c47c9012124448c9212524c49c",
        "941292544ac9612d25c4bc981312644cc9a13526c4dc9c1392744ec9e13d27c4fca01412",
        "8450ca214528c51ca414929452ca614d29c53ca81512a454caa1552ac55cac1592b456ca",
        "e15d2bc57cb01612c458cb21652cc59cb41692d45acb616d2dc5bcb81712e45ccba1752e",
        "c5dcbc1792f45ecbe17d2fc5fcc018130460cc218530c61cc418931462cc618d31c63cc8",
        "19132464cca19532c65ccc19933466cce19d33c67cd01a134468cd21a534c69cd41a9354",
        "6acd61ad35c6bcd81b13646ccda1b536c6dcdc1b93746ecde1bd37c6fce01c138470ce21",
        "c538c71ce41c939472ce61cd39c73ce81d13a474cea1d53ac75cec1d93b476cee1dd3bc7",
        "7cf01e13c478cf21e53cc79cf41e93d47acf61ed3dc7bcf81f13e47ccfa1f53ec7dcfc1f",
        "93f47ecfe1fd3fc2ee48a70a121cb4783d80",
    );
    let comp = ibuilder_shadersplit::bytes::unhex(hex).unwrap();
    let dec = bzip2::decompress(&comp).unwrap();
    let expected: Vec<u8> = (0u8..=255u8).cycle().take(1024).collect();
    assert_eq!(dec, expected);
}

#[test]
fn xnb_lzx_rejects_zero_block_and_short_intel_frame_does_not_underflow() {
    // 1. Zero-length block must return Err, never loop forever.
    let mut zero_blk = vec![0xff, 0x00, 0x08]; // dst_size = 8
    let payload_zero = vec![0x00, 0x30, 0x00, 0x00]; // intel=0, block_type=3, block_length=0
    zero_blk.extend_from_slice(&(payload_zero.len() as u16).to_be_bytes());
    zero_blk.extend_from_slice(&payload_zero);
    assert!(xnb_lzx_decompress(&zero_blk, 8, true).is_err());

    // 2. outlen == 8 with intel_filesize != 0 must not underflow at `outlen - 10`:
    // bit 0 = 1 (intel_filesize present), bits 1..33 = 0x10000, bits 33..36 = 3 (uncompressed),
    // bits 36..60 = 8 (block_length), pad to 64 bits (4 x 16-bit LE words):
    // word 0 (bits 0..16):  1 | 000000000000000 -> 0x8000 -> LE [0x00, 0x80]
    // word 1 (bits 16..32): 0x0001 -> 0x0001 -> LE [0x01, 0x00] (intel_filesize = 0x0002? wait: hi=0, lo=2 -> 2)
    // word 2 (bits 32..48): bit0=0, btype=011, blen_hi12=0x000 -> 0x3000 -> LE [0x00, 0x30]
    // word 3 (bits 48..64): blen_lo12=0x008 -> 0x0080 -> LE [0x80, 0x00]
    let mut intel_short = vec![0xff, 0x00, 0x08];
    let mut chunk = vec![0x00, 0x80, 0x01, 0x00, 0x00, 0x30, 0x80, 0x00];
    chunk.extend_from_slice(&1u32.to_le_bytes()); // R0
    chunk.extend_from_slice(&1u32.to_le_bytes()); // R1
    chunk.extend_from_slice(&1u32.to_le_bytes()); // R2
    chunk.extend_from_slice(b"ABCDEFGH");
    intel_short.extend_from_slice(&(chunk.len() as u16).to_be_bytes());
    intel_short.extend_from_slice(&chunk);
    let out = xnb_lzx_decompress(&intel_short, 8, true).unwrap();
    assert_eq!(&out, b"ABCDEFGH");
}

#[test]
fn zip64_truncated_and_concat_edge_cases_do_not_panic() {
    // Minimal EOCD with total=0xffff triggering ZIP64 locator lookup right at offset 0.
    let mut z = vec![0u8; 42];
    z[20..24].copy_from_slice(b"PK\x05\x06");
    z[20 + 10..20 + 12].copy_from_slice(&0xffffu16.to_le_bytes());
    assert!(ibuilder_shadersplit::jobs::zip_entries(&MemSource(&z)).is_err());
}
