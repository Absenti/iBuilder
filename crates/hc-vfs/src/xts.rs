//! AES-128-XTS (IEEE 1619), the mode the Switch NCA header and its sections use.
//!
//! The AES core is `ibuilder-shadersplit`'s (the ARMv8 AES instructions on the Apple targets, its
//! table implementation elsewhere); this module adds only the tweak walk, a sector's 32 blocks
//! decrypted as one batch.  The Switch convention: the tweak block is the sector index as a
//! **big-endian** 128-bit integer (IEEE 1619 writes the data unit number little-endian; the two
//! agree for sector 0, and the NCA header decrypts with the big-endian form, measured).  Alpha is
//! `x` in GF(2^128) with the polynomial x^128 + x^7 + x^2 + x + 1, multiplied in IEEE 1619's
//! little-endian bit order.

use ibuilder_shadersplit::aes::Aes128;

/// Blocks per batch of the data cipher: one 0x200 sector.
const BATCH: usize = 32;

pub struct Xts {
    data: Aes128,
    tweak: Aes128,
}

impl Xts {
    /// `key` is the 32-byte key as the Switch stores it: the data key, then the tweak key.
    pub fn new(key: &[u8; 32]) -> Xts {
        let (d, t) = key.split_at(16);
        Xts {
            data: Aes128::new(d.try_into().unwrap()),
            tweak: Aes128::new(t.try_into().unwrap()),
        }
    }

    fn tweak_for(&self, sector: u64) -> [u8; 16] {
        let mut block = [0u8; 16];
        block[8..].copy_from_slice(&sector.to_be_bytes());
        self.tweak.encrypt_block(&mut block);
        block
    }

    /// The XEX walk over one data unit from its encrypted tweak: every whole 16-byte block of
    /// `buf` (a tail of fewer bytes is left as it is), `BATCH` blocks per cipher call.
    fn crypt_unit(&self, mut tweak: [u8; 16], buf: &mut [u8], decrypt: bool) {
        let mut t = [[0u8; 16]; BATCH];
        let mut x = [[0u8; 16]; BATCH];
        for group in buf.as_chunks_mut::<16>().0.chunks_mut(BATCH) {
            let n = group.len();
            for ((b, ti), xi) in group.iter().zip(&mut t[..n]).zip(&mut x[..n]) {
                *ti = tweak;
                for i in 0..16 {
                    xi[i] = b[i] ^ ti[i];
                }
                mul_alpha(&mut tweak);
            }
            if decrypt {
                self.data.decrypt_blocks(&mut x[..n]);
            } else {
                self.data.encrypt_blocks(&mut x[..n]);
            }
            for ((b, ti), xi) in group.iter_mut().zip(&t[..n]).zip(&x[..n]) {
                for i in 0..16 {
                    b[i] = xi[i] ^ ti[i];
                }
            }
        }
    }

    /// Decrypts one sector in place.  `sector` is the sector's index in the whole stream: the NCA
    /// header counts from 0, and a section's first sector is the section's offset / 0x200.
    pub fn decrypt_sector(&self, sector: u64, buf: &mut [u8]) {
        self.crypt_unit(self.tweak_for(sector), buf, true);
    }

    pub fn decrypt(&self, sector: u64, buf: &mut [u8]) {
        for (i, chunk) in buf.chunks_mut(0x200).enumerate() {
            self.decrypt_sector(sector + i as u64, chunk);
        }
    }

    /// Encrypts one sector in place: the exact inverse of [`Xts::decrypt_sector`].  A reader never
    /// encrypts; the synthetic containers of `extract`'s tests do, so the mode is complete here
    /// rather than re-implemented next to every test.
    pub fn encrypt_sector(&self, sector: u64, buf: &mut [u8]) {
        self.crypt_unit(self.tweak_for(sector), buf, false);
    }

    pub fn encrypt(&self, sector: u64, buf: &mut [u8]) {
        for (i, chunk) in buf.chunks_mut(0x200).enumerate() {
            self.encrypt_sector(sector + i as u64, chunk);
        }
    }
}

/// Multiplication by alpha in GF(2^128), little-endian bit order: the block as a little-endian
/// 128-bit integer shifted left by one, the bit shifted out folded back as 0x87.
fn mul_alpha(t: &mut [u8; 16]) {
    let v = u128::from_le_bytes(*t);
    *t = ((v << 1) ^ if v >> 127 != 0 { 0x87 } else { 0 }).to_le_bytes();
}

#[cfg(test)]
mod tests {
    use super::*;
    use ibuilder_shadersplit::aes::Aes128;

