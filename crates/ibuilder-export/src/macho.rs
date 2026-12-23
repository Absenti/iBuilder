//! What the exporter needs to know about a Mach-O file: is it one it must sign, and which entitlements does its
//! current signature carry.
use std::fs::File;
use std::io::{self, Read};
use std::os::unix::fs::FileExt;
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Not a Mach-O (or too short to be one).
    No,
    /// A thin 64-bit little-endian Mach-O (`MH_EXECUTE`, `MH_DYLIB`, `MH_BUNDLE`): what ibuilder-sign signs.
    Thin64 { filetype: u32 },
    /// A universal binary or a 32-bit image: the exporter refuses to ship one it cannot sign.
    Other,
}

pub fn kind(path: &Path) -> io::Result<Kind> {
    let mut f = File::open(path)?;
    let mut h = [0u8; 16];
    let n = f.read(&mut h)?;
    if n < 16 {
        return Ok(Kind::No);
    }
    let magic = u32::from_le_bytes(h[0..4].try_into().unwrap());
    Ok(match magic {
        0xFEED_FACF => {
            let ft = u32::from_le_bytes(h[12..16].try_into().unwrap());
            if matches!(ft, 2 | 6 | 8) {
                Kind::Thin64 { filetype: ft }
            } else {
                Kind::No
            }
        }
        0xBEBA_FECA | 0xCAFE_BABE | 0xFEED_FACE | 0xCEFA_EDFE | 0xBFBA_FECA | 0xCAFE_BABF => {
            Kind::Other
        }
        _ => Kind::No,
    })
}

/// `(offset, length)` of the arm64 slice of a universal (fat) Mach-O, or `None` when the file is not one, has no arm64 slice, or the slice
/// is not a thin 64-bit Mach-O. Big-endian header: `0xCAFEBABE`, the count, then 20 bytes per slice (cpu type, subtype, offset, size, align).
pub fn arm64_slice(path: &Path) -> Option<(u64, u64)> {
    const CPU_ARM64: u32 = 0x0100_000C;
    let f = File::open(path).ok()?;
    let md = f.metadata().ok()?;
    let mut h = [0u8; 8];
    f.read_exact_at(&mut h, 0).ok()?;
    if u32::from_be_bytes(h[0..4].try_into().ok()?) != 0xCAFE_BABE {
        return None;
    }
    let n = u32::from_be_bytes(h[4..8].try_into().ok()?) as usize;
    if n == 0 || n > 16 {
        return None;
    }
    for i in 0..n {
        let mut a = [0u8; 20];
        f.read_exact_at(&mut a, 8 + 20 * i as u64).ok()?;
        let be = |o: usize| u32::from_be_bytes(a[o..o + 4].try_into().unwrap());
        if be(0) == CPU_ARM64 {
            let (off, len) = (be(8) as u64, be(12) as u64);
            if off.checked_add(len)? > md.len() {
                return None;
            }
            let mut m = [0u8; 4];
            f.read_exact_at(&mut m, off).ok()?;
            return (u32::from_le_bytes(m) == 0xFEED_FACF).then_some((off, len));
        }
    }
    None
}

/// The XML entitlements of the signature a thin Mach-O carries now (`None`: unsigned, or no entitlements blob).
pub fn entitlements_of(path: &Path) -> Option<Vec<u8>> {
    let f = File::open(path).ok()?;
    let mut h = [0u8; 32];
    f.read_exact_at(&mut h, 0).ok()?;
    if u32::from_le_bytes(h[0..4].try_into().ok()?) != 0xFEED_FACF {
        return None;
    }
    let ncmds = u32::from_le_bytes(h[16..20].try_into().ok()?) as usize;
    let sizeofcmds = u32::from_le_bytes(h[20..24].try_into().ok()?) as usize;
    if sizeofcmds > 8 << 20 {
        return None;
    }
    let mut cmds = vec![0u8; sizeofcmds];
    f.read_exact_at(&mut cmds, 32).ok()?;
    let mut off = 0usize;
    let (mut dataoff, mut datasize) = (0u64, 0u64);
    for _ in 0..ncmds {
        let cmd = u32::from_le_bytes(cmds.get(off..off + 4)?.try_into().ok()?);
        let size = u32::from_le_bytes(cmds.get(off + 4..off + 8)?.try_into().ok()?) as usize;
        if size < 8 {
            return None;
        }
        if cmd == 0x1D {
            dataoff = u32::from_le_bytes(cmds.get(off + 8..off + 12)?.try_into().ok()?) as u64;
            datasize = u32::from_le_bytes(cmds.get(off + 12..off + 16)?.try_into().ok()?) as u64;
        }
        off += size;
    }
    if !(20..=64 << 20).contains(&datasize) {
        return None;
    }
    let mut blob = vec![0u8; datasize as usize];
    f.read_exact_at(&mut blob, dataoff).ok()?;
    let be = |o: usize| {
        blob.get(o..o + 4)
            .map(|b| u32::from_be_bytes(b.try_into().unwrap()))
    };
    if be(0)? != 0xFADE_0CC0 {
        return None;
    }
    let count = be(8)? as usize;
    for i in 0..count.min(16) {
        if be(12 + 8 * i)? == 5 {
            let at = be(16 + 8 * i)? as usize;
            if be(at)? != 0xFADE_7171 {
                return None;
            }
            let len = be(at + 4)? as usize;
            return blob.get(at + 8..at + len).map(<[u8]>::to_vec);
        }
    }
    None
}

