//! Tactics Ogre: Reborn's (BL's) `Data/Shaders/Shader.dat`: `bl_shader_archive` of `shader_split.py` (nxnative 2b67b381).
//!
//! The file is one ZIP holding one ARC of GLSLC outputs, scrambled by a three-bit circular shift of the whole file and two repeating XOR tables of u32 words that live in main: a table of 15
//! words, then one of 17. The first ZIP word identifies word 8 of the first table in main; the recovered local header (version, method) and the member's CRC check the candidate. The ZIP is
//! read as Python's `zipfile` reads it ([`crate::jobs::zip_entries`] for its central directory); its errors are the `{label}: cannot decode BL shader archive: {e}` red line.

use crate::bytes::u32le;
use crate::error::{Failure, Res};
use crate::glslc::glslc_shaders;
use crate::red;
use crate::scan_types::Shader;
use crate::source::{MemSource, Source};

const ZIP: u32 = u32::from_le_bytes(*b"PK\x03\x04");

/// `(e, caught)`: the text of the exception reading the ZIP raised, and whether `bl_shader_archive` catches it (ValueError, RuntimeError, BadZipFile, zlib.error) or it propagates
type ZipErr = (String, bool);

/// `archive.read(member)` of the one member at offset 0, as `zipfile` reads it: the local header and its name, then the data (stored, or raw deflate up to the member's size), and its CRC-32
fn read_member(src: &dyn Source, e: &crate::jobs::ZipEntry) -> Result<Vec<u8>, ZipErr> {
    let caught = |m: String| (m, true);
    if e.method != 0 && e.method != 8 {
        return Err((
            "NotImplementedError: That compression method is not supported".into(),
            false,
        ));
    }
    if e.flags & 1 != 0 {
        return Err(caught(format!(
            "File '{}' is encrypted, password required for extraction",
            e.name
        )));
    }
    let io = |x: std::io::Error| (format!("OSError: {x}"), false);
    let h = src.read(e.header_offset, 30).map_err(io)?;
    if h.len() != 30 {
        return Err(caught("Truncated file header".into()));
    }
    if h[..4] != *b"PK\x03\x04" {
        return Err(caught("Bad magic number for file header".into()));
    }
    let (nl, xl) = (
        u16::from_le_bytes([h[26], h[27]]) as u64,
        u16::from_le_bytes([h[28], h[29]]) as u64,
    );
    let lname = src.read(e.header_offset + 30, nl as usize).map_err(io)?;
    let lname: String = if u16::from_le_bytes([h[6], h[7]]) & 0x800 != 0 {
        String::from_utf8_lossy(&lname).into_owned()
    } else {
        lname.iter().map(|&b| b as char).collect()
    };
    if lname != e.name {
        return Err(caught(format!(
            "File name in directory '{}' and header '{lname}' differ.",
            e.name
        )));
    }
    let raw = src
        .read(e.header_offset + 30 + nl + xl, e.csize as usize)
        .map_err(io)?;
    let size = e.size as usize;
    let data = if e.method == 0 {
        raw[..raw.len().min(size)].to_vec()
    } else {
        match crate::inflate::run(&raw, crate::inflate::Wrap::Raw, Some(size)) {
            Ok(z) if z.eof || z.out.len() >= size => z.out,
            Ok(_) => {
                return Err((
                    "EOFError: Compressed file ended before the end-of-stream marker was reached"
                        .into(),
                    false,
                ));
            }
            Err(_) => match crate::zlibx::decompress_raw(&raw, Some(size)) {
                Err(x) => return Err(caught(x)),
                Ok(z) => z.out,
            },
        }
    };
    if crc32fast::hash(&data) != e.crc {
        return Err(caught(format!("Bad CRC-32 for file '{}'", e.name)));
    }
    Ok(data)
}