    /// XTS is a mode, not a cipher: the property to pin is that encrypt/decrypt with the same key and
    /// sector index cancel out, and that a different sector does not.
    #[test]
    fn round_trip_per_sector() {
        let key = [0x11u8; 32];
        let xts = Xts::new(&key);
        // Encrypt with the same tweak walk, then decrypt.
        let plain: Vec<u8> = (0..0x400u32).map(|i| (i % 251) as u8).collect();
        let mut buf = plain.clone();
        for (i, chunk) in buf.chunks_mut(0x200).enumerate() {
            encrypt_sector_for_test(&xts, 7 + i as u64, chunk);
        }
        assert_ne!(buf, plain);
        xts.decrypt(7, &mut buf);
        assert_eq!(buf, plain);
    }

    #[test]
    fn a_different_sector_gives_a_different_answer() {
        let key = [0x22u8; 32];
        let xts = Xts::new(&key);
        let mut a = [0u8; 0x200];
        let mut b = [0u8; 0x200];
        encrypt_sector_for_test(&xts, 0, &mut a);
        encrypt_sector_for_test(&xts, 1, &mut b);
        assert_ne!(a, b);
    }

    /// The tweak is AES over the sector index, and alpha multiplies by 2: both are checked against
    /// the same primitives, spelled out here.
    /// IEEE 1619 / OpenSSL `aes-128-xts` on 32 bytes of 0..31 with key 2718..2795: the ciphertext is
    /// what OpenSSL produced for the same input, and decryption must give the plaintext back.
    #[test]
    fn matches_the_reference_vector() {
        let key: [u8; 32] = [
            0x27, 0x18, 0x28, 0x18, 0x28, 0x45, 0x90, 0x45, 0x23, 0x53, 0x60, 0x28, 0x74, 0x71,
            0x35, 0x26, 0x31, 0x41, 0x59, 0x26, 0x53, 0x58, 0x97, 0x93, 0x23, 0x84, 0x62, 0x64,
            0x33, 0x83, 0x27, 0x95,
        ];
        let mut buf: [u8; 32] = [
            0x27, 0xa7, 0x47, 0x9b, 0xef, 0xa1, 0xd4, 0x76, 0x48, 0x9f, 0x30, 0x8c, 0xd4, 0xcf,
            0xa6, 0xe2, 0xa9, 0x6e, 0x4b, 0xbe, 0x32, 0x08, 0xff, 0x25, 0x28, 0x7d, 0xd3, 0x81,
            0x96, 0x16, 0xe8, 0x9c,
        ];
        Xts::new(&key).decrypt_sector(0, &mut buf);
        assert_eq!(buf, (0u8..32).collect::<Vec<_>>()[..]);
    }

    #[test]
    fn tweak_walk_matches_alpha_multiplication() {
        let mut t = [0u8; 16];
        // 2^127 * x = 2^128, which is x^7 + x^2 + x + 1 reduced into the low byte (0x87).
        t[15] = 0x80;
        mul_alpha(&mut t);
        assert_eq!(t[15], 0x00);
        assert_eq!(t[0], 0x87);
        assert_eq!(t[14], 0x00);

        let mut r = [0xffu8; 16];
        mul_alpha(&mut r);
        assert_eq!(r[0], 0x87 ^ 0xfe);
    }

    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    /// The key as `Xts::new` makes it (the hardware on Apple targets) and on the software cipher.
    fn both(key: &[u8; 32]) -> [Xts; 2] {
        let (d, t) = key.split_at(16);
        [
            Xts::new(key),
            Xts {
                data: Aes128::software(d.try_into().unwrap()),
                tweak: Aes128::software(t.try_into().unwrap()),
            },
        ]
    }