/// LiveContainer's `LCPatchExecSlice` (LiveContainer/LCMachOUtils.m) rewrites the executable of every app it installs, in place
/// and without a backup, so that it can `dlopen` it: `MH_EXECUTE` becomes `MH_DYLIB` (`MH_NO_REEXPORTED_DYLIBS` set, `MH_PIE`
/// cleared), `__PAGEZERO` shrinks to one page at `0x1_0000_0000 - 0x4000`, an `LC_ID_DYLIB` is inserted (or written over
/// `LC_LOAD_DYLINKER` when the header has no room) and a `LC_LOAD_DYLIB @loader_path/../../Tweaks/TweakLoader.dylib` (or the
/// placeholder command `0x114514`) is appended. iBuilderNX running inside LiveContainer exports its own bundle, so the player
/// inherited that dylib as its main executable, and iOS refuses to open it (« doit être mis à jour »).
///
/// This undoes the patch on a thin arm64 file: `Ok(true)` when it was a LiveContainer-patched executable (a `MH_DYLIB` with an
/// `LC_MAIN`) and is now an `MH_EXECUTE` again, `Ok(false)` when there was nothing to undo. The code signature is left as is: the
/// export signs the file afterwards.
pub fn undo_live_container_patch(path: &Path) -> io::Result<bool> {
    use std::fs::OpenOptions;
    let f = OpenOptions::new().read(true).write(true).open(path)?;
    let mut h = [0u8; 32];
    f.read_exact_at(&mut h, 0)?;
    let rd = |b: &[u8], o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
    if rd(&h, 0) != 0xFEED_FACF || rd(&h, 12) != MH_DYLIB {
        return Ok(false);
    }
    let ncmds = rd(&h, 16) as usize;
    let sizeofcmds = rd(&h, 20) as usize;
    let bad = |why: &str| io::Error::new(io::ErrorKind::InvalidData, why.to_string());
    if sizeofcmds > 8 << 20 {
        return Err(bad("load commands trop grandes"));
    }
    let mut cmds = vec![0u8; sizeofcmds];
    f.read_exact_at(&mut cmds, 32)?;
    let mut list: Vec<Vec<u8>> = Vec::with_capacity(ncmds);
    let mut off = 0usize;
    for _ in 0..ncmds {
        if off + 8 > cmds.len() {
            return Err(bad("load command tronquée"));
        }
        let size = rd(&cmds, off + 4) as usize;
        if size < 8 || off + size > cmds.len() {
            return Err(bad("taille de load command invalide"));
        }
        list.push(cmds[off..off + size].to_vec());
        off += size;
    }
    if !list.iter().any(|c| rd(c, 0) == LC_MAIN) {
        return Ok(false); // a real dylib, not an executable LiveContainer turned into one
    }
    let has_dylinker = list.iter().any(|c| rd(c, 0) == LC_LOAD_DYLINKER);
    let mut kept: Vec<Vec<u8>> = Vec::with_capacity(list.len());
    let mut id_seen = false;
    for mut c in list {
        match rd(&c, 0) {
            LC_ID_DYLIB if !id_seen => {
                id_seen = true;
                if !has_dylinker {
                    // LiveContainer wrote its LC_ID_DYLIB over LC_LOAD_DYLINKER (no room in the header): put dyld back
                    let path = b"/usr/lib/dyld\0";
                    if c.len() < 12 + path.len() {
                        return Err(bad("pas de place pour LC_LOAD_DYLINKER"));
                    }
                    c[0..4].copy_from_slice(&LC_LOAD_DYLINKER.to_le_bytes());
                    c[8..12].copy_from_slice(&12u32.to_le_bytes());
                    c[12..].fill(0);
                    c[12..12 + path.len()].copy_from_slice(path);
                    kept.push(c);
                }
            }
            LC_LC_PLACEHOLDER => {}
            // any LiveContainer build: the tweak loader under whatever path, strong or weak
            LC_LOAD_DYLIB | LC_LOAD_WEAK_DYLIB if is_tweak_loader(dylib_name(&c)) => {}
            LC_SEGMENT_64 if c.len() >= 40 && &c[8..18] == b"__PAGEZERO" => {
                if rd(&c, 24) == 0xFFFF_C000
                    && rd(&c, 28) == 0
                    && rd(&c, 32) == 0x4000
                    && rd(&c, 36) == 0
                {
                    c[24..32].copy_from_slice(&0u64.to_le_bytes());
                    c[32..40].copy_from_slice(&0x1_0000_0000u64.to_le_bytes());
                }
                kept.push(c);
            }
            _ => kept.push(c),
        }
    }
    let mut out: Vec<u8> = kept.concat();
    let new_size = out.len();
    out.resize(sizeofcmds, 0); // the freed bytes go back to the header padding
    let flags = (rd(&h, 24) & !MH_NO_REEXPORTED_DYLIBS) | MH_PIE;
    h[12..16].copy_from_slice(&MH_EXECUTE.to_le_bytes());
    h[16..20].copy_from_slice(&(kept.len() as u32).to_le_bytes());
    h[20..24].copy_from_slice(&(new_size as u32).to_le_bytes());
    h[24..28].copy_from_slice(&flags.to_le_bytes());
    f.write_all_at(&out, 32)?;
    f.write_all_at(&h, 0)?;
    f.sync_all()?;
    Ok(true)
}

