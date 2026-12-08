//! AES (FIPS-197) for the readers of encrypted containers: AES-256 ECB decryption, what the engine's `dm/tools/aes.py` `decrypt(key, data)` does through CommonCrypto for the
//! Unreal readers (an encrypted pak index, encrypted pak entries, encrypted IoStore blocks and directory indices) and the RPF6 reader (its tables and scripts), AES-128 CBC for
//! EA's EASF files (`easf.rs`; encryption too, for the tests' fixtures), and the AES-128 block cipher under `hc-vfs`'s NCA modes (CTR, CTR-Ex, XTS). No padding is removed by
//! the decryptors. Keys are never printed or written by the callers.
//!
//! Two implementations, one behaviour:
//!
//! * **hardware**: the ARMv8 Cryptography Extension (`AESE`+`AESMC` to encrypt, `AESD`+`AESIMC` to decrypt) through `core::arch::aarch64`, eight blocks in flight
//!   ([`Aes128::encrypt_blocks`] and the other `_blocks` calls). The only `unsafe` of the crate is the private module `hw` below: the 16-byte vector loads and stores, and the
//!   call into its `#[target_feature(enable = "aes")]` function, guarded by a zero-sized proof (`hw::Hw`) that is only made when the CPU has the feature. Every Apple target
//!   the project builds (`aarch64-apple-ios`, `aarch64-apple-ios-sim`, `aarch64-apple-darwin`) enables `aes` statically (`rustc --print cfg --target …`), so there the choice
//!   is made at compile time; another aarch64 target asks `std::arch::is_aarch64_feature_detected!("aes")` when a key is made; any other architecture has no hardware path.
//! * **software**: a plain table implementation (the equivalent inverse cipher with a 32-bit table; tables computed at compile time from the field arithmetic, none typed in),
//!   the fallback and the reference the tests compare the hardware with. [`Aes128::software`] / [`Aes256::software`] force it for one key; `IBUILDER_AES_SOFTWARE=1` in the
//!   environment forces it for every key of the process (read once), so that a whole test suite can be run on it.
//!
//! Both run from the same expanded key (`Schedule`): the hardware takes the cipher's round keys as bytes (the big-endian column words in order) and, to decrypt, the
//! equivalent inverse cipher's (InvMixColumns applied to rounds 1..nr-1), which is what `AESD`+`AESIMC` expect.

use std::sync::OnceLock;

const fn xt(a: u8) -> u8 {
    (a << 1) ^ if a & 0x80 != 0 { 0x1b } else { 0 }
}

/// Multiplication in GF(2^8)
const fn mul(mut a: u8, mut b: u8) -> u8 {
    let mut r = 0;
    while b != 0 {
        if b & 1 != 0 {
            r ^= a;
        }
        a = xt(a);
        b >>= 1;
    }
    r
}

/// The forward S-box: the multiplicative inverse (x^254), then the affine map
const SBOX: [u8; 256] = {
    let mut s = [0u8; 256];
    let mut i = 0;
    while i < 256 {
        let x = i as u8;
        let mut inv = if i == 0 { 0 } else { 1u8 };
        let mut k = 0;
        while i != 0 && k < 254 {
            inv = mul(inv, x);
            k += 1;
        }
        s[i] = inv
            ^ inv.rotate_left(1)
            ^ inv.rotate_left(2)
            ^ inv.rotate_left(3)
            ^ inv.rotate_left(4)
            ^ 0x63;
        i += 1;
    }
    s
};

const INV: [u8; 256] = {
    let mut v = [0u8; 256];
    let mut i = 0;
    while i < 256 {
        v[SBOX[i] as usize] = i as u8;
        i += 1;
    }
    v
};

/// Td0: InvSubBytes followed by the InvMixColumns column of one byte (rows as the bytes of a big-endian word); Td1..Td3 are its rotations
const TD0: [u32; 256] = {
    let mut t = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let s = INV[i];
        t[i] = (mul(s, 14) as u32) << 24
            | (mul(s, 9) as u32) << 16
            | (mul(s, 13) as u32) << 8
            | mul(s, 11) as u32;
        i += 1;
    }
    t
};

/// InvMixColumns of one big-endian column word (for the equivalent inverse key schedule): `TD0[SBOX[b]]` is the InvMixColumns column of a byte `b` in row 0, rotated right by
/// 8 bits per row below
fn inv_mix(w: u32) -> u32 {
    let b = w.to_be_bytes();
    (0..4).fold(0, |acc, row| {
        acc ^ TD0[SBOX[b[row] as usize] as usize].rotate_right(8 * row as u32)
    })
}

