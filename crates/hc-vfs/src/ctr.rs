//! AES-128-CTR as the NCA sections use it.
//!
//! The counter is a 16-byte block: `BE64(upper) || BE64(media offset / 0x10)`, incremented as a
//! **big-endian 128-bit** integer every 16 bytes.  Measured and cross-checked with LibHac on a real
//! `.nsp`: with this convention the section of a 3.5 KB `cnmt.nca` decrypts to a valid `PFS0`.

#![deny(unsafe_code)]

use ibuilder_shadersplit::aes::Aes128;

pub struct Ctr {
    cipher: Aes128,
    counter: [u8; 16],
    pub never_used: (),
}

impl Ctr {
    /// `upper` is the section's `UpperCounter` (fs header 0x140); `media_offset` is the section's
    /// absolute start inside the NCA.
    pub fn new(key: &[u8; 16], upper: u64, media_offset: u64) -> Ctr {
        let mut counter = [0u8; 16];
        counter[..8].copy_from_slice(&upper.to_be_bytes());
        counter[8..].copy_from_slice(&(media_offset / 0x10).to_be_bytes());
        Ctr {
            cipher: Aes128::new(key),
            counter,
            never_used: (),
        }
    }

    /// Decrypts `buf`, continuing from the counter the object holds.
    pub fn apply(&mut self, buf: &mut [u8]) {
        xor_keystream_from(&self.cipher, &mut self.counter, 0, buf);
    }

    /// One-shot: the keystream position is derived from the media offset alone.
    pub fn decrypt(key: &[u8; 16], upper: u64, media_offset: u64, buf: &mut [u8]) {
        Ctr::new(key, upper, media_offset).apply(buf);
    }
}

/// Keystream blocks made per [`Aes128::encrypt_blocks`] call: 512 bytes on the stack, enough for
/// the hardware's eight-block groups to stay full.
const BATCH: usize = 32;

/// XORs `buf` with the keystream starting `skip` (< 16) bytes into the block of `counter`, and
/// leaves `counter` one past the last block used: every 16 bytes of keystream, a partial first or
/// last block included, take one counter value and one increment, as the block-by-block loop did.
/// The blocks of a batch are encrypted together ([`Aes128::encrypt_blocks`]).
pub(crate) fn xor_keystream_from(
    cipher: &Aes128,
    counter: &mut [u8; 16],
    skip: usize,
    buf: &mut [u8],
) {
    debug_assert!(skip < 16);
    if buf.is_empty() {
        return;
    }
    let total = skip + buf.len();
    let mut ks = [[0u8; 16]; BATCH];
    // `done`: keystream bytes consumed so far, counted from the start of `counter`'s block
    let mut done = 0usize;
    while done < total {
        let n = (total - done).div_ceil(16).min(BATCH);
        for k in &mut ks[..n] {
            *k = *counter;
            add_one(counter);
        }
        cipher.encrypt_blocks(&mut ks[..n]);
        let from = if done == 0 { skip } else { 0 };
        let end = (16 * n).min(total - done);
        let dst = &mut buf[done + from - skip..done + end - skip];
        for (b, k) in dst.iter_mut().zip(&ks.as_flattened()[from..end]) {
            *b ^= k;
        }
        done += 16 * n;
    }
}