/// The C string a `dylib_command` names (its offset is at byte 8).
fn dylib_name(c: &[u8]) -> &[u8] {
    let at = c.get(8..12).map_or(usize::MAX, |b| {
        u32::from_le_bytes(b.try_into().unwrap()) as usize
    });
    let s = c.get(at..).unwrap_or(&[]);
    &s[..s.iter().position(|&b| b == 0).unwrap_or(s.len())]
}

/// `TweakLoader.dylib` itself, under any directory (not `MyTweakLoader.dylib`).
fn is_tweak_loader(name: &[u8]) -> bool {
    name == TWEAK_LOADER || name.ends_with(b"/TweakLoader.dylib")
}

const MH_EXECUTE: u32 = 2;
const MH_DYLIB: u32 = 6;
const MH_PIE: u32 = 0x20_0000;
const MH_NO_REEXPORTED_DYLIBS: u32 = 0x10_0000;
const LC_SEGMENT_64: u32 = 0x19;
const LC_LOAD_DYLIB: u32 = 0xC;
const LC_ID_DYLIB: u32 = 0xD;
const LC_LOAD_DYLINKER: u32 = 0xE;
const LC_LOAD_WEAK_DYLIB: u32 = 0x8000_0018;
const LC_MAIN: u32 = 0x8000_0028;
/// LiveContainer's placeholder for the tweak loader when injection is off (a `libc++` load under an unknown command number).
const LC_LC_PLACEHOLDER: u32 = 0x11_4514;
const TWEAK_LOADER: &[u8] = b"@loader_path/../../Tweaks/TweakLoader.dylib";

#[cfg(test)]
mod tests {
    use super::*;

