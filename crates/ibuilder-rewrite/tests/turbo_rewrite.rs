//! `Options::apple_silicon_turbo` through the whole rewrite: the promoted words go through `Img::set` (so `changed.tsv`
//! lists them), plain `ldxr` / `stxr` loops are promoted after the exclusive-ordering pass, a loop naming x18 is left to
//! the x18 windows, and with the option off the output is what it always was.
//!
//! The module is the hand-built control image of `damaged_module.rs` (MOD0, dynamic section, eh_frame_hdr + CIE + FDE
//! over CODE..CODE+0x100), with two atomic-add loops as its code.

const LEN: usize = 0x2000;
const MOD0: usize = 0x80;
const EHS: usize = 0x200;
const EH: usize = 0x300;
const DYN: usize = 0x400;
const CODE: usize = 0x1000;
const X18: usize = CODE + 0x80;

fn put32(b: &mut [u8], o: usize, v: u32) {
    b[o..o + 4].copy_from_slice(&v.to_le_bytes());
}
fn put64(b: &mut [u8], o: usize, v: u64) {
    b[o..o + 8].copy_from_slice(&v.to_le_bytes());
}
fn get32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}

const NOP: u32 = 0xD503_201F;
/// clang's atomic increment with the ordering left out: `ldxr w8, [x0]; add w8, w8, w1; stxr w9, w8, [x0]; cbnz w9, -12`
const PLAIN_INC: [u32; 4] = [0x885F_7C08, 0x0B01_0108, 0x8809_7C08, 0x35FF_FFA9];
/// the same on x18: `ldaxr w8, [x18]; add w8, w8, w1; stlxr w9, w8, [x18]; cbnz w9, -12`
const X18_INC: [u32; 4] = [0x885F_FE48, 0x0B01_0108, 0x8809_FE48, 0x35FF_FFA9];

fn image() -> Vec<u8> {
    let mut b = vec![0u8; LEN];
    put32(&mut b, 4, MOD0 as u32);
    b[MOD0..MOD0 + 4].copy_from_slice(b"MOD0");
    put32(&mut b, MOD0 + 4, (DYN - MOD0) as u32);
    put32(&mut b, MOD0 + 16, (EHS - MOD0) as u32);
    put32(&mut b, MOD0 + 20, (EHS + 0x20 - MOD0) as u32);
    b[EHS..EHS + 4].copy_from_slice(&[1, 0x1B, 0x03, 0x3B]);
    put32(&mut b, EHS + 4, (EH - (EHS + 4)) as u32);
    put32(&mut b, EHS + 8, 1);
    let fde = EH + 0x20;
    put32(&mut b, EHS + 12, (CODE - EHS) as u32);
    put32(&mut b, EHS + 16, (fde - EHS) as u32);
    put32(&mut b, EH, 0x14);
    b[EH + 8] = 1;
    b[EH + 9..EH + 12].copy_from_slice(b"zR\0");
    b[EH + 12..EH + 17].copy_from_slice(&[1, 0x78, 30, 1, 0x1B]);
    put32(&mut b, fde, 0x14);
    put32(&mut b, fde + 4, (fde + 4 - EH) as u32);
    put32(&mut b, fde + 8, (CODE as i64 - (fde as i64 + 8)) as u32);
    put32(&mut b, fde + 12, 0x100);
    put64(&mut b, DYN, 0);
    // CODE: the plain loop, ret; X18: the x18 loop, ret (far apart: an x18 window looks 16 instructions around)
    for (i, w) in PLAIN_INC.iter().enumerate() {
        put32(&mut b, CODE + 4 * i, *w);
        put32(&mut b, X18 + 4 * i, X18_INC[i]);
    }
    put32(&mut b, CODE + 0x10, 0xD65F_03C0);
    put32(&mut b, X18 + 0x10, 0xD65F_03C0);
    b
}

/// An uncompressed NSO0 whose text segment is `image`.
fn nso_of(image: &[u8]) -> Vec<u8> {
    let page = |v: usize| (v + 0xFFF) & !0xFFF;
    let mut f = vec![0u8; 0x100];
    f[..4].copy_from_slice(b"NSO0");
    let end = page(image.len());
    for (i, (fo, mo, sz)) in [
        (0x100usize, 0usize, image.len()),
        (0x100 + image.len(), end, 0),
        (0x100 + image.len(), end, 0),
    ]
    .into_iter()
    .enumerate()
    {
        put32(&mut f, 0x10 + i * 0x10, fo as u32);
        put32(&mut f, 0x14 + i * 0x10, mo as u32);
        put32(&mut f, 0x18 + i * 0x10, sz as u32);
        put32(&mut f, 0x60 + 4 * i, sz as u32);
    }
    f.extend_from_slice(image);
    f
}

fn rewrite(turbo: bool) -> ibuilder_rewrite::Rewritten {
    let nso = nso_of(&image());
    ibuilder_rewrite::rewrite(
        &nso,
        "t.nso",
        "sdk",
        &ibuilder_rewrite::Options {
            workers: 1,
            apple_silicon_turbo: turbo,
            ..Default::default()
        },
    )
    .unwrap_or_else(|e| panic!("rewrite (turbo={turbo}): {e}"))
}

fn changed_runs(r: &ibuilder_rewrite::Rewritten) -> Vec<(usize, usize)> {
    r.changed
        .lines()
        .filter(|l| !l.starts_with('#'))
        .map(|l| {
            let (o, n) = l.split_once('\t').unwrap();
            let p = |s: &str| usize::from_str_radix(s.trim_start_matches("0x"), 16).unwrap();
            (p(o), p(n))
        })
        .collect()
}

#[test]
fn turbo_promotes_through_img_set_after_ordering_and_leaves_x18_loops() {
    let off = rewrite(false);
    let on = rewrite(true);

    // off: the plain loop only gained ordering (not a change), nothing says turbo
    assert_eq!(get32(&off.image, CODE), PLAIN_INC[0] | 0x8000);
    assert_eq!(get32(&off.image, CODE + 8), PLAIN_INC[2] | 0x8000);
    assert!(!off.log.iter().any(|l| l.contains("[turbo]")));
    assert!(
        !changed_runs(&off)
            .iter()
            .any(|&(o, n)| o < CODE + 16 && CODE < o + n),
        "{}",
        off.changed
    );

    // on: the (ordered) plain loop is an ldaddal with its add and the status cleared
    let words: Vec<u32> = (0..4).map(|k| get32(&on.image, CODE + 4 * k)).collect();
    assert_eq!(words, [0xB8E1_0008, 0x0B01_0108, 0x2A1F_03E9, NOP]);
    assert!(
        on.log
            .iter()
            .any(|l| l.contains("[turbo] promoted 1 ldadd + 0 swp")),
        "{:?}",
        on.log
    );
    // ... and changed.tsv knows every word that differs (the add is the same instruction): it
    // did not when turbo wrote the image behind Img's back
    let runs = changed_runs(&on);
    let listed = |w: usize| runs.iter().any(|&(o, n)| o <= w && w < o + n);
    assert!(
        listed(CODE) && !listed(CODE + 4) && listed(CODE + 8) && listed(CODE + 12),
        "{}",
        on.changed
    );

    // the x18 loop is not an LSE atomic: whatever the x18 logic made of it is the same with turbo on
    for k in 0..4 {
        let o = X18 + 4 * k;
        assert_eq!(get32(&on.image, o), get32(&off.image, o), "word {o:#x}");
    }
    assert_eq!(on.patch, off.patch);
}