fn sub_word(w: u32) -> u32 {
    let b = w.to_be_bytes();
    u32::from_be_bytes([
        SBOX[b[0] as usize],
        SBOX[b[1] as usize],
        SBOX[b[2] as usize],
        SBOX[b[3] as usize],
    ])
}

/// `IBUILDER_AES_SOFTWARE` set (and neither empty nor `0`): every key of the process takes the software path. Read once.
fn forced_software() -> bool {
    static F: OnceLock<bool> = OnceLock::new();
    *F.get_or_init(|| {
        std::env::var_os("IBUILDER_AES_SOFTWARE").is_some_and(|v| !v.is_empty() && v != "0")
    })
}

/// Whether a key made with [`Aes128::new`] / [`Aes256::new`] in this process runs on the CPU's AES instructions
pub fn hardware() -> bool {
    !forced_software() && hw::Hw::detect().is_some()
}

/// An expanded key of 4 or 8 words: the cipher's round keys and the equivalent inverse cipher's (big-endian column words, at most 15 rounds), the same as bytes for the
/// hardware, and the proof that the hardware path may be taken (`None`: the software one)
struct Schedule {
    ek: [u32; 60],
    dk: [u32; 60],
    nr: usize,
    ekb: [[u8; 16]; 15],
    dkb: [[u8; 16]; 15],
    hw: Option<hw::Hw>,
}

/// Round keys as the 16 bytes of each round (row r of column c at byte 4c+r)
fn round_bytes(w: &[u32; 60], nr: usize) -> [[u8; 16]; 15] {
    let mut out = [[0u8; 16]; 15];
    for (r, o) in out.iter_mut().enumerate().take(nr + 1) {
        for c in 0..4 {
            o[4 * c..4 * c + 4].copy_from_slice(&w[4 * r + c].to_be_bytes());
        }
    }
    out
}

impl Schedule {
    fn new(key: &[u8], software: bool) -> Schedule {
        let nk = key.len() / 4;
        let nr = nk + 6;
        let mut w = [0u32; 60];
        for (i, c) in key.chunks(4).enumerate() {
            w[i] = u32::from_be_bytes(c.try_into().unwrap());
        }
        let mut rcon = 1u8;
        for i in nk..4 * (nr + 1) {
            let mut t = w[i - 1];
            if i % nk == 0 {
                t = sub_word(t.rotate_left(8)) ^ ((rcon as u32) << 24);
                rcon = xt(rcon);
            } else if nk > 6 && i % nk == 4 {
                t = sub_word(t);
            }
            w[i] = w[i - nk] ^ t;
        }
        // dk round r = ek round nr - r, InvMixColumns applied to rounds 1..nr-1
        let mut dk = [0u32; 60];
        for r in 0..=nr {
            for c in 0..4 {
                let e = w[4 * (nr - r) + c];
                dk[4 * r + c] = if r == 0 || r == nr { e } else { inv_mix(e) };
            }
        }
        let hw = if software || forced_software() {
            None
        } else {
            hw::Hw::detect()
        };
        Schedule {
            ekb: round_bytes(&w, nr),
            dkb: round_bytes(&dk, nr),
            ek: w,
            dk,
            nr,
            hw,
        }
    }

    fn encrypt_blocks(&self, blocks: &mut [[u8; 16]]) {
        match &self.hw {
            Some(h) => h.encrypt(&self.ekb, self.nr, blocks),
            None => blocks.iter_mut().for_each(|b| self.encrypt_soft(b)),
        }
    }

    fn decrypt_blocks(&self, blocks: &mut [[u8; 16]]) {
        match &self.hw {
            Some(h) => h.decrypt(&self.dkb, self.nr, blocks),
            None => blocks.iter_mut().for_each(|b| self.decrypt_soft(b)),
        }
    }

    /// The first 16 bytes of `b` (a shorter slice panics)
    fn encrypt_block(&self, b: &mut [u8]) {
        let a: &mut [u8; 16] = (&mut b[..16]).try_into().unwrap();
        self.encrypt_blocks(std::slice::from_mut(a));
    }

    /// The first 16 bytes of `b` (a shorter slice panics)
    fn decrypt_block(&self, b: &mut [u8]) {
        let a: &mut [u8; 16] = (&mut b[..16]).try_into().unwrap();
        self.decrypt_blocks(std::slice::from_mut(a));
    }

