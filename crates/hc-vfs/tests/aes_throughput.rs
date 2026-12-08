//! AES throughput per core, hardware against software: the raw cipher (one block per call, and
//! batches) and the NCA modes built on it (CTR as the sections use it, XTS as the header uses it).
//! A measurement, not a check, so it is ignored by default:
//!
//! ```text
//! cargo test --release -p hc-vfs --test aes_throughput -- --ignored --nocapture
//! ```
use std::hint::black_box;
use std::time::Instant;

use hc_vfs::ctr::Ctr;
use hc_vfs::xts::Xts;
use ibuilder_shadersplit::aes::Aes128;

const MIB: usize = 1 << 20;

/// MB/s of `f` run over `bytes` bytes, the best of three runs
fn rate(bytes: usize, mut f: impl FnMut()) -> f64 {
    (0..3)
        .map(|_| {
            let t = Instant::now();
            f();
            bytes as f64 / t.elapsed().as_secs_f64() / 1e6
        })
        .fold(0.0, f64::max)
}

#[test]
#[ignore = "a measurement: run with --ignored --nocapture"]
fn aes_throughput() {
    let key = [0x3cu8; 16];
    println!(
        "hardware AES available: {}",
        ibuilder_shadersplit::aes::hardware()
    );
    for (name, cipher) in [
        ("hardware", Aes128::new(&key)),
        ("software", Aes128::software(&key)),
    ] {
        let n = if cipher.is_hardware() {
            256 * MIB
        } else {
            16 * MIB
        };
        let mut blocks = vec![[0x5au8; 16]; n / 16];
        let one = rate(n, || {
            for b in blocks.iter_mut() {
                cipher.encrypt_block(b);
            }
            black_box(&blocks);
        });
        let one_dec = rate(n, || {
            for b in blocks.iter_mut() {
                cipher.decrypt_block(b);
            }
            black_box(&blocks);
        });
        let batch = rate(n, || {
            for c in blocks.chunks_mut(32) {
                cipher.encrypt_blocks(c);
            }
            black_box(&blocks);
        });
        let batch_dec = rate(n, || {
            for c in blocks.chunks_mut(32) {
                cipher.decrypt_blocks(c);
            }
            black_box(&blocks);
        });
        println!(
            "AES-128 {name}: one block per call {one:.0} MB/s encrypt, {one_dec:.0} MB/s decrypt; batches of 32 {batch:.0} MB/s encrypt, {batch_dec:.0} MB/s decrypt"
        );
    }
    // the modes, through their public API (Aes128::new inside: the hardware on Apple targets; with
    // IBUILDER_AES_SOFTWARE=1 the software)
    let n = if ibuilder_shadersplit::aes::hardware() {
        256 * MIB
    } else {
        16 * MIB
    };
    let mut buf = vec![0u8; n];
    let ctr = rate(n, || {
        for c in buf.chunks_mut(256 * 1024) {
            Ctr::decrypt(&key, 7, 0xC00, c);
        }
        black_box(&buf);
    });
    let ctr_odd = rate(n, || {
        // unaligned, through the CTR-Ex/sparse keystream (an offset 3 bytes into a block)
        Ctr::new(&key, 7, 0xC00).apply(&mut buf[3..]);
        black_box(&buf);
    });
    let xts = Xts::new(&[0x11u8; 32]);
    let x = rate(n, || {
        xts.decrypt(0, &mut buf);
        black_box(&buf);
    });
    println!(
        "modes (Aes128::new): CTR {ctr:.0} MB/s (256 KiB reads), CTR one stream {ctr_odd:.0} MB/s, XTS {x:.0} MB/s"
    );
}
