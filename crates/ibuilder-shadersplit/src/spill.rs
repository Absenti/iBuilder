//! The merged shaders' bytes, kept in a file instead of in memory.
//!
//! The split merges every file's shaders by key and writes the package only at the end (the records are sorted by group, source and key, so no record can be written before the last
//! file is read). Holding the first copy of each of Grizzy's 21,990 shaders costs 127 MB of heap (a control section of 2-4 KB and a code area of 2-16 KB each); the merge
//! only ever needs a shader's bytes twice more: to compare a second copy of a key with the first (`same_shader`), and to cut its record when the package is written. So the bytes go to
//! a spill file the moment they are merged, and the map keeps `(offset, lengths)`; both later uses read them back (the file sits in the page cache, which is not part of the
//! process's footprint).
//!
//! The file is a temporary in the package folder, `.split-spill-<pid>`: appended to by one thread (the merge runs on the thread that collects the jobs' results, in job order), read
//! by the same thread, and removed when the [`Spill`] is dropped. A kill leaves it behind; the next split removes any `.split-spill-*` it finds ([`Spill::sweep`]).

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// bytes collected before a write (the merge appends one shader at a time)
const BUF: usize = 4 << 20;

/// Maximum open `.job` file descriptors retained by [`ShaderStore`]'s LRU handle cache.
/// Sized to avoid open/close thrashing on multi-archive games (e.g. Pokopia) while staying
/// well below iOS's default per-process descriptor limit (and falling back on EMFILE/ENFILE).
#[cfg(target_os = "ios")]
const MEMO_HANDLE_CACHE_CAP: usize = 96;
#[cfg(not(target_os = "ios"))]
const MEMO_HANDLE_CACHE_CAP: usize = 128;

pub struct Spill {
    file: File,
    path: PathBuf,
    buf: Vec<u8>,
    /// bytes already in the file
    flushed: u64,
}

/// Where a shader's bytes are in the spill: the control section, then the code area, at `off`
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct At {
    pub off: u64,
    pub nctl: u32,
    pub ncode: u32,
}

/// Where a merged shader's bytes live on disk: either appended to the temporary [`Spill`] file
/// (for non-memoized sources or when `JobMemo::put` failed), or referenced directly inside a
/// committed `SSMEMO02` `.job` file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShaderLoc {
    Spill(At),
    Memo {
        job_id: u32,
        ctl_off: u64,
        nctl: u32,
        code_off: u64,
        ncode: u32,
    },
}

/// Unified reader/writer for merged shaders backed by either [`Spill`] or committed `.job` memo
/// files, using a bounded LRU cache of open `.job` file handles to avoid repeated open/close syscalls.
pub struct ShaderStore {
    spill: Spill,
    memo_files: Vec<PathBuf>,
    /// `(job_id, File)` ordered from least-recently-used (`0`) to most-recently-used (`len - 1`).
    handles: Vec<(u32, File)>,
}

#[cfg(unix)]
fn read_exact_at_file(file: &mut File, offset: u64, buf: &mut [u8]) -> io::Result<()> {
    use std::os::unix::fs::FileExt;
    file.read_exact_at(buf, offset)
}

#[cfg(not(unix))]
fn read_exact_at_file(file: &mut File, offset: u64, buf: &mut [u8]) -> io::Result<()> {
    file.seek(SeekFrom::Start(offset))?;
    file.read_exact(buf)
}

impl ShaderStore {
    pub fn create(dir: &Path) -> io::Result<ShaderStore> {
        Ok(ShaderStore {
            spill: Spill::create(dir)?,
            memo_files: Vec::new(),
            handles: Vec::with_capacity(MEMO_HANDLE_CACHE_CAP),
        })
    }

    /// Registers a committed `.job` file path and returns its compact `job_id`.
    pub fn register_memo_file(&mut self, path: PathBuf) -> u32 {
        let id = self.memo_files.len();
        assert!(id <= u32::MAX as usize, "too many memo job files");
        self.memo_files.push(path);
        id as u32
    }

    /// Appends a non-memoized shader to the fallback [`Spill`] file.
    pub fn append_spill(&mut self, ctl: &[u8], code: &[u8]) -> io::Result<ShaderLoc> {
        self.spill.append(ctl, code).map(ShaderLoc::Spill)
    }