    /// One block in place, software
    fn decrypt_soft(&self, b: &mut [u8; 16]) {
        let k = &self.dk;
        let mut s = [0u32; 4];
        for c in 0..4 {
            s[c] = u32::from_be_bytes(b[4 * c..4 * c + 4].try_into().unwrap()) ^ k[c];
        }
        let td = |x: u32, rot: u32| TD0[x as usize & 0xff].rotate_right(rot);
        for r in 1..self.nr {
            let mut t = [0u32; 4];
            for c in 0..4 {
                // InvShiftRows: row j of column c comes from column c - j
                t[c] = td(s[c] >> 24, 0)
                    ^ td(s[(c + 3) % 4] >> 16, 8)
                    ^ td(s[(c + 2) % 4] >> 8, 16)
                    ^ td(s[(c + 1) % 4], 24)
                    ^ k[4 * r + c];
            }
            s = t;
        }
        for c in 0..4 {
            let v = u32::from_be_bytes([
                INV[(s[c] >> 24) as usize],
                INV[(s[(c + 3) % 4] >> 16) as usize & 0xff],
                INV[(s[(c + 2) % 4] >> 8) as usize & 0xff],
                INV[s[(c + 1) % 4] as usize & 0xff],
            ]) ^ k[4 * self.nr + c];
            b[4 * c..4 * c + 4].copy_from_slice(&v.to_be_bytes());
        }
    }

    /// One block in place, software (the state is column-major: byte 4c+r is row r of column c)
    fn encrypt_soft(&self, b: &mut [u8; 16]) {
        let add = |b: &mut [u8; 16], r: usize| {
            for c in 0..4 {
                let k = self.ek[4 * r + c].to_be_bytes();
                for row in 0..4 {
                    b[4 * c + row] ^= k[row];
                }
            }
        };
        add(b, 0);
        for r in 1..=self.nr {
            for x in b.iter_mut() {
                *x = SBOX[*x as usize];
            }
            let s: [u8; 16] = *b;
            for c in 0..4 {
                for row in 0..4 {
                    b[4 * c + row] = s[4 * ((c + row) % 4) + row];
                }
            }
            if r < self.nr {
                for c in 0..4 {
                    let a = [b[4 * c], b[4 * c + 1], b[4 * c + 2], b[4 * c + 3]];
                    for row in 0..4 {
                        b[4 * c + row] = mul(a[row], 2)
                            ^ mul(a[(row + 1) % 4], 3)
                            ^ a[(row + 2) % 4]
                            ^ a[(row + 3) % 4];
                    }
                }
            }
            add(b, r);
        }
    }
}

/// The ARMv8 Cryptography Extension path: the crate's one `unsafe` boundary.
///
/// `Hw` is a zero-sized proof that the CPU executes `AESE`/`AESD`/`AESMC`/`AESIMC`. [`Hw::detect`] is the only way to make one, and it makes one only when the `aes` target
/// feature is enabled for the build (`cfg(target_feature = "aes")`: every Apple target) or reported by the CPU at run time. Its methods are therefore safe. The `unsafe`
/// inside is (1) the call into `crypt`, a `#[target_feature(enable = "aes")]` function whose one precondition is that feature, and (2) the unaligned 16-byte NEON loads and
/// stores from `&[u8; 16]` / to `&mut [u8; 16]`, in bounds by their types.
#[cfg(target_arch = "aarch64")]
#[allow(unsafe_code)]
mod hw {
    use core::arch::aarch64::{
        uint8x16_t, vaesdq_u8, vaeseq_u8, vaesimcq_u8, vaesmcq_u8, veorq_u8, vld1q_u8, vst1q_u8,
    };

    /// Proof that the AES instructions are there (see the module)
    #[derive(Clone, Copy)]
    pub(super) struct Hw(());

    impl Hw {
        pub(super) fn detect() -> Option<Hw> {
            #[cfg(target_feature = "aes")]
            let has = true;
            #[cfg(not(target_feature = "aes"))]
            let has = std::arch::is_aarch64_feature_detected!("aes");
            has.then_some(Hw(()))
        }

        /// `rk`: the cipher's round keys as bytes; `nr`: 10 or 14
        pub(super) fn encrypt(&self, rk: &[[u8; 16]; 15], nr: usize, blocks: &mut [[u8; 16]]) {
            // SAFETY: a `Hw` exists only when the `aes` feature is present (static or detected), the precondition of the target-feature function
            unsafe { crypt::<false>(rk, nr, blocks) }
        }

        /// `rk`: the equivalent inverse cipher's round keys as bytes; `nr`: 10 or 14
        pub(super) fn decrypt(&self, rk: &[[u8; 16]; 15], nr: usize, blocks: &mut [[u8; 16]]) {
            // SAFETY: as in `encrypt`
            unsafe { crypt::<true>(rk, nr, blocks) }
        }
    }

    #[inline]
    fn load(b: &[u8; 16]) -> uint8x16_t {
        // SAFETY: 16 readable bytes (the type); `vld1q_u8` needs no alignment, and NEON is part of every aarch64 target
        unsafe { vld1q_u8(b.as_ptr()) }
    }

