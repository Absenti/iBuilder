//! Kaiko / Keen's PakFileDevice archives (`keen_pak_shaders`, `aplib_decompress`, nxnative 99250a1a: Darksiders Warmastered Edition, whose `main` holds one with the 77 BNSH files of its
//! interface, films and effects).
//!
//! `KPKl` (little-endian) or `bKPK` (big-endian), u32 flags (0), u32 align, u32 block size, u64 the directory's place, u64 0. The directory: a count, then {u32 hash, u32 place / align} for
//! each entry. An entry: u32 length, u32 blocks; with blocks, their stored lengths and as many aPLib streams, without, the data. Only what is asked for is read: such an archive may be a
//! file of its own.

use crate::bytes::sl;
use crate::error::{Failure, Res};
use crate::red;
use crate::scan::scan_blob;
use crate::scan_types::{Ctx, Shader};
use crate::source::{Source, find_from};

pub const MAGICS: [&[u8; 4]; 2] = [b"KPKl", b"bKPK"];

fn ioerr(e: std::io::Error) -> Failure {
    Failure::Red(format!("OSError: {e}"))
}

/// The bits of an aPLib stream, a byte of eight whenever they run out, among the bytes it copies
struct Bits<'a> {
    d: &'a [u8],
    at: usize,
    tag: u8,
    left: u8,
}

impl Bits<'_> {
    fn byte(&mut self, what: &str) -> Result<u8, String> {
        let b = *self.d.get(self.at).ok_or(what)?;
        self.at += 1;
        Ok(b)
    }
    fn bit(&mut self) -> Result<bool, String> {
        if self.left == 0 {
            self.tag = self.byte("truncated aPLib bitstream")?;
            self.left = 8;
        }
        let b = self.tag & 0x80 != 0;
        self.tag <<= 1;
        self.left -= 1;
        Ok(b)
    }
    fn gamma(&mut self) -> Result<usize, String> {
        let mut v = 1usize;
        loop {
            v = v << 1 | usize::from(self.bit()?);
            if v > 0x100_0000 {
                return Err("overflow in aPLib gamma code".into());
            }
            if !self.bit()? {
                return Ok(v);
            }
        }
    }
}

/// `aplib_decompress(src, max_out)`: one aPLib stream (aP_depack), at most `max_out` bytes
pub fn aplib_decompress(src: &[u8], max_out: usize) -> Result<Vec<u8>, String> {
    let (Some(&first), true) = (src.first(), max_out > 0) else {
        return Err("empty aPLib block".into());
    };
    let mut b = Bits {
        d: src,
        at: 1,
        tag: 0,
        left: 0,
    };
    let mut out = vec![first];
    let copy = |out: &mut Vec<u8>, offset: usize, n: usize| -> Result<(), String> {
        if offset == 0 || offset > out.len() {
            return Err(format!(
                "aPLib offset {offset} invalid at output {}",
                out.len()
            ));
        }
        if n > max_out - out.len() {
            return Err("aPLib block exceeds expected size".into());
        }
        for _ in 0..n {
            out.push(out[out.len() - offset]);
        }
        Ok(())
    };
    // the last offset, and was the last thing a match (a match right after one is written otherwise)
    let (mut last, mut after_match) = (0usize, false);
    loop {
        if !b.bit()? {
            let v = b.byte("truncated aPLib literal")?;
            if out.len() >= max_out {
                return Err("aPLib block exceeds expected size".into());
            }
            out.push(v);
            after_match = false;
        } else if !b.bit()? {
            let mut offset = b.gamma()?;
            if !after_match && offset == 2 {
                let n = b.gamma()?;
                copy(&mut out, last, n)?;
            } else {
                offset -= if after_match { 2 } else { 3 };
                offset = offset << 8 | usize::from(b.byte("truncated aPLib match offset")?);
                let n = b.gamma()?
                    + usize::from(offset >= 32000)
                    + usize::from(offset >= 1280)
                    + 2 * usize::from(offset < 128);
                copy(&mut out, offset, n)?;
                last = offset;
            }
            after_match = true;
        } else if !b.bit()? {
            let v = usize::from(b.byte("truncated aPLib short match")?);
            if v >> 1 == 0 {
                return Ok(out);
            }
            last = v >> 1;
            copy(&mut out, last, 2 + (v & 1))?;
            after_match = true;
        } else {
            let mut offset = 0;
            for _ in 0..4 {
                offset = offset << 1 | usize::from(b.bit()?);
            }
            if offset != 0 {
                copy(&mut out, offset, 1)?;
            } else if out.len() < max_out {
                out.push(0);
            } else {
                return Err("aPLib block exceeds expected size".into());
            }
            after_match = false;
        }
    }
}