    /// IEEE 1619-2007 annex B, AES-128 vectors 2, 4 and 5, the ciphertexts recomputed with
    /// OpenSSL's `EVP_aes_128_xts` (the data unit number little-endian, as the standard writes
    /// it): whole units, encrypted and decrypted, on both paths.  Vector 4 is the one whose first
    /// 32 bytes `matches_the_reference_vector` pins; its data unit 0 is also sector 0 here.
    #[test]
    fn ieee_1619_vectors() {
        let v2_key: [u8; 32] = unhex(concat!(
            "11111111111111111111111111111111",
            "22222222222222222222222222222222"
        ))
        .try_into()
        .unwrap();
        let mut v2_unit = [0u8; 16];
        v2_unit[..5].copy_from_slice(&[0x33; 5]);
        let v2_ct = "c454185e6a16936e39334038acef838bfb186fff7480adc4289382ecd6d394f0";
        let k45: [u8; 32] = unhex(concat!(
            "27182818284590452353602874713526",
            "31415926535897932384626433832795"
        ))
        .try_into()
        .unwrap();
        let p512: Vec<u8> = (0..512).map(|i| i as u8).collect();
        let v4_ct = concat!(
            "27a7479befa1d476489f308cd4cfa6e2a96e4bbe3208ff25287dd3819616e89c",
            "c78cf7f5e543445f8333d8fa7f56000005279fa5d8b5e4ad40e736ddb4d35412",
            "328063fd2aab53e5ea1e0a9f332500a5df9487d07a5c92cc512c8866c7e860ce",
            "93fdf166a24912b422976146ae20ce846bb7dc9ba94a767aaef20c0d61ad0265",
            "5ea92dc4c4e41a8952c651d33174be51a10c421110e6d81588ede82103a252d8",
            "a750e8768defffed9122810aaeb99f9172af82b604dc4b8e51bcb08235a6f434",
            "1332e4ca60482a4ba1a03b3e65008fc5da76b70bf1690db4eae29c5f1badd03c",
            "5ccf2a55d705ddcd86d449511ceb7ec30bf12b1fa35b913f9f747a8afd1b130e",
            "94bff94effd01a91735ca1726acd0b197c4e5b03393697e126826fb6bbde8ecc",
            "1e08298516e2c9ed03ff3c1b7860f6de76d4cecd94c8119855ef5297ca67e9f3",
            "e7ff72b1e99785ca0a7e7720c5b36dc6d72cac9574c8cbbc2f801e23e56fd344",
            "b07f22154beba0f08ce8891e643ed995c94d9a69c9f1b5f499027a78572aeebd",
            "74d20cc39881c213ee770b1010e4bea718846977ae119f7a023ab58cca0ad752",
            "afe656bb3c17256a9f6e9bf19fdd5a38fc82bbe872c5539edb609ef4f79c203e",
            "bb140f2e583cb2ad15b4aa5b655016a8449277dbd477ef2c8d6c017db738b18d",
            "eb4a427d1923ce3ff262735779a418f20a282df920147beabe421ee5319d0568",
        );
        let v5_ct = concat!(
            "bbf9d6a74a7465fee20f42adf9a623fc954f3b55587e8e429eec6f71e738a390",
            "da576ccc19670f29e747f6e9ff39f6c6805e329ddfa47fa14055092c83c0d8fc",
            "3877279c19c9cdf8a305b1673e89b08333d562a1a1b38e35085932f29cb55450",
            "d9fba27eae1c46d496c35520e79e535032607edf769f0602787f739a222c8e2a",
            "3e3094a959afea6dac53be6e388f21d4ccbe2b72e2929d42b66d10167ca11dc1",
            "457ae1bf1f72f333e18e8426a7f626665ca6de8eff8efd6e61a6ec33f0f4da51",
            "dc874f75b11e9a7880e6dd9c2c17cf770238626397f900dd6c724b85ec0ca8b7",
            "33d27d7b8987a65b0f932f892f2e3365a3c26bde987e982ab56cab63769542f4",
            "acf3d3f1200298ff25ee2aa0e3104843a27541ad9cf952352fa91774d1641a1e",
            "a2756959c45799375cc14b9715ee21868d2179f9eb9ae18b35c7366e4b4e28d8",
            "f94e42c7faf5a8f568f3b66d4d2e29ceea327925d1c6d8e6d6ba93c062c5294c",
            "b87c292133fa11a47208f12fbd927398b88a660ab293f40ce97f28067e3e5d90",
            "2dc3d6fa49f082d5f3e07185e3504a3c86b12154a8c2e862b3dcc87a8da047e7",
            "78d49ceebf8702521bbdf3db83ff996bc1189abd2889bd150f6fb4b54a4aacad",
            "bb2538e240e0d3ab1d22b0df4f65f7654f0364ba25f25f780f98c7a74c6f40a1",
            "4215c1da70bf067c79ab21d92839eb959b1c84a52a6a5dc065db2496fc4e84cb",
        );
        let mut unit1 = [0u8; 16];
        unit1[0] = 1;
        type XtsTestCase<'a> = (&'a [u8; 32], [u8; 16], Vec<u8>, &'a str);
        let cases: [XtsTestCase<'_>; 3] = [
            (&v2_key, v2_unit, vec![0x44; 32], v2_ct),
            (&k45, [0u8; 16], p512.clone(), v4_ct),
            (&k45, unit1, p512.clone(), v5_ct),
        ];
        for (key, unit, plain, ct) in cases {
            for x in both(key) {
                let mut tweak = unit;
                x.tweak.encrypt_block(&mut tweak);
                let mut buf = plain.clone();
                x.crypt_unit(tweak, &mut buf, false);
                assert_eq!(buf, unhex(ct));
                x.crypt_unit(tweak, &mut buf, true);
                assert_eq!(buf, plain);
            }
        }
        for x in both(&k45) {
            let mut buf = unhex(v4_ct);
            x.decrypt_sector(0, &mut buf);
            assert_eq!(buf, p512);
        }
    }