    #[inline]
    fn store(b: &mut [u8; 16], v: uint8x16_t) {
        // SAFETY: 16 writable bytes (the type); `vst1q_u8` needs no alignment
        unsafe { vst1q_u8(b.as_mut_ptr(), v) }
    }

    #[target_feature(enable = "aes")]
    fn crypt<const DEC: bool>(rk: &[[u8; 16]; 15], nr: usize, blocks: &mut [[u8; 16]]) {
        match nr {
            10 => rounds::<DEC, 10>(rk, blocks),
            14 => rounds::<DEC, 14>(rk, blocks),
            _ => unreachable!("AES-128 or AES-256 only"),
        }
    }

    /// One middle round: AddRoundKey, (Inv)SubBytes, (Inv)ShiftRows (`AESE`/`AESD`), then (Inv)MixColumns
    #[target_feature(enable = "aes")]
    #[inline]
    fn round<const DEC: bool>(x: uint8x16_t, k: uint8x16_t) -> uint8x16_t {
        if DEC {
            vaesimcq_u8(vaesdq_u8(x, k))
        } else {
            vaesmcq_u8(vaeseq_u8(x, k))
        }
    }

    /// The last round: no (Inv)MixColumns, then the last round key
    #[target_feature(enable = "aes")]
    #[inline]
    fn last<const DEC: bool>(x: uint8x16_t, k: uint8x16_t, k_last: uint8x16_t) -> uint8x16_t {
        let y = if DEC {
            vaesdq_u8(x, k)
        } else {
            vaeseq_u8(x, k)
        };
        veorq_u8(y, k_last)
    }

    /// Eight blocks at a time, round by round, so that eight independent blocks are in the AES pipeline; the remainder block by block
    #[target_feature(enable = "aes")]
    #[inline]
    fn rounds<const DEC: bool, const NR: usize>(rk: &[[u8; 16]; 15], blocks: &mut [[u8; 16]]) {
        let k: [uint8x16_t; 15] = std::array::from_fn(|r| load(&rk[r]));
        let (full, rest) = blocks.as_chunks_mut::<8>();
        for c in full {
            let mut s: [uint8x16_t; 8] = std::array::from_fn(|i| load(&c[i]));
            for kr in &k[..NR - 1] {
                for x in s.iter_mut() {
                    *x = round::<DEC>(*x, *kr);
                }
            }
            for (b, x) in c.iter_mut().zip(s) {
                store(b, last::<DEC>(x, k[NR - 1], k[NR]));
            }
        }
        for b in rest {
            let mut x = load(b);
            for kr in &k[..NR - 1] {
                x = round::<DEC>(x, *kr);
            }
            store(b, last::<DEC>(x, k[NR - 1], k[NR]));
        }
    }
}

/// No AES instructions on this architecture: the proof can never be made, every key takes the software path
#[cfg(not(target_arch = "aarch64"))]
mod hw {
    #[derive(Clone, Copy)]
    pub(super) enum Hw {}

    impl Hw {
        pub(super) fn detect() -> Option<Hw> {
            None
        }

        pub(super) fn encrypt(&self, _: &[[u8; 16]; 15], _: usize, _: &mut [[u8; 16]]) {
            match *self {}
        }

        pub(super) fn decrypt(&self, _: &[[u8; 16]; 15], _: usize, _: &mut [[u8; 16]]) {
            match *self {}
        }
    }
}

/// Blocks decrypted per batch by the CBC decryptor (on the stack)
const CBC_BATCH: usize = 32;

/// An AES-128 key (EASF, the NCA modes of `hc-vfs`)
pub struct Aes128(Schedule);

impl Aes128 {
    /// The hardware path when the CPU has it (see the module), else the software one
    pub fn new(key: &[u8; 16]) -> Aes128 {
        Aes128(Schedule::new(key, false))
    }

    /// Always the software path (tests, benches)
    pub fn software(key: &[u8; 16]) -> Aes128 {
        Aes128(Schedule::new(key, true))
    }

    /// Whether this key runs on the CPU's AES instructions
    pub fn is_hardware(&self) -> bool {
        self.0.hw.is_some()
    }

    /// one block, in place
    pub fn encrypt_block(&self, b: &mut [u8; 16]) {
        self.0.encrypt_block(b);
    }

    /// one block, in place
    pub fn decrypt_block(&self, b: &mut [u8; 16]) {
        self.0.decrypt_block(b);
    }

    /// independent blocks (ECB), in place: [`Aes128::encrypt_block`] on each, eight at a time on the hardware
    pub fn encrypt_blocks(&self, blocks: &mut [[u8; 16]]) {
        self.0.encrypt_blocks(blocks);
    }