/// `bl_shader_archive(data, image, label)`: the GLSLC outputs of the ARC in Shader.dat, unscrambled with the tables in main (`image`); empty when no table in main fits
pub fn bl_shader_archive(data: &[u8], image: &[u8], label: &str) -> Res<Vec<Shader>> {
    if data.len() < 30 {
        return Ok(vec![]);
    }
    let n = data.len();
    let shifted: Vec<u8> = (0..n)
        .map(|i| (data[i] << 3) | (data[(i + 1) % n] >> 5))
        .collect();
    let marker = (u32le(&shifted, 0)? ^ ZIP).to_le_bytes();
    // re.finditer(re.escape(marker), image): non-overlapping
    let mut from = 0;
    while let Some(k) = memchr::memmem::find(&image[from..], &marker) {
        let m = from + k;
        from = m + 4;
        let Some(start) = m.checked_sub(8 * 4) else {
            continue;
        };
        if start % 4 != 0 || start + 32 * 4 > image.len() {
            continue;
        }
        let masks: Vec<u32> = (0..32)
            .map(|i| {
                u32::from_le_bytes(image[start + 4 * i..start + 4 * i + 4].try_into().unwrap())
            })
            .collect();
        let w = |i: usize| {
            u32::from_le_bytes(shifted[4 * i..4 * i + 4].try_into().unwrap()) ^ masks[i + 8]
        };
        let (version_flags, method_time, date_crc) = (w(1), w(2), w(3));
        if !(10..=63).contains(&(version_flags & 0xffff)) || !matches!(method_time & 0xffff, 0 | 8)
        {
            continue;
        }
        let second_start = ((date_crc >> 24) & 0x7f) as usize;
        let mut decoded = shifted.clone();
        for i in 0..n / 4 {
            let word = u32::from_le_bytes(shifted[4 * i..4 * i + 4].try_into().unwrap());
            let mut mask = masks[(8 + i) % 15];
            if i >= 4 {
                mask ^= masks[15 + (second_start + i - 4) % 17];
            }
            decoded[4 * i..4 * i + 4].copy_from_slice(&(word ^ mask).to_le_bytes());
        }
        let src = MemSource(&decoded);
        let read = || -> Result<(String, Vec<u8>), ZipErr> {
            let entries = crate::jobs::zip_entries(&src).map_err(|x| (x, true))?;
            if entries.len() != 1 || entries[0].header_offset != 0 {
                return Err((format!("{label}: expected one ZIP member"), false));
            }
            Ok((entries[0].name.clone(), read_member(&src, &entries[0])?))
        };
        let (name, raw) = match read() {
            Ok(x) => x,
            Err((x, true)) => red!("{label}: cannot decode BL shader archive: {x}"),
            Err((x, false)) => return Err(Failure::Red(x)),
        };
        if !raw.starts_with(b"ARC\0\0\x01") {
            red!("{label}#{name}: expected BL ARC version 0x100");
        }
        return glslc_shaders(&raw, &format!("{label}#{name}"), true, &[]);
    }
    Ok(vec![])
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

    // Shader.dat files scrambled with made-up tables, and the red lines bl_shader_archive (2b67b381) gives for them
    #[test]
    fn red_lines_match_python() {
        let img = unhex(
            "b979379e72f36e3c2b6da6dae4e6dd789d60151756da4cb50f548453c8cdbbf18147f38f3ac12a2ef33a62ccacb4996a652ed1081ea808a7d7214045909b77e34915af81028fe61fbb081ebe7482555c2dfc8cfae675c4989feffb36586933d511e36a73ca5ca21183d6d9af3c50114ef5c948ecae43808a67bdb7282037efc6",
        );
        let cases = [
            (
                "1a219e1165d82545df674c5991bc8a9d978a23d21028fbb231e90ed2151345d87b3bb5ebd4992322b71a5d848d1521b61f337b078f9d266f7c1f4a86e611893d499bd1d5fe36b55a62f7905a8235908a866a908ba62a809b84d2d9950b3687936b3bd0f585174fed23d6f9972d572bbf7f567997e00000",
                "/Data/Shaders/Shader.dat#s.arc: no GLSLC output",
            ),
            (
                "1a219e1165d82545de674c5991bc9d20ffeda087c8d822ae58d845e6ce64bcd4320afa9968afd6f28205f2b2866472b3a62cff73a5ec6d72ab0ad982590a4b81c709d98629064f8e5b06d986c91a4bbe5f11b0e7c95b570cfc2200896c62008dd6282d39d963c09af423c08b3462c08b3422e09b35ee019b343e03a9354b4bb7d289d7e5dfce0f4e7bc4d9f6cd654b9f793bb997e1c19e60c000",
                "/Data/Shaders/Shader.dat#s.arc: expected BL ARC version 0x100",
            ),
            (
                "1a219e1165d82545de674c5991bc8a9d978a27721028fbb231e90ed2151345d87b3bb5ed9f5f0feebb36d986cd152bbf7f133987ed1d266f7d1f4a86e23b908d8e7a90b5fe36b09a62f790fa8235908a866099eb866810f924d2d99505534bb90d484952c4928fed23d319970d51ebbf7f53b997ecd1c76f7ccf48b4e35ed8b369b80ce996bd467dacf426e2f49402e3321462a338b0b76c8000",
                "/Data/Shaders/Shader.dat: cannot decode BL shader archive: Bad CRC-32 for file 's.arc'",
            ),
        ];
        for (data, want) in cases {
            let e = bl_shader_archive(&unhex(data), &img, "/Data/Shaders/Shader.dat").unwrap_err();
            assert_eq!(e, Failure::Red(want.into()));
        }
        assert!(bl_shader_archive(&[0u8; 40], &img, "x").unwrap().is_empty());
    }
}
