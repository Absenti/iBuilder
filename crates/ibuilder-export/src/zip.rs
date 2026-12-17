//! A streaming ZIP writer with ZIP64, for an IPA that holds a game: entries over 4 GiB, more than 4 GiB of archive, more
//! than 65 535 entries.
//!
//! Every entry is written with its CRC and sizes in the local header (no data descriptor: libarchive, `unzip` and the
//! installers read both, but a *stored* entry with a descriptor is the one combination some streaming readers cannot
//! parse). A file is therefore read twice when it is stored (once to hash, once to copy); the small ones are deflated
//! in memory.
use std::io::{self, Read, Seek, SeekFrom, Write};

const LOCAL_SIG: u32 = 0x0403_4b50;
const CENTRAL_SIG: u32 = 0x0201_4b50;
const EOCD_SIG: u32 = 0x0605_4b50;
const EOCD64_SIG: u32 = 0x0606_4b50;
const LOC64_SIG: u32 = 0x0706_4b50;
const U32_MAX: u64 = 0xFFFF_FFFF;

/// Above this a file is stored, not deflated (compressing tens of GB of game data on a phone gains little and costs minutes).
pub const DEFLATE_LIMIT: u64 = 16 << 20;

/// Where an entry's bytes come from.
pub enum Content<'a> {
    Bytes(&'a [u8]),
    /// A reader of exactly `len` bytes that can be rewound (read once to hash, once to copy).
    File {
        reader: &'a mut (dyn ReadSeek + 'a),
        len: u64,
    },
    Dir,
}

pub trait ReadSeek: Read + Seek {}
impl<T: Read + Seek> ReadSeek for T {}

struct Central {
    name: Vec<u8>,
    method: u16,
    crc: u32,
    csize: u64,
    usize_: u64,
    offset: u64,
    dos_time: u16,
    dos_date: u16,
    external: u32,
    zip64_local: bool,
}

pub struct ZipWriter<'c, W: Write> {
    w: W,
    pos: u64,
    entries: Vec<Central>,
    buf: Vec<u8>,
    /// from which size or offset the ZIP64 records are written (the format's 4 GiB; lowered by the tests, which cannot write 4 GiB)
    limit: u64,
    /// asked before every MiB of a file's content: a game's `RomFS.img` is gigabytes, and the export's « Annuler » must not wait for its end
    cancelled: Option<&'c dyn Fn() -> bool>,
}

/// MS-DOS date and time of a Unix time (local time is not known on a phone; the stamp is UTC, which unzip shows as is).
pub fn dos_datetime(unix: i64) -> (u16, u16) {
    let unix = unix.max(315_532_800); // 1980-01-01
    let (days, rem) = (unix.div_euclid(86400), unix.rem_euclid(86400));
    let (y, m, d) = crate::plist::civil_from_days(days);
    let (y, m, d) = ((y.clamp(1980, 2107) - 1980) as u16, m as u16, d as u16);
    let date = y << 9 | m << 5 | d;
    let time =
        ((rem / 3600) as u16) << 11 | ((rem % 3600 / 60) as u16) << 5 | (rem % 60 / 2) as u16;
    (time, date)
}

impl<'c, W: Write> ZipWriter<'c, W> {
    pub fn new(w: W) -> Self {
        ZipWriter {
            w,
            pos: 0,
            entries: Vec::new(),
            buf: vec![0u8; 1 << 20],
            limit: U32_MAX,
            cancelled: None,
        }
    }

    /// Stops an entry's copy (and its hash pass) with an `ErrorKind::Interrupted` error once `cancelled()` is true, looked at every MiB. The archive
    /// is then unfinished: the caller removes it.
    pub fn with_cancel(mut self, cancelled: &'c dyn Fn() -> bool) -> Self {
        self.cancelled = Some(cancelled);
        self
    }

    fn check_cancel(&self) -> io::Result<()> {
        match self.cancelled {
            Some(c) if c() => Err(crate::seal::cancelled_error()),
            _ => Ok(()),
        }
    }

    /// Writes the ZIP64 records from `limit` bytes on instead of 4 GiB: how the tests exercise them without a 4 GiB file.
    /// Never below 1: the sentinel `0xFFFFFFFF` of the plain fields stays the format's.
    #[doc(hidden)]
    pub fn with_zip64_limit(mut self, limit: u64) -> Self {
        self.limit = limit.clamp(1, U32_MAX);
        self
    }