    /// independent blocks (ECB), in place: [`Aes128::decrypt_block`] on each, eight at a time on the hardware
    pub fn decrypt_blocks(&self, blocks: &mut [[u8; 16]]) {
        self.0.decrypt_blocks(blocks);
    }

    /// CBC decryption of whole blocks (a partial last block is left out)
    pub fn cbc_decrypt(&self, iv: &[u8; 16], data: &[u8]) -> Vec<u8> {
        let ct = data.as_chunks::<16>().0;
        let mut out = Vec::with_capacity(ct.len() * 16);
        let mut prev = *iv;
        let mut buf = [[0u8; 16]; CBC_BATCH];
        for group in ct.chunks(CBC_BATCH) {
            let b = &mut buf[..group.len()];
            b.copy_from_slice(group);
            self.decrypt_blocks(b);
            for (x, c) in b.iter_mut().zip(group) {
                for (y, p) in x.iter_mut().zip(&prev) {
                    *y ^= p;
                }
                prev = *c;
            }
            out.extend_from_slice(b.as_flattened());
        }
        out
    }

    /// CBC encryption with PKCS#7 padding (the tests make EASF fixtures with it)
    pub fn cbc_encrypt_pkcs7(&self, iv: &[u8; 16], data: &[u8]) -> Vec<u8> {
        let pad = 16 - data.len() % 16;
        let mut d = data.to_vec();
        d.extend(std::iter::repeat_n(pad as u8, pad));
        let mut prev = *iv;
        for ch in d.as_chunks_mut::<16>().0 {
            let mut b = *ch;
            for (x, p) in b.iter_mut().zip(&prev) {
                *x ^= p;
            }
            self.encrypt_block(&mut b);
            ch.copy_from_slice(&b);
            prev = b;
        }
        d
    }
}

/// An AES-256 key (Unreal paks and IoStore containers, RPF6)
pub struct Aes256(Schedule);

impl Aes256 {
    /// The hardware path when the CPU has it (see the module), else the software one
    pub fn new(key: &[u8; 32]) -> Aes256 {
        Aes256(Schedule::new(key, false))
    }

    /// Always the software path (tests, benches)
    pub fn software(key: &[u8; 32]) -> Aes256 {
        Aes256(Schedule::new(key, true))
    }

    /// Whether this key runs on the CPU's AES instructions
    pub fn is_hardware(&self) -> bool {
        self.0.hw.is_some()
    }

    /// one 16-byte block, in place: the first 16 bytes of `b` (a shorter slice panics)
    pub fn decrypt_block(&self, b: &mut [u8]) {
        self.0.decrypt_block(b);
    }

    /// one 16-byte block, in place (the tests' fixtures): the first 16 bytes of `b` (a shorter slice panics)
    pub fn encrypt_block(&self, b: &mut [u8]) {
        self.0.encrypt_block(b);
    }

    /// independent blocks (ECB), in place, eight at a time on the hardware
    pub fn encrypt_blocks(&self, blocks: &mut [[u8; 16]]) {
        self.0.encrypt_blocks(blocks);
    }

    /// independent blocks (ECB), in place, eight at a time on the hardware
    pub fn decrypt_blocks(&self, blocks: &mut [[u8; 16]]) {
        self.0.decrypt_blocks(blocks);
    }

    /// ECB over whole blocks, in place (a tail of fewer than 16 bytes is left as it is)
    pub fn decrypt(&self, d: &mut [u8]) {
        self.decrypt_blocks(d.as_chunks_mut::<16>().0);
    }
}

