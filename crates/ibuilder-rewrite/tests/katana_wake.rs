//! Katana Engine's worker pool loses a wake-up: its producers call `notify_one` without the worker's mutex (`src/katana_wake.rs`). Synthetic modules only.

use super::dynamic_match_cuts::SynthImage;
use ibuilder_rewrite::{Options, rewrite};

const NOP: u32 = 0xd503_201f;
const RET: u32 = 0xd65f_03c0;
const TEXT_END: i64 = 0x4000;
const SIZE: usize = 0x8000;
const MU: u32 = 0xb4;
const CV: u32 = 0xbc;

fn bl(pc: i64, to: i64) -> u32 {
    0x9400_0000 | (((to - pc) / 4) as u32 & 0x03ff_ffff)
}
fn b(pc: i64, to: i64) -> u32 {
    0x1400_0000 | (((to - pc) / 4) as u32 & 0x03ff_ffff)
}
fn add(rd: u32, rn: u32, imm: u32) -> u32 {
    0x9100_0000 | (imm << 10) | (rn << 5) | rd
}

struct Plt {
    lock: i64,
    unlock: i64,
    wait: i64,
    notify: i64,
}

#[derive(Clone, Copy, Default)]
struct Shape {
    ldar: bool,
    duplicate_loop: bool,
    no_notify_import: bool,
    /// only one counter is read: an ordinary condition-variable wait, not the worker pool's
    one_counter: bool,
}

fn worker_loop(at: i64, plt: &Plt, shape: Shape) -> Vec<u32> {
    let load = |rt: u32, casal: u32| {
        if shape.ldar { 0x88df_fd40 | rt } else { casal }
    };
    vec![
        add(20, 23, MU),
        add(21, 23, CV),
        0xaa14_03e0, // mov x0, x20
        NOP,
        bl(at + 0x10, plt.lock),
        add(10, 23, 0x2c),
        load(8, 0x88e8_fd5f), // ldar w8, [x10] / casal w8, wzr, [x10]
        add(10, 23, 0x30),
        if shape.one_counter {
            NOP
        } else {
            load(9, 0x88e9_fd5f)
        },
        0x6b09_011f, // cmp w8, w9
        0x5400_00a1, // b.ne past the wait
        0xaa15_03e0, // mov x0, x21
        NOP,
        bl(at + 0x34, plt.wait),
        b(at + 0x38, at + 0x14),
        0xaa14_03e0, // mov x0, x20
        bl(at + 0x40, plt.unlock),
        RET,
    ]
}

struct Built {
    nso: Vec<u8>,
    plt: Plt,
}

/// the four callers: unlocked `bl` (0x1004), unlocked tail `b` (0x1104), already locked (0x1208), another offset (0x1304)
const CALLERS: [i64; 4] = [0x1004, 0x1104, 0x1208, 0x1304];

fn build(shape: Shape) -> Built {
    let mut img = SynthImage::new(TEXT_END, SIZE);
    let plt = Plt {
        lock: img.add_import("_ZNSt3__15mutex4lockEv"),
        unlock: img.add_import("_ZNSt3__15mutex6unlockEv"),
        wait: img.add_import("_ZNSt3__118condition_variable4waitERNS_11unique_lockINS_5mutexEEE"),
        notify: img.add_import(if shape.no_notify_import {
            "_ZNSt3__118condition_variable10notify_allEv"
        } else {
            "_ZNSt3__118condition_variable10notify_oneEv"
        }),
    };
    img.add_function(0x400, &worker_loop(0x400, &plt, shape));
    if shape.duplicate_loop {
        img.add_function(0x600, &worker_loop(0x600, &plt, shape));
    }
    img.add_function(0x1000, &[add(0, 8, CV), bl(0x1004, plt.notify), RET]);
    img.add_function(0x1100, &[add(0, 22, CV), b(0x1104, plt.notify)]);
    img.add_function(
        0x1200,
        &[
            bl(0x1200, plt.lock),
            add(0, 8, CV),
            bl(0x1208, plt.notify),
            RET,
        ],
    );
    img.add_function(0x1300, &[add(0, 8, CV + 8), bl(0x1304, plt.notify), RET]);
    let (bytes, _) = img.finish();

    // an uncompressed NSO0: text 0..0x4000, ro 0x4000..0x6000, data 0x6000..0x8000
    let mut f = vec![0u8; 0x100];
    f[..4].copy_from_slice(b"NSO0");
    let mut put = |o: usize, v: usize| f[o..o + 4].copy_from_slice(&(v as u32).to_le_bytes());
    for (i, (mo, sz)) in [(0, 0x4000), (0x4000, 0x2000), (0x6000, 0x2000)]
        .into_iter()
        .enumerate()
    {
        put(0x10 + i * 0x10, 0x100 + mo);
        put(0x14 + i * 0x10, mo);
        put(0x18 + i * 0x10, sz);
        put(0x60 + 4 * i, sz);
    }
    put(0x3c, 0x1000);
    f.extend_from_slice(&bytes);
    Built { nso: f, plt }
}

