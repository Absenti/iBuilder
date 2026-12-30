//! The file a shader pack travels in: `<id>.shaders.tar`, a tar of `<id>/...` ([`write_pack`]), and how its members are read back ([`entry_size`],
//! [`copy_entry`]).
//!
//! zstd at its fastest level brings a library image to about a tenth of its size, so a pack written `compress` holds its big files as zstd frames, each in a
//! member of its own type ([`PACKED_ENTRY`], a letter POSIX leaves to vendors) under the file's plain name. The small tables stay plain, so a pack is judged
//! without unpacking it; an app older than this format refuses the member's type.

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

/// The tar entry type of a file stored as one zstd frame (its header gives the size of the frame, the frame the size of the file).
pub const PACKED_ENTRY: u8 = b'Z';
/// Files smaller than this stay plain.
const PACK_FROM: u64 = 64 << 10;
const BUF: usize = 1 << 20;
/// A library repeats itself over long distances (the variants of a shader): a 128 MiB window halves the result of the default one. It is the largest a decoder takes unasked.
const WINDOW_LOG: u32 = 27;

/// How [`write_pack`] works and what it tells.
pub struct WriteOpts<'a> {
    pub compress: bool,
    pub cancelled: &'a dyn Fn() -> bool,
    /// (bytes of the pack read so far, bytes in all)
    pub progress: &'a dyn Fn(u64, u64),
}

/// The archives being written: a second export of the same one is refused, not mixed with the first (both would write `<out>.part`, and the first to finish would name the other's half).
static WRITING: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

struct Writing(PathBuf);

impl Writing {
    fn claim(out: &Path) -> io::Result<Writing> {
        let mut w = WRITING.lock().unwrap_or_else(|p| p.into_inner());
        if !w.insert(out.to_path_buf()) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "ce pack est déjà en cours d'écriture",
            ));
        }
        Ok(Writing(out.to_path_buf()))
    }
}

impl Drop for Writing {
    fn drop(&mut self) {
        WRITING
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&self.0);
    }
}

fn stopped() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "export annulé")
}

struct Item {
    path: PathBuf,
    name: PathBuf,
    len: u64,
    disk_len: u64,
    mtime: Option<SystemTime>,
}

/// A file of the pack as it travels, and its size: a library whose text is compressed (`ibuilder_libpack`) goes as the plain one it stands for, which every app reads and which zstd, over
/// a long window, makes smaller than the LZ4 records
fn travelling(path: &Path) -> io::Result<(Box<dyn Read>, u64)> {
    if path.extension().is_some_and(|e| e == "img")
        && let Some(x) = ibuilder_libpack::expanded(File::open(path)?)?
    {
        let len = x.size();
        return Ok((Box::new(x), len));
    }
    let f = File::open(path)?;
    let len = f.metadata()?.len();
    Ok((Box::new(f), len))
}

/// The pack's own files, in name order. Hidden files are left out, and a symbolic link is never followed: the archive holds the pack's files, not what a link points at.
fn items(base: &Path, cur: &Path, tid: &str, out: &mut Vec<Item>) -> io::Result<()> {
    let mut entries: Vec<_> = fs::read_dir(cur)?.collect::<io::Result<_>>()?;
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        if e.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        let path = e.path();
        let ft = e.file_type()?;
        if ft.is_dir() {
            items(base, &path, tid, out)?;
        } else if ft.is_file() {
            let rel = path.strip_prefix(base).map_err(io::Error::other)?;
            let meta = fs::metadata(&path)?;
            out.push(Item {
                name: Path::new(tid).join(rel),
                len: travelling(&path)?.1,
                disk_len: meta.len(),
                mtime: meta.modified().ok(),
                path,
            });
        }
    }
    Ok(())
}

/// Exactly `left` bytes of a file, counted, stopping when asked to.
struct Watched<'a> {
    file: Box<dyn Read>,
    left: u64,
    done: &'a mut u64,
    total: u64,
    opts: &'a WriteOpts<'a>,
}

impl Read for Watched<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.left == 0 {
            let mut extra = [0u8; 1];
            let n = loop {
                match self.file.read(&mut extra) {
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    r => break r?,
                }
            };
            if n > 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "le pack a changé pendant sa copie",
                ));
            }
            return Ok(0);
        }
        if (self.opts.cancelled)() {
            // not `Interrupted`: `io::copy` would only try again (`write_pack` gives the caller that kind)
            return Err(io::Error::other("export annulé"));
        }
        let want = (buf.len() as u64).min(self.left) as usize;
        let n = self.file.read(&mut buf[..want])?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "le pack a changé pendant sa copie",
            ));
        }
        self.left -= n as u64;
        *self.done += n as u64;
        (self.opts.progress)(*self.done, self.total);
        Ok(n)
    }
}