/// `aes.decrypt(key, data)` (AES-256 ECB): `Err` = the Python's ValueError text when the data is not whole blocks
pub fn decrypt(key: &[u8; 32], data: &[u8]) -> Result<Vec<u8>, String> {
    if !data.len().is_multiple_of(16) {
        return Err("invalid AES key, data or IV length".into());
    }
    let mut out = data.to_vec();
    Aes256::new(key).decrypt(&mut out);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    fn blocks(b: &[u8]) -> Vec<[u8; 16]> {
        b.as_chunks::<16>().0.to_vec()
    }

    /// The key as `new` makes it (the hardware on this Mac and the iOS targets) and the software one: every vector runs on both
    fn both128(key: &[u8; 16]) -> [Aes128; 2] {
        [Aes128::new(key), Aes128::software(key)]
    }

    fn both256(key: &[u8; 32]) -> [Aes256; 2] {
        [Aes256::new(key), Aes256::software(key)]
    }

    /// splitmix64: the differential test's inputs, reproducible
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9e3779b97f4a7c15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
            z ^ (z >> 31)
        }

        fn fill(&mut self, b: &mut [u8]) {
            b.iter_mut().for_each(|x| *x = self.next() as u8);
        }

        fn below(&mut self, n: u64) -> usize {
            (self.next() % n) as usize
        }
    }

    #[test]
    fn the_hardware_is_chosen_where_the_target_has_it() {
        #[cfg(all(target_arch = "aarch64", target_feature = "aes"))]
        if !forced_software() {
            assert!(hardware());
            assert!(Aes128::new(&[0; 16]).is_hardware());
            assert!(Aes256::new(&[0; 32]).is_hardware());
        }
        // a build without the static feature (`-C target-feature=-aes`) finds it at run time: every Apple Silicon CPU has it
        #[cfg(all(
            target_arch = "aarch64",
            target_vendor = "apple",
            not(target_feature = "aes")
        ))]
        if !forced_software() {
            assert!(hardware());
            assert!(Aes128::new(&[0; 16]).is_hardware());
        }
        if forced_software() {
            assert!(!hardware());
            assert!(!Aes128::new(&[0; 16]).is_hardware());
        }
        assert!(!Aes128::software(&[0; 16]).is_hardware());
        assert!(!Aes256::software(&[0; 32]).is_hardware());
    }

    #[test]
    fn sbox_known_entries() {
        assert_eq!(
            (SBOX[0x00], SBOX[0x01], SBOX[0x53], SBOX[0xff]),
            (0x63, 0x7c, 0xed, 0x16)
        );
        assert!((0..256).all(|i| INV[SBOX[i] as usize] as usize == i));
    }

    /// The table InvMixColumns of the key schedule against the field arithmetic, spelled out
    #[test]
    fn inv_mix_matches_the_field_arithmetic() {
        let slow = |w: u32| {
            let b = w.to_be_bytes();
            let c = |p, q, r, s| mul(b[0], p) ^ mul(b[1], q) ^ mul(b[2], r) ^ mul(b[3], s);
            u32::from_be_bytes([
                c(14, 11, 13, 9),
                c(9, 14, 11, 13),
                c(13, 9, 14, 11),
                c(11, 13, 9, 14),
            ])
        };
        let mut rng = Rng(7);
        for w in [0u32, 1, 0xffff_ffff, 0x8000_0000, 0xdb13_5345]
            .into_iter()
            .chain((0..4096).map(|_| rng.next() as u32))
        {
            assert_eq!(inv_mix(w), slow(w), "{w:08x}");
        }
    }

    #[test]
    fn fips_197_aes_128() {
        // FIPS-197 appendix C.1, one block and in batches of 1..=19 (an 8-block group, two, and the remainder)
        let key: [u8; 16] = std::array::from_fn(|i| i as u8);
        let pt: [u8; 16] = unhex("00112233445566778899aabbccddeeff")
            .try_into()
            .unwrap();
        let ct: [u8; 16] = unhex("69c4e0d86a7b0430d8cdb78070b4c55a")
            .try_into()
            .unwrap();
        for a in both128(&key) {
            let mut b = pt;
            a.encrypt_block(&mut b);
            assert_eq!(b, ct);
            a.decrypt_block(&mut b);
            assert_eq!(b, pt);
            for n in 1..=19 {
                let mut v = vec![pt; n];
                a.encrypt_blocks(&mut v);
                assert!(v.iter().all(|x| *x == ct), "{n}");
                a.decrypt_blocks(&mut v);
                assert!(v.iter().all(|x| *x == pt), "{n}");
            }
        }
        // FIPS-197 appendix A.1: the last round key of 2b7e1516...
        let s = Schedule::new(&unhex("2b7e151628aed2a6abf7158809cf4f3c"), false);
        assert_eq!(
            &s.ek[40..44],
            &[0xd014f9a8, 0xc9ee2589, 0xe13f0cc8, 0xb6630ca6]
        );
        assert_eq!(hex(&s.ekb[10]), "d014f9a8c9ee2589e13f0cc8b6630ca6");
        assert_eq!(s.dkb[0], s.ekb[10]);
        assert_eq!(s.dkb[10], s.ekb[0]);
    }

    #[test]
    fn fips_197_aes_256() {
        // FIPS-197 appendix C.3
        let key: [u8; 32] = std::array::from_fn(|i| i as u8);
        let ct = unhex("8ea2b7ca516745bfeafc49904b496089");
        let pt = decrypt(&key, &ct).unwrap();
        assert_eq!(hex(&pt), "00112233445566778899aabbccddeeff");
        for a in both256(&key) {
            let mut b = pt.clone();
            a.encrypt_block(&mut b);
            assert_eq!(b, ct);
            a.decrypt_block(&mut b);
            assert_eq!(b, pt);
            for n in 1..=19 {
                let mut v = vec![<[u8; 16]>::try_from(&pt[..]).unwrap(); n];
                a.encrypt_blocks(&mut v);
                assert!(v.iter().all(|x| x[..] == ct[..]), "{n}");
                a.decrypt_blocks(&mut v);
                assert!(v.iter().all(|x| x[..] == pt[..]), "{n}");
            }
            // a tail is left as it is
            let mut d = [ct.clone(), vec![7u8; 5]].concat();
            a.decrypt(&mut d);
            assert_eq!(&d[..16], pt.as_slice());
            assert_eq!(&d[16..], &[7u8; 5]);
        }
        assert!(decrypt(&key, &ct[..15]).is_err());
        // FIPS-197 appendix A.3: the last round key of 603deb10...
        let s = Schedule::new(
            &unhex("603deb1015ca71be2b73aef0857d77811f352c073b6108d72d9810a30914dff4"),
            false,
        );
        assert_eq!(
            &s.ek[56..60],
            &[0xfe4890d1, 0xe6188d0b, 0x046df344, 0x706c631e]
        );
    }

    const SP_PLAIN: &str = concat!(
        "6bc1bee22e409f96e93d7e117393172a",
        "ae2d8a571e03ac9c9eb76fac45af8e51",
        "30c81c46a35ce411e5fbc1191a0a52ef",
        "f69f2445df4f9b17ad2b417be66c3710"
    );

    #[test]
    fn sp_800_38a_ecb_aes_128() {
        // SP 800-38A F.1.1 / F.1.2 (ECB-AES128), the four blocks
        let key: [u8; 16] = unhex("2b7e151628aed2a6abf7158809cf4f3c")
            .try_into()
            .unwrap();
        let ct = concat!(
            "3ad77bb40d7a3660a89ecaf32466ef97",
            "f5d3d58503b9699de785895a96fdbaaf",
            "43b1cd7f598ece23881b00e3ed030688",
            "7b0c785e27e8ad3f8223207104725dd4"
        );
        for a in both128(&key) {
            let mut v = blocks(&unhex(SP_PLAIN));
            a.encrypt_blocks(&mut v);
            assert_eq!(hex(v.as_flattened()), ct);
            a.decrypt_blocks(&mut v);
            assert_eq!(hex(v.as_flattened()), SP_PLAIN);
        }
    }

    #[test]
    fn sp_800_38a_cbc_aes_128() {
        // SP 800-38A F.2.1 / F.2.2 (CBC-AES128), the first two blocks
        let key: [u8; 16] = unhex("2b7e151628aed2a6abf7158809cf4f3c")
            .try_into()
            .unwrap();
        let iv: [u8; 16] = unhex("000102030405060708090a0b0c0d0e0f")
            .try_into()
            .unwrap();
        let ct = unhex("7649abac8119b246cee98e9b12e9197d5086cb9b507219ee95db113a917678b2");
        let pt = &SP_PLAIN[..64];
        for a in both128(&key) {
            assert_eq!(hex(&a.cbc_decrypt(&iv, &ct)), pt);
            let e = a.cbc_encrypt_pkcs7(&iv, &unhex(pt));
            assert_eq!(e.len(), 48);
            assert_eq!(&e[..32], ct.as_slice());
            assert_eq!(&a.cbc_decrypt(&iv, &e)[32..], &[16u8; 16]);
        }
    }

    #[test]
    fn sp_800_38a_ecb_aes_256() {
        // SP 800-38A F.1.5 / F.1.6 (ECB-AES256), the four blocks
        let key: [u8; 32] =
            unhex("603deb1015ca71be2b73aef0857d77811f352c073b6108d72d9810a30914dff4")
                .try_into()
                .unwrap();
        let ct = concat!(
            "f3eed1bdb5d2a03c064b5a7e3db181f8",
            "591ccb10d410ed26dc5ba74a31362870",
            "b6ed21b99ca6f4f9f153e7b1beafed1d",
            "23304b7a39f9f3ff067d8d8f9e24ecc7"
        );
        assert_eq!(hex(&decrypt(&key, &unhex(ct)).unwrap()), SP_PLAIN);
        for a in both256(&key) {
            let mut v = blocks(&unhex(SP_PLAIN));
            a.encrypt_blocks(&mut v);
            assert_eq!(hex(v.as_flattened()), ct);
            let mut d = unhex(ct);
            a.decrypt(&mut d);
            assert_eq!(hex(&d), SP_PLAIN);
        }
    }

    /// SP 800-38A F.5.1 / F.5.5 (CTR-AES128, CTR-AES256), the keystream made as a batch of counter blocks (f0f1..feff, +1 per block as a 128-bit big-endian integer)
    #[test]
    fn sp_800_38a_ctr_keystream_as_one_batch() {
        let counters: Vec<[u8; 16]> = (0..4u128)
            .map(|i| (0xf0f1f2f3f4f5f6f7f8f9fafbfcfdfeffu128 + i).to_be_bytes())
            .collect();
        let xor = |ks: &[[u8; 16]]| {
            let mut d = unhex(SP_PLAIN);
            d.iter_mut()
                .zip(ks.as_flattened())
                .for_each(|(x, k)| *x ^= k);
            hex(&d)
        };
        let ct128 = concat!(
            "874d6191b620e3261bef6864990db6ce",
            "9806f66b7970fdff8617187bb9fffdff",
            "5ae4df3edbd5d35e5b4f09020db03eab",
            "1e031dda2fbe03d1792170a0f3009cee"
        );
        let ct256 = concat!(
            "601ec313775789a5b7a7f504bbf3d228",
            "f443e3ca4d62b59aca84e990cacaf5c5",
            "2b0930daa23de94ce87017ba2d84988d",
            "dfc9c58db67aada613c2dd08457941a6"
        );
        let k128: [u8; 16] = unhex("2b7e151628aed2a6abf7158809cf4f3c")
            .try_into()
            .unwrap();
        let k256: [u8; 32] =
            unhex("603deb1015ca71be2b73aef0857d77811f352c073b6108d72d9810a30914dff4")
                .try_into()
                .unwrap();
        for a in both128(&k128) {
            let mut ks = counters.clone();
            a.encrypt_blocks(&mut ks);
            assert_eq!(xor(&ks), ct128);
        }
        for a in both256(&k256) {
            let mut ks = counters.clone();
            a.encrypt_blocks(&mut ks);
            assert_eq!(xor(&ks), ct256);
        }
    }

    /// The hardware against the software over many keys, batch lengths (0..=67 blocks: groups of 8 and every remainder) and the single-block calls, both key sizes, CBC
    /// with ragged lengths and ECB with tails. On a CPU without the instructions both sides are the software, and the test still holds.
    #[test]
    fn hardware_and_software_agree_on_random_inputs() {
        let mut rng = Rng(0x1ce_b00da);
        for round in 0..300 {
            let n = rng.below(68);
            let mut data = vec![[0u8; 16]; n];
            data.iter_mut().for_each(|b| rng.fill(b));
            let (mut x, mut y) = (data.clone(), data.clone());
            if round % 2 == 0 {
                let mut key = [0u8; 16];
                rng.fill(&mut key);
                let [h, s] = both128(&key);
                h.encrypt_blocks(&mut x);
                s.encrypt_blocks(&mut y);
                assert_eq!(x, y, "aes-128 encrypt, {n} blocks");
                // block by block equals the batch
                let mut z = data.clone();
                z.iter_mut().for_each(|b| h.encrypt_block(b));
                assert_eq!(x, z);
                h.decrypt_blocks(&mut x);
                s.decrypt_blocks(&mut y);
                assert_eq!(x, data, "aes-128 round trip, {n} blocks");
                assert_eq!(y, data);
                // decryption of arbitrary data, not only of our own ciphertext
                let (mut x, mut y) = (data.clone(), data.clone());
                h.decrypt_blocks(&mut x);
                y.iter_mut().for_each(|b| s.decrypt_block(b));
                assert_eq!(x, y, "aes-128 decrypt, {n} blocks");
                // CBC, a ragged length
                let mut iv = [0u8; 16];
                rng.fill(&mut iv);
                let flat = data.as_flattened();
                let cut = flat.len().saturating_sub(rng.below(16));
                assert_eq!(
                    h.cbc_decrypt(&iv, &flat[..cut]),
                    s.cbc_decrypt(&iv, &flat[..cut])
                );
                assert_eq!(
                    h.cbc_encrypt_pkcs7(&iv, &flat[..cut]),
                    s.cbc_encrypt_pkcs7(&iv, &flat[..cut])
                );
            } else {
                let mut key = [0u8; 32];
                rng.fill(&mut key);
                let [h, s] = both256(&key);
                h.encrypt_blocks(&mut x);
                s.encrypt_blocks(&mut y);
                assert_eq!(x, y, "aes-256 encrypt, {n} blocks");
                h.decrypt_blocks(&mut x);
                y.iter_mut().for_each(|b| s.decrypt_block(b));
                assert_eq!(x, data, "aes-256 round trip, {n} blocks");
                assert_eq!(y, data);
                // ECB with a tail of 0..15 bytes
                let mut d = data.as_flattened().to_vec();
                d.extend((0..rng.below(16)).map(|i| i as u8));
                let mut e = d.clone();
                h.decrypt(&mut d);
                s.decrypt(&mut e);
                assert_eq!(d, e, "aes-256 ecb, {} bytes", d.len());
            }
        }
    }
}