    /// Total shader bytes written (flushed + buffered) into the fallback [`Spill`] file.
    pub fn spill_bytes(&self) -> u64 {
        self.spill.bytes_written()
    }

    /// Number of `.job` files currently registered in this store.
    pub fn memo_file_count(&self) -> usize {
        self.memo_files.len()
    }

    /// Number of currently open `.job` file handles in the LRU cache.
    pub fn open_handle_count(&self) -> usize {
        self.handles.len()
    }

    fn memo_file(&mut self, job_id: u32) -> io::Result<&mut File> {
        if let Some(pos) = self.handles.iter().rposition(|(id, _)| *id == job_id) {
            let last = self.handles.len() - 1;
            if pos < last {
                self.handles[pos..].rotate_left(1);
            }
            return Ok(&mut self.handles[last].1);
        }
        let path = self
            .memo_files
            .get(job_id as usize)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("unknown memo job_id {job_id}"),
                )
            })?
            .clone();
        let file = match File::open(&path) {
            Ok(f) => f,
            Err(e) if matches!(e.raw_os_error(), Some(23 | 24)) && !self.handles.is_empty() => {
                // EMFILE (24) / ENFILE (23): release the oldest half of cached handles and retry.
                let drop_n = (self.handles.len() / 2).max(1);
                self.handles.drain(..drop_n);
                File::open(&path)?
            }
            Err(e) => return Err(e),
        };
        if self.handles.len() >= MEMO_HANDLE_CACHE_CAP {
            self.handles.remove(0);
        }
        self.handles.push((job_id, file));
        Ok(&mut self.handles.last_mut().unwrap().1)
    }

    /// Reads a shader's `(ctl, code)` bytes into `buf` and returns slices borrowing from `buf`.
    pub fn read<'a>(
        &mut self,
        loc: ShaderLoc,
        buf: &'a mut Vec<u8>,
    ) -> io::Result<(&'a [u8], &'a [u8])> {
        match loc {
            ShaderLoc::Spill(at) => {
                self.spill.read(at, buf)?;
                let nctl = at.nctl as usize;
                Ok((&buf[..nctl], &buf[nctl..]))
            }
            ShaderLoc::Memo {
                job_id,
                ctl_off,
                nctl,
                code_off,
                ncode,
            } => {
                let nctl_u = nctl as usize;
                let ncode_u = ncode as usize;
                let file = self.memo_file(job_id)?;
                // In SSMEMO02 `code` immediately follows `ctl` after its 4-byte length prefix, so
                // a single `read_exact_at` covers both slices without a second syscall or memmove.
                if let Some(ctl_end) = ctl_off.checked_add(nctl as u64)
                    && let Some(gap) = code_off.checked_sub(ctl_end)
                    && gap <= 64
                {
                    let gap_u = gap as usize;
                    let total = nctl_u + gap_u + ncode_u;
                    buf.resize(total, 0);
                    read_exact_at_file(file, ctl_off, buf)?;
                    return Ok((&buf[..nctl_u], &buf[nctl_u + gap_u..total]));
                }
                let total = nctl_u + ncode_u;
                buf.resize(total, 0);
                read_exact_at_file(file, ctl_off, &mut buf[..nctl_u])?;
                read_exact_at_file(file, code_off, &mut buf[nctl_u..total])?;
                Ok((&buf[..nctl_u], &buf[nctl_u..total]))
            }
        }
    }
}

impl Spill {
    /// Removes the spill files an earlier split of this folder left (a kill, a crash)
    pub fn sweep(dir: &Path) {
        if let Ok(rd) = fs::read_dir(dir) {
            for e in rd.flatten() {
                if e.file_name().to_string_lossy().starts_with(".split-spill-") {
                    let _ = fs::remove_file(e.path());
                }
            }
        }
    }