/// `io::copy` with a buffer that suits files of several GB.
fn copy_big(r: &mut dyn Read, w: &mut dyn Write) -> io::Result<u64> {
    let mut buf = vec![0u8; BUF];
    let mut n = 0u64;
    loop {
        let k = match r.read(&mut buf) {
            Ok(0) => return Ok(n),
            Ok(k) => k,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        w.write_all(&buf[..k])?;
        n += k as u64;
    }
}

fn header(meta: &fs::Metadata) -> tar::Header {
    let mut h = tar::Header::new_gnu();
    h.set_metadata(meta);
    h
}

/// One file as a [`PACKED_ENTRY`]: the size of its frame is only known once written, so the header is written twice.
fn append_packed(
    w: &mut BufWriter<File>,
    h: &mut tar::Header,
    src: &mut Watched<'_>,
) -> io::Result<()> {
    let at = w.stream_position()?;
    w.write_all(h.as_bytes())?;
    let len = src.left;
    let mut z = zstd::stream::write::Encoder::new(&mut *w, 1)?;
    z.set_pledged_src_size(Some(len))?;
    z.include_contentsize(true)?;
    z.include_checksum(true)?;
    z.long_distance_matching(true)?;
    z.window_log(WINDOW_LOG)?;
    copy_big(src, &mut z)?;
    z.finish()?;
    let end = w.stream_position()?;
    let size = end - at - 512;
    let pad = (512 - size % 512) % 512;
    w.write_all(&[0u8; 512][..pad as usize])?;
    h.set_size(size);
    h.set_cksum();
    w.seek(SeekFrom::Start(at))?;
    w.write_all(h.as_bytes())?;
    w.seek(SeekFrom::Start(end + pad))?;
    Ok(())
}

/// Writes the files of `src_dir` to `out_tar` as `<tid>/...`: into `<out_tar>.part`, renamed once whole, removed when it fails or is cancelled (`ErrorKind::Interrupted`).
pub fn write_pack(
    src_dir: &Path,
    tid: &str,
    out_tar: &Path,
    opts: &WriteOpts<'_>,
) -> io::Result<()> {
    let _writing = Writing::claim(out_tar)?;
    if let Some(parent) = out_tar.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut part_name = out_tar.as_os_str().to_owned();
    part_name.push(".part");
    let part = PathBuf::from(part_name);
    let _ = fs::remove_file(&part);
    let res = (|| -> io::Result<()> {
        let mut files = Vec::new();
        items(src_dir, src_dir, tid, &mut files)?;
        let total: u64 = files.iter().map(|f| f.len).sum();
        let mut done = 0u64;
        (opts.progress)(0, total);
        let mut ar = tar::Builder::new(BufWriter::with_capacity(BUF, File::create(&part)?));
        for f in &files {
            if (opts.cancelled)() {
                return Err(stopped());
            }
            let meta = fs::metadata(&f.path)?;
            if meta.len() != f.disk_len || meta.modified().ok() != f.mtime {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "le pack a changé pendant sa copie",
                ));
            }
            let mut h = header(&meta);
            let (file, _) = travelling(&f.path)?;
            h.set_size(f.len);
            let mut src = Watched {
                file,
                left: f.len,
                done: &mut done,
                total,
                opts,
            };
            // a name too long for one header goes plain (the archive's writer gives it a header of its own)
            if opts.compress && f.len >= PACK_FROM && h.set_path(&f.name).is_ok() {
                h.set_entry_type(tar::EntryType::new(PACKED_ENTRY));
                h.set_cksum();
                append_packed(ar.get_mut(), &mut h, &mut src)?;
            } else {
                ar.append_data(&mut h, &f.name, io::BufReader::with_capacity(BUF, src))?;
            }
        }
        let bw = ar.into_inner()?;
        bw.into_inner().map_err(|e| e.into_error())?.sync_all()?;
        if (opts.cancelled)() {
            return Err(stopped());
        }
        for f in &files {
            let meta = fs::metadata(&f.path)?;
            if meta.len() != f.disk_len || meta.modified().ok() != f.mtime {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "le pack a changé pendant sa copie",
                ));
            }
        }
        fs::rename(&part, out_tar)
    })();
    if res.is_err() {
        let _ = fs::remove_file(&part);
        if (opts.cancelled)() {
            return Err(stopped());
        }
    }
    res
}