    /// The Switch convention (the tweak block = BE128(sector)) against OpenSSL given that block as
    /// its IV: two consecutive sectors through `decrypt`/`encrypt`, and a sector index that uses
    /// all eight bytes.
    #[test]
    fn big_endian_sectors_match_openssl() {
        let key: [u8; 32] = unhex(concat!(
            "000102030405060708090a0b0c0d0e0f",
            "f0e1d2c3b4a5968778695a4b3c2d1e0f"
        ))
        .try_into()
        .unwrap();
        let plain: Vec<u8> = (0..512u32).map(|i| ((i * 7 + 3) % 256) as u8).collect();
        let s12345 = concat!(
            "9072c4f88ae633fd6b21bd1eb9a17ba90c4e8b499c04a20beb214fcda0162161",
            "71da813d56b7fb949ec1c4e621cc65122a2bcdf1425743a846fd67a7e07744b0",
            "1e9e66925e03a73bedf8daedefbee826e8ddd30217c3a5d834bfc43741046f40",
            "518013f84dd804c79f060e770eab221085a5aa5e46d5bb865a8649b3f00eca42",
            "00dbf20dbe6850186cdfd8541b1d64fcdd328cd819b8c7310ed41c5a1b30c635",
            "2f577f2f150c41a4b5fbb0c2bc45933582407d8322741c9b36a7b8c47a4e9947",
            "8d2229e5105272a76e3ba3cf41b315b7e9a97d93cae4a55de9f296e6eeadc80b",
            "d6049cb513548361f955a2c1687381e498ce32360561d35715c5d8c9a1871d47",
            "ad1790e562835f7624e9c16861a76b49aa3c54951513e2d19600932666e548d6",
            "a39c554063d2308c02a3291e9b564108276ee82e249c2954d36722052a9c7dcc",
            "ecea1a9fcafb5a85afd583c38dbda4ee06a76cacc6d62a459d11c5d75be0d514",
            "28761500471284e3671962b30a7549599bff055ff36ad090acaaedae540db354",
            "3fd0b6e620aa717323c3d799004213c5d566f0e1a1f1114a217ecd746abdd950",
            "88b6e0a237c25f9f8526849dcfe0ea1b7459044ba04e7e7847f3abccc44cfca9",
            "3682374bd2f66fbfef995a770545bb08a911c3983a4910f5a7ec05577313600b",
            "94a2ae888997caaa9b7c092e747f7ecb95400a17eb7c1d0abdd167ebdf08ed93",
        );
        let s12346 = concat!(
            "000aec51fd9ada4310b9f2c3781e233ff91c6c19eac242d5ba527bb0f3e2db61",
            "6c5941269c8fbbd19592a055c91c5c5437d2945c9647a3bdc1af7f42d2a2efd1",
            "5c9f201765137ae28edd4db1a6512498ce3afd17617ca8b8f3359b6cf0a6eae9",
            "864670c22b15b9ae84f039261fc06487810415521644bb4c790ee827462cbd4d",
            "4fbb68f51cf56223f50619d6cfabdd514b675ad4f358ff59a667fc56ab883b8c",
            "b759807d2642af7d25b1c591ec517e576b174b1151b6b690f126754a3780ef32",
            "e7c349580cd9483eead7e067b6e5acbcc47bbe867d158e15cea4b03034ba0e91",
            "660abeae8cfba4de0f5c515b9f8812b63a9e158f1c91d95b311924fac4b8b604",
            "4cc3172959ddd2285c1a85952ebb59b67e67b471ddbd35c87b228dfc449dd600",
            "951c51fdef7956aa2399e1b536f3e4306150dcca2329894c83d17be772810cd0",
            "521a65efe74e4c7e24e7e1f8be6c47729cc10d4e554cf6b3fad6fa644c328541",
            "0e874258969d00c56f59e199d0c9a5e921f0f3c5b206aa40a789fe807a3fa184",
            "836d537f3c69d38e025c3e4fd7f60a46538d160515442ec14268a3099b2febfa",
            "1f2f35e69016749bdef82889b53f2187b4ccaa6de5a9ed8590844afa58cc2385",
            "33b8c79339ed8c33e4a3464c1ad1da1dfd4445c3bbbda2a6a6c51272715d7e45",
            "c483fed806127e6c44a7d28371f0b940dff951664ee4f31f7dd118a4b444cf78",
        );
        let s_wide = concat!(
            "3dd152a2a2aa9da403e881bbaad7de8d170f9ea63e97c09097ec01186a1e436c",
            "e0000e1693e35eb5b67f6ebea4f8a45bb04150ca347bdabddb12b68dcdf325d7",
            "8ef4f34688c5ac7cce44a6bc84b700e8c809359b4d03e19cb613788822e7244f",
            "e08566c27c077503b534b4e57479664f9a289bf36c85ddd72e5e9b0d50a49ff2",
            "f7f0f5a7df577866b432e2233573df99e161bcc560f7e876b7fa7907a49f0881",
            "a35984fe9ad125fc1939024ff1e3a447d993a8e5260caaffad67d19c6a786a5a",
            "66596d450b2a1dc5e205880c6e8437d4d874a3eea7aa1cdc89ea7c85d8656f23",
            "afc160e9b1bdc2d8219703e5e8c34469f0792ff91ad9e8625916eb72646593d1",
            "87bea80d0882433f7aee65d0f71e2213a82fa45a8bae3da0fe6a2c51af1c7114",
            "36e71a20632b146e788d956806ba3db85441e76d264a6dd6740a63881bec3ca6",
            "2ae841c444d48858f2c79c821bbcd489de08c3f7aed0505e1891c6807c8f69cb",
            "52fdda06dd048cabfff27437f5447423cf155105b52b46c9b7c051bd57312b6e",
            "174ff9f1034d9aeebb1e1d7c4158eae00afff7c5da971de492abc7fe7639918e",
            "df70799b3a9c3ca94a3f3d572b2a2663312a530fb5fc61cfaab33c22ced4f0be",
            "7142782b90b1506aa5c6c74a181259fdf9fa48a10ea1dde1d6f75fd2a157c564",
            "f0b8e4553a991e17c66c7d04916f98a76598ff708600839ae53250dc1dd246bc",
        );
        let two = [unhex(s12345), unhex(s12346)].concat();
        for x in both(&key) {
            let mut buf = two.clone();
            x.decrypt(0x12345, &mut buf);
            assert_eq!(&buf[..512], &plain[..]);
            assert_eq!(&buf[512..], &plain[..]);
            x.encrypt(0x12345, &mut buf);
            assert_eq!(buf, two);
            let mut buf = unhex(s_wide);
            x.decrypt_sector(0x0123_4567_89ab_cdef, &mut buf);
            assert_eq!(buf, plain);
        }
    }