/// Big-endian 128-bit increment of the counter block (wrapping at 2^128).
pub(crate) fn add_one(counter: &mut [u8; 16]) {
    *counter = u128::from_be_bytes(*counter).wrapping_add(1).to_be_bytes();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counter_starts_at_the_media_offset_and_carries() {
        let c = Ctr::new(&[0u8; 16], 0, 0xC00);
        assert_eq!(&c.counter[8..], &0xC0u64.to_be_bytes());
        assert_eq!(&c.counter[..8], &[0u8; 8]);

        let mut t = [0u8; 16];
        t[8..].copy_from_slice(&0x1234u64.to_be_bytes());
        add_one(&mut t);
        assert_eq!(&t[8..], &0x1235u64.to_be_bytes());

        // a full low half carries into the upper half, never into the AES key
        let mut t = [0u8; 16];
        t[8..].copy_from_slice(&u64::MAX.to_be_bytes());
        add_one(&mut t);
        assert_eq!(&t[8..], &0u64.to_be_bytes());
        assert_eq!(&t[..8], &1u64.to_be_bytes());
    }

    /// CTR is its own inverse: the same keystream position applies both ways.
    #[test]
    fn apply_then_apply_restores() {
        let key = [0x5Au8; 16];
        let plain: Vec<u8> = (0..0x400u32).map(|i| (i % 251) as u8).collect();
        let mut buf = plain.clone();
        Ctr::decrypt(&key, 0, 0xC00, &mut buf);
        assert_ne!(buf, plain);
        Ctr::decrypt(&key, 0, 0xC00, &mut buf);
        assert_eq!(buf, plain);
    }

    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    /// A `Ctr` on the key as `Aes128::new` makes it (the hardware on Apple targets) and on the
    /// software one, from a raw counter block.
    fn both(key: &[u8; 16], counter: [u8; 16]) -> [Ctr; 2] {
        [
            Ctr {
                cipher: Aes128::new(key),
                counter,
                never_used: (),
            },
            Ctr {
                cipher: Aes128::software(key),
                counter,
                never_used: (),
            },
        ]
    }

    /// The block-by-block loop this module had before the batches, on the software cipher: the
    /// reference the batched keystream must equal byte for byte.
    fn reference(key: &[u8; 16], counter: &mut [u8; 16], skip: usize, buf: &mut [u8]) {
        let cipher = Aes128::software(key);
        let mut pos = 0;
        let mut first = true;
        while pos < buf.len() {
            let mut pad = *counter;
            cipher.encrypt_block(&mut pad);
            let from = if first { skip } else { 0 };
            let n = (16 - from).min(buf.len() - pos);
            for i in 0..n {
                buf[pos + i] ^= pad[from + i];
            }
            pos += n;
            first = false;
            // the byte-wise carry of the original
            for i in (0..16).rev() {
                let (v, carry) = counter[i].overflowing_add(1);
                counter[i] = v;
                if !carry {
                    break;
                }
            }
        }
    }

    /// NIST SP 800-38A F.5.1 / F.5.2 (CTR-AES128): the counter f0f1..feff, +1 per block as a
    /// 128-bit big-endian integer (the rule the NCA sections use), on both paths and for every
    /// split of the 64 bytes into two calls.
    #[test]
    fn sp_800_38a_f5_ctr_aes_128() {
        let key: [u8; 16] = unhex("2b7e151628aed2a6abf7158809cf4f3c")
            .try_into()
            .unwrap();
        let counter: [u8; 16] = unhex("f0f1f2f3f4f5f6f7f8f9fafbfcfdfeff")
            .try_into()
            .unwrap();
        let plain = unhex(concat!(
            "6bc1bee22e409f96e93d7e117393172a",
            "ae2d8a571e03ac9c9eb76fac45af8e51",
            "30c81c46a35ce411e5fbc1191a0a52ef",
            "f69f2445df4f9b17ad2b417be66c3710"
        ));
        let sealed = unhex(concat!(
            "874d6191b620e3261bef6864990db6ce",
            "9806f66b7970fdff8617187bb9fffdff",
            "5ae4df3edbd5d35e5b4f09020db03eab",
            "1e031dda2fbe03d1792170a0f3009cee"
        ));
        for split in (0..=64).step_by(16) {
            for mut c in both(&key, counter) {
                let mut buf = plain.clone();
                let (a, b) = buf.split_at_mut(split);
                c.apply(a);
                c.apply(b);
                assert_eq!(buf, sealed, "split {split}");
                // and F.5.2: decryption is the same keystream
                xor_keystream_from(&c.cipher, &mut counter.clone(), 0, &mut buf);
                assert_eq!(buf, plain);
            }
        }
    }

    /// The batched keystream against the reference loop: random keys, counters next to a 64-bit
    /// and a 128-bit carry, unaligned starts (`skip`), lengths across batch edges, and a stream
    /// cut into several `apply` calls (the counter carries over between them).
    #[test]
    fn batched_keystream_equals_the_block_loop() {
        let mut state = 0x5eed_u64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for round in 0..400 {
            let mut key = [0u8; 16];
            key.iter_mut().for_each(|b| *b = next() as u8);
            let low = match round % 4 {
                0 => u64::MAX - (next() % 70),
                _ => next(),
            };
            let high = if round % 8 == 4 { u64::MAX } else { next() };
            let mut counter = [0u8; 16];
            counter[..8].copy_from_slice(&high.to_be_bytes());
            counter[8..].copy_from_slice(&low.to_be_bytes());
            let len = (next() % 2200) as usize;
            let skip = (next() % 16) as usize;
            let data: Vec<u8> = (0..len).map(|_| next() as u8).collect();

            let mut want = data.clone();
            let mut want_counter = counter;
            reference(&key, &mut want_counter, skip, &mut want);
            for cipher in [Aes128::new(&key), Aes128::software(&key)] {
                let mut got = data.clone();
                let mut c = counter;
                xor_keystream_from(&cipher, &mut c, skip, &mut got);
                assert_eq!(got, want, "round {round}, len {len}, skip {skip}");
                assert_eq!(c, want_counter, "round {round}: counter after");
            }

            // aligned, cut into pieces whose lengths are multiples of 16 except the last
            let mut want = data.clone();
            reference(&key, &mut counter.clone(), 0, &mut want);
            for mut c in both(&key, counter) {
                let mut got = data.clone();
                let mut rest = &mut got[..];
                while !rest.is_empty() {
                    let cut = (16 * (next() % 40) as usize).min(rest.len());
                    let cut = if cut == 0 { rest.len() } else { cut };
                    let (a, b) = rest.split_at_mut(cut);
                    c.apply(a);
                    rest = b;
                }
                assert_eq!(got, want, "round {round}, pieces");
            }
        }
    }
}