/// Whether a member is a file this module reads (a plain one, or a packed one).
pub fn is_file_entry(t: tar::EntryType) -> bool {
    t.is_file() || t.is_contiguous() || is_packed_entry(t)
}

pub fn is_packed_entry(t: tar::EntryType) -> bool {
    t.as_byte() == PACKED_ENTRY
}

/// The longest zstd frame header.
const FRAME_HEAD: usize = 18;

/// The size of the file a member holds, and for a packed one the start of its frame (read from the member: [`copy_entry`] takes it back).
pub fn entry_size<R: Read>(e: &mut tar::Entry<'_, R>) -> io::Result<(u64, Vec<u8>)> {
    let size = e.header().entry_size()?;
    if !is_packed_entry(e.header().entry_type()) {
        return Ok((size, Vec::new()));
    }
    let mut head = Vec::with_capacity(FRAME_HEAD);
    e.by_ref().take(FRAME_HEAD as u64).read_to_end(&mut head)?;
    match zstd::zstd_safe::get_frame_content_size(&head) {
        Ok(Some(n)) => Ok((n, head)),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "shader pack entry is not a zstd frame that says its size",
        )),
    }
}

/// Writes the file a member holds to `out`, at most `size + 1` bytes of it (one more than announced shows a member that lies). Returns how many were written.
pub fn copy_entry<R: Read>(
    e: &mut tar::Entry<'_, R>,
    size: u64,
    head: Vec<u8>,
    out: &mut dyn Write,
) -> io::Result<u64> {
    if !is_packed_entry(e.header().entry_type()) {
        return copy_big(&mut e.by_ref().take(size + 1), out);
    }
    let src = io::BufReader::with_capacity(BUF, io::Cursor::new(head).chain(e));
    let mut z = zstd::stream::read::Decoder::with_buffer(src)?.single_frame();
    // the decoder reports a damaged or cut frame as `Other`: it is the archive that is bad (a full disk is the writer's error, untouched)
    let mut buf = vec![0u8; BUF];
    let mut n = 0u64;
    while n <= size {
        let want = (size + 1 - n).min(BUF as u64) as usize;
        let k = z.read(&mut buf[..want]).map_err(|e| {
            if e.raw_os_error().is_some() {
                e
            } else {
                io::Error::new(io::ErrorKind::InvalidData, e)
            }
        })?;
        if k == 0 {
            break;
        }
        out.write_all(&buf[..k])?;
        n += k as u64;
    }
    Ok(n)
}

/// A member that starts at `at` and is `size` bytes long must end in the file: moving from header to header by seeking would pass over a cut without seeing it.
pub fn check_inside(at: u64, size: u64, file_len: u64) -> io::Result<()> {
    if at.checked_add(size).is_none_or(|end| end > file_len) {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "shader pack is cut short",
        ));
    }
    Ok(())
}