/// The archive that may start at `base`: its block size, its entries' places and its directory's, from `base`
struct Archive {
    base: u64,
    big: bool,
    block: u64,
    entries: Vec<u64>,
    directory: u64,
}

impl Archive {
    fn u32(big: bool, d: &[u8], at: usize) -> u64 {
        let b: [u8; 4] = sl(d, at, at + 4).try_into().unwrap_or_default();
        u64::from(if big {
            u32::from_be_bytes(b)
        } else {
            u32::from_le_bytes(b)
        })
    }

    /// None: the four letters at `base` are part of something else
    fn at(src: &dyn Source, base: u64, big: bool) -> Res<Option<Archive>> {
        let left = src.len() - base;
        let h = src.read(base, 0x20).map_err(ioerr)?;
        if h.len() < 0x20 {
            return Ok(None);
        }
        let u = |at| Self::u32(big, &h, at);
        let (flags, align, block) = (u(4), u(8), u(12));
        let directory = if big {
            u(16) << 32 | u(20)
        } else {
            u(20) << 32 | u(16)
        };
        if flags != 0
            || !align.is_power_of_two()
            || align > 0x10000
            || !(0x100..=0x100_0000).contains(&block)
            || directory < 0x20
            || directory > left - 4
        {
            return Ok(None);
        }
        let count = src.read(base + directory, 4).map_err(ioerr)?;
        let count = Self::u32(big, &count, 0);
        if count == 0 || count > 0x10_0000 || 4 + 8 * count > left - directory {
            return Ok(None);
        }
        let table = src
            .read(base + directory + 4, 8 * count as usize)
            .map_err(ioerr)?;
        let entries: Vec<u64> = (0..count as usize)
            .map(|i| Self::u32(big, &table, 8 * i + 4) * align)
            .collect();
        let inside = |&e: &u64| 0x20 <= e && e + 8 <= directory;
        Ok(entries.iter().all(inside).then_some(Archive {
            base,
            big,
            block,
            entries,
            directory,
        }))
    }

    /// The length an entry says it unpacks to, and the number of its blocks
    fn sizes(&self, src: &dyn Source, entry: u64) -> Res<(u64, u64)> {
        let h = src.read(self.base + entry, 8).map_err(ioerr)?;
        Ok((Self::u32(self.big, &h, 0), Self::u32(self.big, &h, 4)))
    }

    fn data(&self, src: &dyn Source, entry: u64, label: &str) -> Res<Vec<u8>> {
        let (size, blocks) = self.sizes(src, entry)?;
        let read = |from: u64, to: u64| {
            src.read(self.base + from, (to - from) as usize)
                .map_err(ioerr)
        };
        let start = entry + 8;
        if blocks == 0 {
            if start + size <= self.directory {
                return read(start, start + size);
            }
            // the last entry, the names of the others, counts its own 8 bytes
            if size >= 8 && entry + size == self.directory {
                return read(start, self.directory);
            }
            red!("{label}: raw entry exceeds KPK directory");
        }
        let first = start + 4 * blocks;
        if first > self.directory || size > blocks * self.block {
            red!("{label}: invalid KPK block table ({blocks} blocks for {size} bytes)");
        }
        let table = read(start, first)?;
        let stored: Vec<u64> = (0..blocks as usize)
            .map(|i| Self::u32(self.big, &table, 4 * i))
            .collect();
        if first + stored.iter().sum::<u64>() > self.directory {
            red!("{label}: KPK block payloads exceed directory");
        }
        let (mut out, mut at) = (Vec::new(), first);
        for n in stored {
            let want = self.block.min(size - out.len() as u64) as usize;
            let block = aplib_decompress(&read(at, at + n)?, want)
                .map_err(|e| Failure::Red(format!("{label}: {e}")))?;
            out.extend(block);
            at += n;
        }
        if out.len() as u64 != size {
            red!("{label}: decoded {} bytes, expected {size}", out.len());
        }
        Ok(out)
    }
}