    pub fn create(dir: &Path) -> io::Result<Spill> {
        fs::create_dir_all(dir)?;
        Spill::sweep(dir);
        let path = dir.join(format!(".split-spill-{}", std::process::id()));
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)?;
        Ok(Spill {
            file,
            path,
            buf: Vec::new(),
            flushed: 0,
        })
    }

    /// Total bytes appended to this spill file so far (flushed + buffered).
    pub fn bytes_written(&self) -> u64 {
        self.flushed + self.buf.len() as u64
    }

    /// Appends a shader and returns where it is
    pub fn append(&mut self, ctl: &[u8], code: &[u8]) -> io::Result<At> {
        let need = ctl.len() + code.len();
        if self.buf.capacity() == 0 {
            self.buf.reserve(BUF.max(need));
        }
        let off = self.flushed + self.buf.len() as u64;
        if self.buf.len() + need > BUF {
            self.flush()?;
        }
        self.buf.extend_from_slice(ctl);
        self.buf.extend_from_slice(code);
        Ok(At {
            off,
            nctl: ctl.len() as u32,
            ncode: code.len() as u32,
        })
    }

    fn flush(&mut self) -> io::Result<()> {
        if !self.buf.is_empty() {
            self.file.seek(SeekFrom::Start(self.flushed))?;
            self.file.write_all(&self.buf)?;
            self.flushed += self.buf.len() as u64;
            self.buf.clear();
        }
        Ok(())
    }

    /// `n` bytes at `off` of the spill (clamped to what is there) into `out`, which is cleared first
    fn read_range(&mut self, off: u64, n: usize, out: &mut Vec<u8>) -> io::Result<()> {
        out.clear();
        if off + n as u64 > self.flushed {
            if off >= self.flushed {
                // all of it is still in the buffer
                let s = (off - self.flushed) as usize;
                out.extend_from_slice(&self.buf[s..s + n]);
                return Ok(());
            }
            self.flush()?;
        }
        self.file.seek(SeekFrom::Start(off))?;
        out.resize(n, 0);
        self.file.read_exact(out)?;
        Ok(())
    }

    /// A shader's control section and code area, in `out` (control first): `out[..nctl]` and `out[nctl..]`
    pub fn read(&mut self, at: At, out: &mut Vec<u8>) -> io::Result<()> {
        self.read_range(at.off, at.nctl as usize + at.ncode as usize, out)
    }

    /// The first `n` bytes of a shader's control section (or all of it, when it is shorter), in `out`
    pub fn read_ctl_prefix(&mut self, at: At, n: usize, out: &mut Vec<u8>) -> io::Result<()> {
        self.read_range(at.off, n.min(at.nctl as usize), out)
    }

    /// The first `n` bytes of a shader's code area (or all of it, when it is shorter), in `out`
    pub fn read_code_prefix(&mut self, at: At, n: usize, out: &mut Vec<u8>) -> io::Result<()> {
        self.read_range(at.off + at.nctl as u64, n.min(at.ncode as usize), out)
    }
}

