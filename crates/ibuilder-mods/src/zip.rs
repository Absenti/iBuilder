//! A small, read-only .zip reader for the mods importer: the central directory, stored (0) and deflate (8) members, CRC-32 verified.
//!
//! What a mod archive is: a few hundred files written by Windows or macOS tools. Not supported, and said instead of guessed: ZIP64 (a member or an archive
//! over 4 GiB), encrypted members, other compression methods. A member's name is taken as it is stored (UTF-8 when its flag says so, else the ASCII range as
//! it is and `_` beyond: mod trees are ASCII); the caller refuses paths that leave the archive.

use flate2::read::DeflateDecoder;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

#[derive(Debug, Clone)]
pub struct Member {
    pub name: String,
    pub size: u64,
    csize: u64,
    method: u16,
    crc: u32,
    local: u64,
    encrypted: bool,
}

pub struct Zip {
    file: File,
    pub members: Vec<Member>,
}

fn u16le(b: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([b[i], b[i + 1]])
}
fn u32le(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
}
fn bad(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_string())
}

impl Zip {
    pub fn open(path: &Path) -> io::Result<Zip> {
        let mut file = File::open(path)?;
        let len = file.seek(SeekFrom::End(0))?;
        if len < 22 {
            return Err(bad("ce fichier n'est pas une archive zip"));
        }
        // the end-of-central-directory record: in the last 22 + 65535 bytes (the comment is at most 65535)
        let tail_len = len.min(65_557);
        file.seek(SeekFrom::Start(len - tail_len))?;
        let mut tail = vec![0u8; tail_len as usize];
        file.read_exact(&mut tail)?;
        let eocd = (0..=tail.len() - 22)
            .rev()
            .find(|&i| tail[i..i + 4] == [0x50, 0x4b, 0x05, 0x06])
            .ok_or_else(|| {
                bad("ce fichier n'est pas une archive zip (fin de répertoire introuvable)")
            })?;
        let count = u16le(&tail, eocd + 10) as usize;
        let cd_size = u32le(&tail, eocd + 12) as u64;
        let cd_off = u32le(&tail, eocd + 16) as u64;
        if count == 0xFFFF || cd_size == 0xFFFF_FFFF || cd_off == 0xFFFF_FFFF {
            return Err(bad(
                "archive zip64 (plus de 4 Gio ou 65 535 fichiers) : non prise en charge, utilise un dossier",
            ));
        }
        if cd_off.checked_add(cd_size).is_none_or(|e| e > len) || cd_size > 64 << 20 {
            return Err(bad("répertoire de l'archive zip illisible"));
        }
        file.seek(SeekFrom::Start(cd_off))?;
        let mut cd = vec![0u8; cd_size as usize];
        file.read_exact(&mut cd)?;
        let mut members = Vec::with_capacity(count);
        let mut p = 0usize;
        for _ in 0..count {
            if p + 46 > cd.len() || cd[p..p + 4] != [0x50, 0x4b, 0x01, 0x02] {
                return Err(bad("répertoire de l'archive zip abîmé"));
            }
            let flags = u16le(&cd, p + 8);
            let method = u16le(&cd, p + 10);
            let crc = u32le(&cd, p + 16);
            let csize = u32le(&cd, p + 20) as u64;
            let size = u32le(&cd, p + 24) as u64;
            let (nl, el, cl) = (
                u16le(&cd, p + 28) as usize,
                u16le(&cd, p + 30) as usize,
                u16le(&cd, p + 32) as usize,
            );
            let local = u32le(&cd, p + 42) as u64;
            if p + 46 + nl + el + cl > cd.len() {
                return Err(bad("répertoire de l'archive zip abîmé"));
            }
            if csize == 0xFFFF_FFFF || size == 0xFFFF_FFFF || local == 0xFFFF_FFFF {
                return Err(bad(
                    "archive zip64 : non prise en charge, utilise un dossier",
                ));
            }
            let raw = &cd[p + 46..p + 46 + nl];
            let name = if flags & 0x800 != 0 {
                String::from_utf8_lossy(raw).into_owned()
            } else {
                raw.iter()
                    .map(|&b| if b < 0x80 { b as char } else { '_' })
                    .collect()
            };
            members.push(Member {
                name,
                size,
                csize,
                method,
                crc,
                local,
                encrypted: flags & 1 != 0,
            });
            p += 46 + nl + el + cl;
        }
        Ok(Zip { file, members })
    }

    /// Writes member `i` to `out`, checking its size and CRC-32. Returns the byte count.
    pub fn extract(&mut self, i: usize, out: &mut dyn Write) -> io::Result<u64> {
        let m = self.members[i].clone();
        if m.encrypted {
            return Err(bad(&format!("{} est chiffré dans l'archive", m.name)));
        }
        if m.method != 0 && m.method != 8 {
            return Err(bad(&format!(
                "{} : méthode de compression {} non prise en charge",
                m.name, m.method
            )));
        }
        self.file.seek(SeekFrom::Start(m.local))?;
        let mut h = [0u8; 30];
        self.file.read_exact(&mut h)?;
        if h[..4] != [0x50, 0x4b, 0x03, 0x04] {
            return Err(bad(&format!("{} : en-tête local abîmé", m.name)));
        }
        let skip = u16le(&h, 26) as i64 + u16le(&h, 28) as i64;
        self.file.seek(SeekFrom::Current(skip))?;
        let src = (&mut self.file).take(m.csize);
        let mut crc = crc32fast::Hasher::new();
        let mut written = 0u64;
        let mut buf = vec![0u8; 256 * 1024];
        let mut rd: Box<dyn Read + '_> = if m.method == 0 {
            Box::new(src)
        } else {
            Box::new(DeflateDecoder::new(src))
        };
        loop {
            let n = rd.read(&mut buf)?;
            if n == 0 {
                break;
            }
            written += n as u64;
            if written > m.size {
                return Err(bad(&format!(
                    "{} : plus grand que son entrée dans l'archive",
                    m.name
                )));
            }
            crc.update(&buf[..n]);
            out.write_all(&buf[..n])?;
        }
        if written != m.size || crc.finalize() != m.crc {
            return Err(bad(&format!(
                "{} : contenu abîmé (taille ou CRC-32)",
                m.name
            )));
        }
        Ok(written)
    }

    pub fn read(&mut self, i: usize) -> io::Result<Vec<u8>> {
        let mut v = Vec::with_capacity(self.members[i].size.min(64 << 20) as usize);
        self.extract(i, &mut v)?;
        Ok(v)
    }
}