fn word(img: &[u8], at: i64) -> u32 {
    u32::from_le_bytes(img[at as usize..at as usize + 4].try_into().unwrap())
}
fn target(at: i64, w: u32) -> i64 {
    at + ((((w & 0x03ff_ffff) << 6) as i32 >> 6) as i64) * 4
}

fn run(shape: Shape) -> (Built, Vec<u8>, String) {
    let built = build(shape);
    let r = rewrite(
        &built.nso,
        "main",
        "main",
        &Options {
            workers: 1,
            no_relayout: true,
            ..Default::default()
        },
    )
    .unwrap();
    let mut out = Vec::new();
    r.write_patched(&mut out).unwrap();
    (built, out, r.log.join("\n"))
}

fn callers_untouched(built: &Built, out: &[u8]) {
    for at in CALLERS {
        assert_eq!(word(out, at), word(&built.nso[0x100..], at), "{at:#x}");
    }
}

#[test]
fn unlocked_notify_callers_take_the_workers_mutex_first() {
    for ldar in [false, true] {
        let (built, out, log) = run(Shape {
            ldar,
            ..Default::default()
        });
        assert!(
            log.contains("Katana worker wake fix at 2 notify_one callers (mutex +0xb4, cv +0xbc, loop main+0x410)"),
            "{log}"
        );
        let (bl_site, b_site) = (word(&out, 0x1004), word(&out, 0x1104));
        assert_eq!(bl_site >> 26, 0x25, "a bl stays a bl");
        assert_eq!(b_site >> 26, 0x05, "a tail b stays a b");
        let t = target(0x1004, bl_site);
        assert_eq!(t, target(0x1104, b_site), "one trampoline");
        assert!(t >= TEXT_END);
        let d = CV - MU;
        let plt = &built.plt;
        let want = [
            0xa9be_7bfd,             // stp x29, x30, [sp, #-0x20]!
            0xf900_0bf3,             // str x19, [sp, #0x10]
            0x9100_03fd,             // mov x29, sp
            0xd100_0013 | (d << 10), // sub x19, x0, #d
            0xaa13_03e0,             // mov x0, x19
            bl(t + 20, plt.lock),
            0xaa13_03e0,
            bl(t + 28, plt.unlock),
            add(0, 19, d),
            bl(t + 36, plt.notify),
            0xf940_0bf3, // ldr x19, [sp, #0x10]
            0xa8c2_7bfd, // ldp x29, x30, [sp], #0x20
            RET,
        ];
        let got: Vec<u32> = (0..want.len() as i64)
            .map(|i| word(&out, t + 4 * i))
            .collect();
        assert_eq!(got, want);
        // the locked caller and the other offset keep their call
        for at in [0x1208, 0x1304] {
            assert_eq!(word(&out, at), word(&built.nso[0x100..], at), "{at:#x}");
        }
    }
}

#[test]
fn two_worker_loops_leave_every_caller_alone() {
    let (built, out, log) = run(Shape {
        duplicate_loop: true,
        ..Default::default()
    });
    assert!(
        log.contains("[RED] main: 2 functions match Katana worker wake loop"),
        "{log}"
    );
    callers_untouched(&built, &out);
}

#[test]
fn another_game_is_not_touched() {
    for shape in [
        Shape {
            no_notify_import: true,
            ..Default::default()
        },
        Shape {
            one_counter: true,
            ..Default::default()
        },
    ] {
        let (built, out, log) = run(shape);
        assert!(!log.contains("Katana"), "{log}");
        callers_untouched(&built, &out);
    }
}