/// `keen_pak_shaders(d, label)`: the shaders of every such archive in a file, or in `main`
pub fn keen_pak_shaders(cx: &Ctx<'_>, src: &dyn Source, label: &str) -> Res<Vec<Shader>> {
    let mut found = Vec::new();
    // what the entries unpack to in all: as many may name the same place
    let mut left = (crate::archive::GZIP_FLOOR as u64)
        .max((crate::archive::NEST as u64).saturating_mul(src.len()));
    for (magic, big) in MAGICS.into_iter().zip([false, true]) {
        let mut pos = 0;
        while let Some(base) = find_from(src, magic, pos).map_err(ioerr)? {
            pos = base + 4;
            let Some(a) = Archive::at(src, base, big)? else {
                continue;
            };
            for (i, &entry) in a.entries.iter().enumerate() {
                let label = format!("{label}#KPK@{base:#x}#{i}");
                let size = a.sizes(src, entry)?.0;
                if size > crate::inflate::MAX_DECODED as u64 || size > left {
                    red!(
                        "{label}: {}",
                        crate::inflate::cap_error(crate::inflate::MAX_DECODED)
                    );
                }
                left -= size;
                scan_blob(
                    cx,
                    &a.data(src, entry, &label)?,
                    &label,
                    &mut found,
                    0,
                    None,
                )?;
            }
            pos = base + a.directory + 4 + 8 * a.entries.len() as u64;
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every form of a match, one after another (tests/keen_pak.rs and tools/gen_eight.py read whole archives)
    #[test]
    fn an_aplib_stream_is_read_and_bounded() {
        // the bits, and the byte the decoder takes once it has read them
        let forms: [(&str, Option<u8>); 9] = [
            ("0", Some(b'B')),
            ("0", Some(b'C')),
            ("1010", Some(3)), // a match (gamma 3: an offset below 256): 3 back,
            ("00", None),      // 2 + 2 bytes
            ("0", Some(b'D')),
            ("10000100", None),       // the last offset again (gamma 2), 4 bytes
            ("110", Some(1 << 1)),    // 2 bytes, 1 back
            ("11100101110000", None), // the byte 2 back, then a zero
            ("110", Some(0)),         // the end
        ];
        let want = b"ABCABCADCADCCCC\0";
        let (mut z, mut n, mut tag) = (vec![b'A'], 0, 0);
        for (bits, byte) in forms {
            for bit in bits.bytes() {
                if n % 8 == 0 {
                    tag = z.len();
                    z.push(0);
                }
                z[tag] |= (bit - b'0') << (7 - n % 8);
                n += 1;
            }
            z.extend(byte);
        }
        assert_eq!(aplib_decompress(&z, 64).unwrap(), want);
        assert_eq!(aplib_decompress(&z, want.len()).unwrap(), want);
        for max in 0..want.len() {
            assert!(aplib_decompress(&z, max).is_err(), "{max}");
        }
        for n in 0..z.len() {
            assert!(aplib_decompress(&z[..n], 64).is_err(), "{n} bytes");
        }
        // any bytes have an answer, never longer than asked
        for seed in 0..4000usize {
            let mut junk = crate::bethesda::testkit::lcg(seed as u64, seed % 90);
            junk.iter_mut()
                .for_each(|b| *b = b.rotate_left(seed as u32 % 8));
            assert!(aplib_decompress(&junk, 300).unwrap_or_default().len() <= 300);
        }
    }
}