    fn cmd(id: u32, body: &[u8]) -> Vec<u8> {
        let size = (8 + body.len()).div_ceil(8) * 8;
        let mut c = Vec::with_capacity(size);
        c.extend_from_slice(&id.to_le_bytes());
        c.extend_from_slice(&(size as u32).to_le_bytes());
        c.extend_from_slice(body);
        c.resize(size, 0);
        c
    }
    fn dylib(id: u32, name: &str) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&24u32.to_le_bytes()); // name offset
        b.extend_from_slice(&[0u8; 12]); // timestamp, versions
        b.extend_from_slice(name.as_bytes());
        b.push(0);
        cmd(id, &b)
    }
    fn pagezero(addr: u64, size: u64) -> Vec<u8> {
        let mut b = vec![0u8; 64];
        b[0..10].copy_from_slice(b"__PAGEZERO");
        b[16..24].copy_from_slice(&addr.to_le_bytes());
        b[24..32].copy_from_slice(&size.to_le_bytes());
        cmd(LC_SEGMENT_64, &b)
    }
    fn dylinker() -> Vec<u8> {
        let mut b = 12u32.to_le_bytes().to_vec();
        b.extend_from_slice(b"/usr/lib/dyld\0");
        cmd(LC_LOAD_DYLINKER, &b)
    }
    fn image(filetype: u32, flags: u32, cmds: &[Vec<u8>], pad: usize) -> Vec<u8> {
        let body: Vec<u8> = cmds.concat();
        let mut f = Vec::new();
        for v in [
            0xFEED_FACFu32,
            0x0100_000C,
            0,
            filetype,
            cmds.len() as u32,
            body.len() as u32,
            flags,
            0,
        ] {
            f.extend_from_slice(&v.to_le_bytes());
        }
        f.extend_from_slice(&body);
        f.resize(f.len() + pad, 0);
        f.extend_from_slice(b"TEXT");
        f
    }
    fn main_cmd() -> Vec<u8> {
        cmd(LC_MAIN, &[0u8; 16])
    }
    fn tmp(name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("ibx-lcpatch-{}-{name}", std::process::id()));
        std::fs::write(&p, bytes).unwrap();
        p
    }

    #[test]
    fn a_livecontainer_patched_executable_is_an_executable_again() {
        let flags = 0x85 | MH_PIE;
        let common = [
            dylinker(),
            main_cmd(),
            dylib(LC_LOAD_DYLIB, "/usr/lib/libSystem.B.dylib"),
        ];
        let original = image(
            MH_EXECUTE,
            flags,
            &[&[pagezero(0, 0x1_0000_0000)][..], &common[..]].concat(),
            0x200,
        );
        // what LCPatchExecSlice leaves: LC_ID_DYLIB first, the page zero shrunk, the tweak loader appended
        let patched_cmds = [
            &[
                dylib(LC_ID_DYLIB, "HyperCore"),
                pagezero(0xFFFF_C000, 0x4000),
            ][..],
            &common[..],
            &[dylib(
                LC_LOAD_DYLIB,
                "@loader_path/../../Tweaks/TweakLoader.dylib",
            )][..],
        ]
        .concat();
        let grown: usize =
            patched_cmds.iter().map(Vec::len).sum::<usize>() - (original.len() - 32 - 0x200 - 4);
        let patched = image(
            MH_DYLIB,
            (flags & !MH_PIE) | MH_NO_REEXPORTED_DYLIBS,
            &patched_cmds,
            0x200 - grown,
        );
        assert_eq!(patched.len(), original.len());
        let p = tmp("patched", &patched);
        assert!(undo_live_container_patch(&p).unwrap());
        assert_eq!(std::fs::read(&p).unwrap(), original);
        assert_eq!(
            kind(&p).unwrap(),
            Kind::Thin64 {
                filetype: MH_EXECUTE
            }
        );
        // a second pass has nothing to do
        assert!(!undo_live_container_patch(&p).unwrap());
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn the_dylinker_livecontainer_overwrote_comes_back_and_real_dylibs_are_left_alone() {
        // no room in the header: LiveContainer wrote LC_ID_DYLIB over LC_LOAD_DYLINKER, and found no room for the tweak loader
        let mut id = dylinker();
        id[0..4].copy_from_slice(&LC_ID_DYLIB.to_le_bytes());
        id[8..12].copy_from_slice(&24u32.to_le_bytes());
        let patched = image(
            MH_DYLIB,
            MH_NO_REEXPORTED_DYLIBS,
            &[pagezero(0xFFFF_C000, 0x4000), id, main_cmd()],
            0,
        );
        let p = tmp("dylinker", &patched);
        assert!(undo_live_container_patch(&p).unwrap());
        let want = image(
            MH_EXECUTE,
            MH_PIE,
            &[pagezero(0, 0x1_0000_0000), dylinker(), main_cmd()],
            0,
        );
        assert_eq!(std::fs::read(&p).unwrap(), want);
        // a framework (a dylib without LC_MAIN) is not touched
        let fw = image(MH_DYLIB, 0, &[dylib(LC_ID_DYLIB, "OpenSSL")], 8);
        let q = tmp("framework", &fw);
        assert!(!undo_live_container_patch(&q).unwrap());
        assert_eq!(std::fs::read(&q).unwrap(), fw);
        let _ = std::fs::remove_file(p);
        let _ = std::fs::remove_file(q);
    }

    #[test]
    fn the_tweak_loader_goes_under_any_path_strong_or_weak_and_lookalikes_stay() {
        let keep = [
            dylinker(),
            main_cmd(),
            dylib(LC_LOAD_DYLIB, "@rpath/MyTweakLoader.dylib"),
        ];
        let weak = dylib(
            LC_LOAD_WEAK_DYLIB,
            "@executable_path/Frameworks/TweakLoader.dylib",
        );
        let strong = dylib(
            LC_LOAD_DYLIB,
            "/private/var/LiveContainer/TweakLoader.dylib",
        );
        let gone = weak.len() + strong.len();
        let patched = image(
            MH_DYLIB,
            MH_NO_REEXPORTED_DYLIBS,
            &[
                &[pagezero(0xFFFF_C000, 0x4000)][..],
                &keep[..],
                &[weak, strong][..],
            ]
            .concat(),
            0,
        );
        let p = tmp("weak", &patched);
        assert!(undo_live_container_patch(&p).unwrap());
        let want = image(
            MH_EXECUTE,
            MH_PIE,
            &[&[pagezero(0, 0x1_0000_0000)][..], &keep[..]].concat(),
            gone,
        );
        assert_eq!(std::fs::read(&p).unwrap(), want);
        let _ = std::fs::remove_file(p);
    }
}