/// The room the pack takes once unpacked, from its headers (a few reads, whatever its size).
pub fn unpacked_size(path: &Path) -> io::Result<u64> {
    let file = File::open(path)?;
    let len = file.metadata()?.len();
    let mut ar = tar::Archive::new(file);
    let mut sum = 0u64;
    let mut trailer = None;
    for e in ar.entries_with_seek()? {
        let mut e = e?;
        let (at, size) = (e.raw_file_position(), e.header().entry_size()?);
        check_inside(at, size, len)?;
        if is_file_entry(e.header().entry_type()) {
            sum = sum.saturating_add(entry_size(&mut e)?.0);
        }
        trailer = Some(at + size.next_multiple_of(512));
    }
    // a cut between two members leaves a readable archive with files missing: [`write_pack`] always ends one with two empty blocks, packed or plain
    if let Some(end) = trailer {
        check_inside(end, 1024, len)?;
    }
    Ok(sum)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    struct Dir(PathBuf);
    impl Dir {
        fn new(n: &str) -> Dir {
            let d = std::env::temp_dir().join(format!("hc-packtar-{n}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&d);
            fs::create_dir_all(&d).unwrap();
            Dir(d)
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const TID: &str = "0100AAAAAAAAAAAA";

    fn pack(root: &Path) -> (PathBuf, Vec<u8>) {
        let p = root.join("pack");
        fs::create_dir_all(p.join("vk")).unwrap();
        fs::write(p.join("shader_map.tsv"), "package\n").unwrap();
        fs::write(p.join("vk/t.tsv"), "x\n").unwrap();
        fs::write(p.join(".hidden"), "x").unwrap();
        let big: Vec<u8> = (0..3_000_000u32).map(|i| (i / 977) as u8).collect();
        fs::write(p.join("b-1.img"), &big).unwrap();
        (p, big)
    }

    fn go(p: &Path, out: &Path, compress: bool) -> io::Result<()> {
        let opts = WriteOpts {
            compress,
            cancelled: &|| false,
            progress: &|_, _| {},
        };
        write_pack(p, TID, out, &opts)
    }

    #[test]
    fn both_forms_give_the_same_files_back_and_the_packed_one_is_small() {
        let d = Dir::new("round");
        let (p, big) = pack(&d.0);
        for compress in [false, true] {
            let out = d.0.join(format!("{compress}.tar"));
            go(&p, &out, compress).unwrap();
            let len = fs::metadata(&out).unwrap().len();
            assert_eq!(len % 512, 0);
            assert_eq!(len < 300_000, compress, "{len}");
            assert_eq!(unpacked_size(&out).unwrap(), 3_000_000 + 8 + 2);
            let mut ar = tar::Archive::new(File::open(&out).unwrap());
            let mut names = Vec::new();
            for e in ar.entries().unwrap() {
                let mut e = e.unwrap();
                names.push(e.path().unwrap().to_string_lossy().into_owned());
                let (n, head) = entry_size(&mut e).unwrap();
                let mut v = Vec::new();
                assert_eq!(copy_entry(&mut e, n, head, &mut v).unwrap(), n);
                if n > 100 {
                    assert!(v == big);
                }
            }
            assert_eq!(
                names,
                ["b-1.img", "shader_map.tsv", "vk/t.tsv"].map(|n| format!("{TID}/{n}"))
            );
        }
    }

    #[test]
    fn progress_reaches_the_total_and_a_cancel_inside_a_file_leaves_nothing() {
        let d = Dir::new("cancel");
        let (p, _) = pack(&d.0);
        let out = d.0.join("o.tar");
        let last = Cell::new((0, 0));
        for compress in [false, true] {
            let opts = WriteOpts {
                compress,
                cancelled: &|| false,
                progress: &|a, b| last.set((a, b)),
            };
            write_pack(&p, TID, &out, &opts).unwrap();
            assert_eq!(last.get(), (3_000_010, 3_000_010));
            fs::remove_file(&out).unwrap();
            // the image is the first file: the stop comes while it is read
            let opts = WriteOpts {
                compress,
                cancelled: &|| last.get().0 >= 1_000_000 && last.get().0 < 3_000_000,
                progress: &|a, b| last.set((a, b)),
            };
            last.set((0, 0));
            let e = write_pack(&p, TID, &out, &opts).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::Interrupted);
            assert!(last.get().0 < 3_000_000);
            assert!(!out.exists() && !d.0.join("o.tar.part").exists());
        }
    }

    #[test]
    fn a_second_export_of_the_same_archive_is_refused_while_the_first_runs() {
        let d = Dir::new("twice");
        let (p, _) = pack(&d.0);
        let out = d.0.join("o.tar");
        let second = Cell::new(None);
        let opts = WriteOpts {
            compress: true,
            cancelled: &|| false,
            progress: &|_, _| {
                if second.get().is_none() {
                    second.set(Some(go(&p, &out, true).unwrap_err().kind()));
                }
            },
        };
        write_pack(&p, TID, &out, &opts).unwrap();
        assert_eq!(second.get(), Some(io::ErrorKind::AlreadyExists));
        go(&p, &out, true).unwrap(); // and free again once it has ended
        assert!(unpacked_size(&out).is_ok());
    }

    #[test]
    fn a_cut_archive_and_a_damaged_frame_are_seen() {
        let d = Dir::new("cut");
        let (p, _) = pack(&d.0);
        let out = d.0.join("o.tar");
        go(&p, &out, true).unwrap();
        let whole = fs::read(&out).unwrap();
        fs::write(&out, &whole[..whole.len() - 1024]).unwrap();
        assert_eq!(
            unpacked_size(&out).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
        let stored = {
            let mut ar = tar::Archive::new(File::open(&out).unwrap());
            fs::write(&out, &whole).unwrap();
            let e = ar.entries().unwrap().next().unwrap().unwrap();
            e.header().entry_size().unwrap() as usize
        };
        let mut bad = whole.clone();
        bad[512 + stored / 2] ^= 0x5a;
        fs::write(&out, &bad).unwrap();
        let mut ar = tar::Archive::new(File::open(&out).unwrap());
        let mut e = ar.entries().unwrap().next().unwrap().unwrap();
        let (n, head) = entry_size(&mut e).unwrap();
        let r = copy_entry(&mut e, n, head, &mut io::sink());
        assert_eq!(r.unwrap_err().kind(), io::ErrorKind::InvalidData);
    }

    /// A plain pack too: cut exactly between two members it still reads, with files missing
    #[test]
    fn a_plain_pack_cut_between_two_members_is_refused() {
        let d = Dir::new("plaincut");
        let (p, _) = pack(&d.0);
        let out = d.0.join("o.tar");
        go(&p, &out, false).unwrap();
        assert_eq!(unpacked_size(&out).unwrap(), 3_000_000 + 8 + 2);
        let whole = fs::read(&out).unwrap();
        // where the first member ends, padded to its block
        let cut = {
            let mut ar = tar::Archive::new(File::open(&out).unwrap());
            let e = ar.entries().unwrap().next().unwrap().unwrap();
            (e.raw_file_position() + e.header().entry_size().unwrap().next_multiple_of(512))
                as usize
        };
        fs::write(&out, &whole[..cut]).unwrap();
        assert_eq!(
            unpacked_size(&out).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
    }

    /// A library whose text is compressed travels as the plain one: the same archive, byte for byte, which an app from before the compression installs too
    #[test]
    fn a_compressed_library_travels_as_the_plain_one() {
        let d = Dir::new("lib");
        let src = "fragment float4 main0() { return 1.0; }\n".repeat(3000);
        let rec = ibuilder_libpack::stored("a_b.metal", src.as_bytes(), true).unwrap();
        let make = crate::prepare::tests::make_image;
        let plain = make(&[("a_b.metal", src.as_bytes()), ("b_b.metallib", b"MTLB")]);
        let packed = make(&[("a_b.metal", &rec), ("b_b.metallib", b"MTLB")]);
        assert!(packed.len() * 4 < plain.len());
        for compress in [false, true] {
            let mut tars = Vec::new();
            for img in [&plain, &packed] {
                let p = d.0.join("lib/pack");
                fs::create_dir_all(&p).unwrap();
                fs::write(p.join("b-1.img"), img).unwrap();
                let when = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
                File::options()
                    .write(true)
                    .open(p.join("b-1.img"))
                    .unwrap()
                    .set_modified(when)
                    .unwrap();
                let out = d.0.join("x.tar");
                go(&p, &out, compress).unwrap();
                tars.push(fs::read(&out).unwrap());
            }
            assert!(tars[0] == tars[1], "compress {compress}");
        }
    }

    #[test]
    fn write_pack_rejects_a_file_that_grows_during_copy_and_removes_part() {
        let d = Dir::new("grow");
        let pack = d.0.join("pack");
        fs::create_dir_all(&pack).unwrap();
        let txt = pack.join("pack.txt");
        fs::write(&txt, "short\n").unwrap();
        let img = pack.join("b-1.img");
        fs::write(&img, vec![b'A'; 4096]).unwrap();
        let out = d.0.join("out.tar");
        let mutated = std::sync::atomic::AtomicBool::new(false);
        let progress = |done: u64, _| {
            if done > 0 && !mutated.swap(true, std::sync::atomic::Ordering::SeqCst) {
                fs::write(&txt, "much longer content written mid-copy\n").unwrap();
            }
        };
        let opts = WriteOpts {
            compress: false,
            cancelled: &|| false,
            progress: &progress,
        };
        let res = write_pack(&pack, "0100000000000000", &out, &opts);
        assert!(res.is_err(), "mutated pack must fail");
        assert!(
            mutated.load(std::sync::atomic::Ordering::SeqCst),
            "progress callback should have fired"
        );
        let mut part = out.as_os_str().to_owned();
        part.push(".part");
        assert!(
            !PathBuf::from(part).exists(),
            ".part must be removed on error"
        );
        assert!(!out.exists(), "final tar must not exist on error");
    }
}