impl Drop for Spill {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ibuilder-spill-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn what_is_appended_is_read_back_before_and_after_a_flush() {
        let d = temp("rw");
        let mut s = Spill::create(&d).unwrap();
        let mut at = Vec::new();
        let mut want = Vec::new();
        // enough to cross the buffer size several times, with lengths that are not round
        for i in 0..40usize {
            let ctl: Vec<u8> = (0..700 + i).map(|j| (i + j) as u8).collect();
            let code: Vec<u8> = (0..(150_000 + 997 * i))
                .map(|j| (i * 7 + j) as u8)
                .collect();
            at.push(s.append(&ctl, &code).unwrap());
            want.push((ctl, code));
            // read the one just appended (still in the buffer, or flushed by this very append) and an old one
            let mut out = Vec::new();
            s.read(*at.last().unwrap(), &mut out).unwrap();
            assert_eq!(&out[..want[i].0.len()], &want[i].0[..]);
            assert_eq!(&out[want[i].0.len()..], &want[i].1[..]);
            let k = i / 2;
            s.read(at[k], &mut out).unwrap();
            assert_eq!(
                &out[..want[k].0.len()],
                &want[k].0[..],
                "an older shader, after more appends"
            );
        }
        // reading moves the file cursor: appends after reads still land at the end
        let ctl = vec![9u8; 33];
        let code = vec![5u8; 44];
        let a = s.append(&ctl, &code).unwrap();
        let mut out = Vec::new();
        s.read(at[3], &mut out).unwrap();
        let b = s.append(&ctl, &code).unwrap();
        s.read(a, &mut out).unwrap();
        assert_eq!((&out[..33], &out[33..]), (&ctl[..], &code[..]));
        s.read(b, &mut out).unwrap();
        assert_eq!((&out[..33], &out[33..]), (&ctl[..], &code[..]));
        // a code prefix, and the whole code when it is shorter than asked
        s.read_code_prefix(at[5], 0x68, &mut out).unwrap();
        assert_eq!(&out[..], &want[5].1[..0x68]);
        s.read_code_prefix(a, 0x68, &mut out).unwrap();
        assert_eq!(&out[..], &code[..]);
        let path = s.path.clone();
        assert!(path.exists());
        drop(s);
        assert!(!path.exists(), "the spill file goes with the Spill");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_spill_left_by_a_killed_split_is_swept() {
        let d = temp("sweep");
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join(".split-spill-1234"), b"old").unwrap();
        fs::write(d.join("ps_data.bin"), b"keep").unwrap();
        let s = Spill::create(&d).unwrap();
        assert!(!d.join(".split-spill-1234").exists());
        assert!(d.join("ps_data.bin").exists());
        drop(s);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn shader_store_reads_memo_files_with_bounded_lru_and_zero_spill() {
        let d = temp("store-lru");
        let memo_dir = d.join("memo");
        let pkg_dir = d.join("pkg");
        fs::create_dir_all(&memo_dir).unwrap();
        let mut store = ShaderStore::create(&pkg_dir).unwrap();
        let mut locs = Vec::new();
        let mut want = Vec::new();

        // Create more distinct `.job`-like files than MEMO_HANDLE_CACHE_CAP,
        // with both 4-byte-gap adjacent layouts and >64-byte-gap non-adjacent layouts.
        let total_files = MEMO_HANDLE_CACHE_CAP + 16;
        for i in 0..total_files {
            let p = memo_dir.join(format!("job_{i}.job"));
            let ctl: Vec<u8> = (0..64 + (i % 37)).map(|j| (i * 3 + j) as u8).collect();
            let code: Vec<u8> = (0..128 + (i % 41) * 2)
                .map(|j| (i * 11 + j) as u8)
                .collect();
            let mut raw = vec![0x55u8; 16 + (i % 7)];
            let ctl_off = raw.len() as u64;
            raw.extend_from_slice(&ctl);
            if i % 5 == 0 {
                // Force the two-read fallback path (gap > 64 bytes).
                raw.extend_from_slice(&[0xaa; 100]);
            } else {
                // Standard SSMEMO02 4-byte code length prefix.
                raw.extend_from_slice(&(code.len() as u32).to_le_bytes());
            }
            let code_off = raw.len() as u64;
            raw.extend_from_slice(&code);
            fs::write(&p, &raw).unwrap();
            let job_id = store.register_memo_file(p);
            locs.push(ShaderLoc::Memo {
                job_id,
                ctl_off,
                nctl: ctl.len() as u32,
                code_off,
                ncode: code.len() as u32,
            });
            want.push((ctl, code));
        }

        // No shaders appended to spill: spill stays at 0 bytes.
        assert_eq!(store.spill_bytes(), 0);
        assert_eq!(store.memo_file_count(), total_files);

        let mut buf = Vec::new();
        // Interleaved reads across all files exercise eviction and MRU promotion.
        for idx in (0..total_files)
            .chain((0..total_files).rev())
            .chain((0..total_files).step_by(3))
        {
            let (ctl, code) = store.read(locs[idx], &mut buf).unwrap();
            assert_eq!(ctl, want[idx].0.as_slice());
            assert_eq!(code, want[idx].1.as_slice());
            assert!(
                store.open_handle_count() <= MEMO_HANDLE_CACHE_CAP,
                "open handles {} exceeded cap {}",
                store.open_handle_count(),
                MEMO_HANDLE_CACHE_CAP
            );
        }
        assert_eq!(store.open_handle_count(), MEMO_HANDLE_CACHE_CAP);
        assert_eq!(store.spill_bytes(), 0);

        // Fallback spill writes and reads still work alongside memo files.
        let sp_ctl = vec![1u8; 40];
        let sp_code = vec![2u8; 80];
        let sp_loc = store.append_spill(&sp_ctl, &sp_code).unwrap();
        assert_eq!(store.spill_bytes(), 120);
        let (ctl, code) = store.read(sp_loc, &mut buf).unwrap();
        assert_eq!(ctl, sp_ctl.as_slice());
        assert_eq!(code, sp_code.as_slice());

        drop(store);
        let _ = fs::remove_dir_all(&d);
    }
}