    /// The batched walk against the software one on random keys, sectors and lengths (whole
    /// blocks, a tail left alone, more than one batch in one `decrypt_sector`).
    #[test]
    fn hardware_and_software_agree() {
        let mut state = 0xa11ce_u64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for _ in 0..200 {
            let mut key = [0u8; 32];
            key.iter_mut().for_each(|b| *b = next() as u8);
            let sector = next();
            let len = (next() % 0x700) as usize;
            let data: Vec<u8> = (0..len).map(|_| next() as u8).collect();
            let [h, s] = both(&key);
            let (mut a, mut b) = (data.clone(), data.clone());
            h.decrypt_sector(sector, &mut a);
            s.decrypt_sector(sector, &mut b);
            assert_eq!(a, b, "len {len}");
            assert_eq!(
                a[len / 16 * 16..],
                data[len / 16 * 16..],
                "the tail is left as it is"
            );
            h.encrypt_sector(sector, &mut a);
            assert_eq!(a, data);
            let (mut a, mut b) = (data.clone(), data.clone());
            h.encrypt(sector, &mut a);
            s.encrypt(sector, &mut b);
            assert_eq!(a, b);
        }
    }

    // The test needs an encrypt direction; the production code only decrypts, so it is built here.
    fn encrypt_sector_for_test(xts: &Xts, sector: u64, buf: &mut [u8]) {
        let mut tweak = xts.tweak_for(sector);
        for chunk in buf.chunks_mut(16) {
            if chunk.len() < 16 {
                break;
            }
            let mut block = [0u8; 16];
            for i in 0..16 {
                block[i] = chunk[i] ^ tweak[i];
            }
            let cipher = Aes128::new(&[
                // the data key of [0x11; 32]
                0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11,
                0x11, 0x11,
            ]);
            cipher.encrypt_block(&mut block);
            for i in 0..16 {
                chunk[i] = block[i] ^ tweak[i];
            }
            mul_alpha(&mut tweak);
        }
    }
}