    fn put(&mut self, b: &[u8]) -> io::Result<()> {
        self.w.write_all(b)?;
        self.pos += b.len() as u64;
        Ok(())
    }

    pub fn entry_count(&self) -> usize {
        self.entries.len()
    }

    /// Adds one entry. `unix_mode` is the full `st_mode` (file type bits included: 0o100755, 0o120777 for a symlink, 0o040755);
    /// `progress` is told how many content bytes were read from a `File`.
    pub fn add(
        &mut self,
        name: &str,
        unix_mode: u32,
        mtime: i64,
        content: Content<'_>,
        progress: &mut dyn FnMut(u64),
    ) -> io::Result<()> {
        if name.len() > u16::MAX as usize {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("entry name too long: {name}"),
            ));
        }
        let (dos_time, dos_date) = dos_datetime(mtime);
        let offset = self.pos;
        let external = unix_mode << 16;
        match content {
            Content::Dir => {
                let mut n = name.trim_end_matches('/').to_string();
                n.push('/');
                if n.len() > u16::MAX as usize {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("directory entry name too long: {name}"),
                    ));
                }
                self.local(n.as_bytes(), 0, 0, 0, 0, dos_time, dos_date, false)?;
                self.entries.push(Central {
                    name: n.into_bytes(),
                    method: 0,
                    crc: 0,
                    csize: 0,
                    usize_: 0,
                    offset,
                    dos_time,
                    dos_date,
                    external: external | 0x10,
                    zip64_local: false,
                });
            }
            Content::Bytes(b) => {
                let crc = crc32fast::hash(b);
                let (method, data): (u16, std::borrow::Cow<'_, [u8]>) = if b.len() as u64
                    <= DEFLATE_LIMIT
                    && b.len() > 64
                {
                    let mut enc =
                        flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::fast());
                    enc.write_all(b)?;
                    let z = enc.finish()?;
                    if z.len() < b.len() {
                        (8, z.into())
                    } else {
                        (0, b.into())
                    }
                } else {
                    (0, b.into())
                };
                let z64 = data.len() as u64 >= self.limit || b.len() as u64 >= self.limit;
                self.local(
                    name.as_bytes(),
                    method,
                    crc,
                    data.len() as u64,
                    b.len() as u64,
                    dos_time,
                    dos_date,
                    z64,
                )?;
                self.put(&data)?;
                self.entries.push(Central {
                    name: name.as_bytes().to_vec(),
                    method,
                    crc,
                    csize: data.len() as u64,
                    usize_: b.len() as u64,
                    offset,
                    dos_time,
                    dos_date,
                    external,
                    zip64_local: z64,
                });
            }
            Content::File { reader, len } => {
                if len <= DEFLATE_LIMIT {
                    let mut data = Vec::with_capacity(len as usize);
                    reader.take(len).read_to_end(&mut data)?;
                    if data.len() as u64 != len {
                        return Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            format!("{name}: shorter than its size"),
                        ));
                    }
                    progress(len);
                    return self.add(name, unix_mode, mtime, Content::Bytes(&data), &mut |_| {});
                }
                // Stored: hash pass, then copy pass.
                let mut hasher = crc32fast::Hasher::new();
                let mut left = len;
                while left > 0 {
                    self.check_cancel()?;
                    let want = left.min(self.buf.len() as u64) as usize;
                    let n = reader.read(&mut self.buf[..want])?;
                    if n == 0 {
                        return Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            format!("{name}: shorter than its size"),
                        ));
                    }
                    hasher.update(&self.buf[..n]);
                    left -= n as u64;
                }
                let crc = hasher.finalize();
                reader.seek(SeekFrom::Start(0))?;
                let z64 = len >= self.limit;
                self.local(name.as_bytes(), 0, crc, len, len, dos_time, dos_date, z64)?;
                let mut left = len;
                while left > 0 {
                    self.check_cancel()?;
                    let want = left.min(self.buf.len() as u64) as usize;
                    let n = reader.read(&mut self.buf[..want])?;
                    if n == 0 {
                        return Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            format!("{name}: changed while it was read"),
                        ));
                    }
                    self.w.write_all(&self.buf[..n])?;
                    self.pos += n as u64;
                    left -= n as u64;
                    progress(n as u64);
                }
                self.entries.push(Central {
                    name: name.as_bytes().to_vec(),
                    method: 0,
                    crc,
                    csize: len,
                    usize_: len,
                    offset,
                    dos_time,
                    dos_date,
                    external,
                    zip64_local: z64,
                });
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn local(
        &mut self,
        name: &[u8],
        method: u16,
        crc: u32,
        csize: u64,
        usize_: u64,
        dos_time: u16,
        dos_date: u16,
        z64: bool,
    ) -> io::Result<()> {
        let mut h = Vec::with_capacity(30 + name.len() + 20);
        h.extend_from_slice(&LOCAL_SIG.to_le_bytes());
        h.extend_from_slice(&(if z64 { 45u16 } else { 20u16 }).to_le_bytes()); // version needed
        h.extend_from_slice(&0x0800u16.to_le_bytes()); // bit 11: UTF-8 names
        h.extend_from_slice(&method.to_le_bytes());
        h.extend_from_slice(&dos_time.to_le_bytes());
        h.extend_from_slice(&dos_date.to_le_bytes());
        h.extend_from_slice(&crc.to_le_bytes());
        if z64 {
            h.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
            h.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        } else {
            h.extend_from_slice(&(csize as u32).to_le_bytes());
            h.extend_from_slice(&(usize_ as u32).to_le_bytes());
        }
        h.extend_from_slice(&(name.len() as u16).to_le_bytes());
        h.extend_from_slice(&(if z64 { 20u16 } else { 0 }).to_le_bytes()); // extra length
        h.extend_from_slice(name);
        if z64 {
            h.extend_from_slice(&1u16.to_le_bytes()); // zip64 extended information
            h.extend_from_slice(&16u16.to_le_bytes());
            h.extend_from_slice(&usize_.to_le_bytes());
            h.extend_from_slice(&csize.to_le_bytes());
        }
        self.put(&h)
    }

    /// Writes the central directory and the end records; returns the inner writer.
    pub fn finish(mut self) -> io::Result<W> {
        let cd_start = self.pos;
        let entries = std::mem::take(&mut self.entries);
        for e in &entries {
            let big_off = e.offset >= self.limit;
            let big_sizes = e.zip64_local;
            let mut extra = Vec::new();
            if big_sizes || big_off {
                let mut x = Vec::new();
                if big_sizes {
                    x.extend_from_slice(&e.usize_.to_le_bytes());
                    x.extend_from_slice(&e.csize.to_le_bytes());
                }
                if big_off {
                    x.extend_from_slice(&e.offset.to_le_bytes());
                }
                extra.extend_from_slice(&1u16.to_le_bytes());
                extra.extend_from_slice(&(x.len() as u16).to_le_bytes());
                extra.extend_from_slice(&x);
            }
            let mut h = Vec::with_capacity(46 + e.name.len() + extra.len());
            h.extend_from_slice(&CENTRAL_SIG.to_le_bytes());
            h.extend_from_slice(&(0x031Eu16).to_le_bytes()); // made by: Unix, spec 3.0
            h.extend_from_slice(&(if big_sizes || big_off { 45u16 } else { 20u16 }).to_le_bytes());
            h.extend_from_slice(&0x0800u16.to_le_bytes());
            h.extend_from_slice(&e.method.to_le_bytes());
            h.extend_from_slice(&e.dos_time.to_le_bytes());
            h.extend_from_slice(&e.dos_date.to_le_bytes());
            h.extend_from_slice(&e.crc.to_le_bytes());
            let c32 = if big_sizes {
                0xFFFF_FFFFu32
            } else {
                e.csize as u32
            };
            let u32_ = if big_sizes {
                0xFFFF_FFFFu32
            } else {
                e.usize_ as u32
            };
            h.extend_from_slice(&c32.to_le_bytes());
            h.extend_from_slice(&u32_.to_le_bytes());
            h.extend_from_slice(&(e.name.len() as u16).to_le_bytes());
            h.extend_from_slice(&(extra.len() as u16).to_le_bytes());
            h.extend_from_slice(&0u16.to_le_bytes()); // comment
            h.extend_from_slice(&0u16.to_le_bytes()); // disk
            h.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
            h.extend_from_slice(&e.external.to_le_bytes());
            h.extend_from_slice(
                &(if big_off {
                    0xFFFF_FFFFu32
                } else {
                    e.offset as u32
                })
                .to_le_bytes(),
            );
            h.extend_from_slice(&e.name);
            h.extend_from_slice(&extra);
            self.put(&h)?;
        }
        let cd_size = self.pos - cd_start;
        let n = entries.len() as u64;
        if n >= 0xFFFF || cd_start >= self.limit || cd_size >= self.limit {
            let eocd64 = self.pos;
            let mut r = Vec::new();
            r.extend_from_slice(&EOCD64_SIG.to_le_bytes());
            r.extend_from_slice(&44u64.to_le_bytes());
            r.extend_from_slice(&0x031Eu16.to_le_bytes());
            r.extend_from_slice(&45u16.to_le_bytes());
            r.extend_from_slice(&0u32.to_le_bytes());
            r.extend_from_slice(&0u32.to_le_bytes());
            r.extend_from_slice(&n.to_le_bytes());
            r.extend_from_slice(&n.to_le_bytes());
            r.extend_from_slice(&cd_size.to_le_bytes());
            r.extend_from_slice(&cd_start.to_le_bytes());
            r.extend_from_slice(&LOC64_SIG.to_le_bytes());
            r.extend_from_slice(&0u32.to_le_bytes());
            r.extend_from_slice(&eocd64.to_le_bytes());
            r.extend_from_slice(&1u32.to_le_bytes());
            self.put(&r)?;
        }
        let mut r = Vec::new();
        r.extend_from_slice(&EOCD_SIG.to_le_bytes());
        r.extend_from_slice(&0u16.to_le_bytes());
        r.extend_from_slice(&0u16.to_le_bytes());
        let n16 = if n >= 0xFFFF { 0xFFFFu16 } else { n as u16 };
        r.extend_from_slice(&n16.to_le_bytes());
        r.extend_from_slice(&n16.to_le_bytes());
        r.extend_from_slice(
            &(if cd_size >= self.limit {
                0xFFFF_FFFFu32
            } else {
                cd_size as u32
            })
            .to_le_bytes(),
        );
        r.extend_from_slice(
            &(if cd_start >= self.limit {
                0xFFFF_FFFFu32
            } else {
                cd_start as u32
            })
            .to_le_bytes(),
        );
        r.extend_from_slice(&0u16.to_le_bytes());
        self.put(&r)?;
        self.w.flush()?;
        Ok(self.w)
    }
}

impl<'c, W: Write + Seek> ZipWriter<'c, W> {
    /// Single-pass variant of [`ZipWriter::add`]: for large stored files (`len > DEFLATE_LIMIT`),
    /// writes the local header with `crc = 0`, streams the payload once while hashing, then seeks
    /// back 4 bytes to patch the CRC32 in the local header (no data descriptor).
    pub fn add_seekable(
        &mut self,
        name: &str,
        unix_mode: u32,
        mtime: i64,
        content: Content<'_>,
        progress: &mut dyn FnMut(u64),
    ) -> io::Result<()> {
        if name.len() > u16::MAX as usize {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("entry name too long: {name}"),
            ));
        }
        match content {
            Content::File { reader, len } if len > DEFLATE_LIMIT => {
                let (dos_time, dos_date) = dos_datetime(mtime);
                let offset = self.pos;
                let external = unix_mode << 16;
                let z64 = len >= self.limit;
                self.local(name.as_bytes(), 0, 0, len, len, dos_time, dos_date, z64)?;
                let mut hasher = crc32fast::Hasher::new();
                let mut left = len;
                while left > 0 {
                    self.check_cancel()?;
                    let want = left.min(self.buf.len() as u64) as usize;
                    let n = reader.read(&mut self.buf[..want])?;
                    if n == 0 {
                        return Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            format!("{name}: shorter than its size"),
                        ));
                    }
                    hasher.update(&self.buf[..n]);
                    self.w.write_all(&self.buf[..n])?;
                    self.pos += n as u64;
                    left -= n as u64;
                    progress(n as u64);
                }
                let crc = hasher.finalize();
                self.w.flush()?;
                // CRC32 sits at offset + 14 in the local file header.
                self.w.seek(SeekFrom::Start(offset + 14))?;
                self.w.write_all(&crc.to_le_bytes())?;
                self.w.seek(SeekFrom::Start(self.pos))?;
                self.entries.push(Central {
                    name: name.as_bytes().to_vec(),
                    method: 0,
                    crc,
                    csize: len,
                    usize_: len,
                    offset,
                    dos_time,
                    dos_date,
                    external,
                    zip64_local: z64,
                });
                Ok(())
            }
            other => self.add(name, unix_mode, mtime, other, progress),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn dos_time_known_value() {
        // 2026-11-29 10:20:30 UTC = 1795947630
        let (t, d) = dos_datetime(1_795_947_630);
        assert_eq!(d >> 9, 2026 - 1980);
        assert_eq!((d >> 5) & 0xF, 11);
        assert_eq!(d & 0x1F, 29);
        assert_eq!(t >> 11, 10);
        assert_eq!((t >> 5) & 0x3F, 20);
        assert_eq!((t & 0x1F) * 2, 30);
    }

    #[test]
    fn small_archive_has_the_records() {
        let mut z = ZipWriter::new(Vec::new());
        z.add("Payload/", 0o040755, 0, Content::Dir, &mut |_| {})
            .unwrap();
        z.add(
            "Payload/a.txt",
            0o100644,
            0,
            Content::Bytes(&[b'x'; 500]),
            &mut |_| {},
        )
        .unwrap();
        let mut c = Cursor::new(vec![7u8; 100]);
        z.add(
            "Payload/b.bin",
            0o100755,
            0,
            Content::File {
                reader: &mut c,
                len: 100,
            },
            &mut |_| {},
        )
        .unwrap();
        let out = z.finish().unwrap();
        assert_eq!(&out[..4], b"PK\x03\x04");
        assert_eq!(&out[out.len() - 22..out.len() - 18], b"PK\x05\x06");
        // 3 entries in the end record
        assert_eq!(
            u16::from_le_bytes([out[out.len() - 12], out[out.len() - 11]]),
            3
        );
    }

    /// « Annuler » stops the copy of a large file within a MiB or two, through both writers (`add`: hash pass, then copy; `add_seekable`: one pass).
    #[test]
    fn a_cancel_stops_a_large_entry_in_the_middle() {
        let size = DEFLATE_LIMIT as usize + (8 << 20);
        let big = vec![0x5Au8; size];
        for seekable in [false, true] {
            let read = std::cell::Cell::new(0u64);
            let cancelled = || read.get() >= 1 << 20;
            let mut z = ZipWriter::new(Cursor::new(Vec::new())).with_cancel(&cancelled);
            let mut r = Cursor::new(big.clone());
            let content = Content::File {
                reader: &mut r,
                len: size as u64,
            };
            let mut progress = |n: u64| read.set(read.get() + n);
            let e = if seekable {
                z.add_seekable("Payload/big.img", 0o100644, 0, content, &mut progress)
            } else {
                z.add("Payload/big.img", 0o100644, 0, content, &mut progress)
            }
            .unwrap_err();
            assert_eq!(
                e.kind(),
                io::ErrorKind::Interrupted,
                "seekable {seekable}: {e}"
            );
            assert!(
                read.get() < 4 << 20,
                "seekable {seekable}: {} bytes copied after the cancel",
                read.get()
            );
            assert_eq!(z.entry_count(), 0, "a cancelled entry is not listed");
        }
    }

    #[test]
    fn add_seekable_is_byte_identical_to_add_plain_and_zip64() {
        let big = vec![0x5Au8; (DEFLATE_LIMIT as usize) + 4096];
        for limit in [u64::MAX, 1024] {
            let mut z1 = ZipWriter::new(Cursor::new(Vec::new())).with_zip64_limit(limit);
            let mut r1 = Cursor::new(big.clone());
            z1.add(
                "Payload/big.img",
                0o100644,
                1_795_947_630,
                Content::File {
                    reader: &mut r1,
                    len: big.len() as u64,
                },
                &mut |_| {},
            )
            .unwrap();
            let out1 = z1.finish().unwrap().into_inner();

            let mut z2 = ZipWriter::new(Cursor::new(Vec::new())).with_zip64_limit(limit);
            let mut r2 = Cursor::new(big.clone());
            z2.add_seekable(
                "Payload/big.img",
                0o100644,
                1_795_947_630,
                Content::File {
                    reader: &mut r2,
                    len: big.len() as u64,
                },
                &mut |_| {},
            )
            .unwrap();
            let out2 = z2.finish().unwrap().into_inner();
            assert_eq!(out1, out2);
        }
    }

    #[test]
    fn dir_name_at_u16_max_without_trailing_slash_is_rejected() {
        let mut z = ZipWriter::new(Cursor::new(Vec::new()));
        let long_name = "a".repeat(u16::MAX as usize);
        let err = z
            .add(&long_name, 0o040755, 0, Content::Dir, &mut |_| {})
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }
}
