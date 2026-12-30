//! The framework assembler: port of `tools/assemble.py`.
//!
//! Writes ONE loadable Mach-O dylib, with no linker, from a prebuilt generic iOS host dylib plus a game's
//! rewritten modules (`<name>.patched.bin` + `<name>.fixups.tsv`). See `docs/reference/assemble-sign-pack.md` for
//! why the host's segments cannot move and why the game's `x0`/`x1` sections must live inside the host's
//! single `__TEXT` segment. In short, the output is:
//!
//! ```text
//! [host header, load commands rebuilt][host __TEXT content][game x0.. x1..]   __TEXT, grown
//! [__DATA_OBJCINFO,__objc_imageinfo]                                          a copy of the host's, for the dyld of iOS 26
//! [__DM<name>W,__img]...                                                      rw segments that fit below __DATA_CONST
//! [host __DATA_CONST][host __DATA]                                            moved in the file, same vmaddr
//! [__DM<name>W,__img]...                                                      overflow rw segments placed above __DATA
//! [host __LINKEDIT, chained-fixups blob grown by 4 B per added segment]       last file segment
//! ```
//!
//! Unlike the Python tool this never builds the image in memory: [`Plan::new`] does all the layout and every
//! check first (so a failure leaves the output untouched, as in Python), then [`Plan::write`] streams each
//! piece from its source to its final offset through one 1 MiB buffer.

use crate::embed::{FixupsHeader, Mode, abspath, piece_ranges};
use crate::error::{Error, Result};
use crate::io::{CHUNK, ReadAt, WriteAt, copy_range, read_vec};
use crate::macho::*;
use std::collections::HashMap;
use std::fs::File;
use std::path::{Path, PathBuf};

/// The segments the prebuild places high (`load/prebuild_loadable.sh`: `-Wl,-segaddr`), leaving the vm range `[__TEXT end, lowest of the two)` free for the
/// game.
///
/// That range is the whole contract between the host's link line and this assembler, and it is read from the host, never assumed: the assembler grows `__TEXT`
/// into it, then puts one rw segment per module after it, and refuses ([`Plan::new`]) a host whose segments overlap, a game whose pieces do not end below the
/// lowest high segment, and an output whose segments would overlap. Nothing else depends on the addresses: the engine's loader finds the game's pieces by
/// section name.
pub const HIGH_SEGMENTS: [&str; 2] = ["__DATA_CONST", "__DATA"];

/// One read-only page right after `__TEXT` with a copy of the host's `__objc_imageinfo` (8 bytes), so that the framework loads on iOS 26.
///
/// To decide whether an image may ever be unloaded, dyld reads the Swift version of the FIRST section named `__objc_imageinfo` of a segment whose name starts
/// with `__DATA` (`MachOAnalyzer::hasSwiftOrObjC`), while the file is still mapped as one block in file order: it reads at the start of the file plus the
/// section's vm address. The host's own is in `__DATA_CONST`, 800 MB up in memory and 100 MB into the file: past the end of the mapping, and the read faults or
/// not according to what lies there (Pokémon Legends: Arceus on iOS 26.7.1 died in the `dlopen`). In this page the vm address is the file offset, and the
/// search ends at the first section found.
pub const IMAGE_INFO_SEGMENT: &str = "__DATA_OBJCINFO";
const IMAGE_INFO_SECTION: &str = "__objc_imageinfo";

/// Align `x` up to power-of-two `a`, returning an error instead of wrapping on 64-bit overflow.
fn checked_align(x: u64, a: u64) -> Result<u64> {
    x.checked_add(a - 1)
        .map(|v| v & !(a - 1))
        .ok_or_else(|| Error::invalid("segment layout overflows 64-bit address space"))
}

/// The first vm address two of `segs` share, as `(a, b)`: the names of the lower segment and of the one that starts before it ends. Segments of size 0 (`__PAGEZERO`) occupy nothing.
fn first_vm_overlap(segs: &[Segment]) -> Option<(String, String)> {
    let mut v: Vec<&Segment> = segs.iter().filter(|s| s.vmsize != 0).collect();
    v.sort_by_key(|s| s.vmaddr);
    if let Some(s) = v.iter().find(|s| s.vmaddr.checked_add(s.vmsize).is_none()) {
        return Some((s.name.clone(), s.name.clone()));
    }
    v.windows(2)
        .find(|w| {
            w[0].vmaddr
                .checked_add(w[0].vmsize)
                .is_none_or(|end| end > w[1].vmaddr)
        })
        .map(|w| (w[0].name.clone(), w[1].name.clone()))
}

/// Where a piece's bytes come from. The piece is `len` bytes long; bytes past the source's are zero.
#[derive(Clone, Debug)]
pub enum PieceData {
    /// All zeros (`--synthetic`).
    Zeros,
    /// `fill` bytes of `path` starting at `offset`, zero-padded to the piece length (`section_bytes`).
    File {
        path: PathBuf,
        offset: u64,
        fill: u64,
    },
    /// Literal bytes (tests, the NRO table).
    Bytes(Vec<u8>),
    /// Several pieces one after another, each at the sum of the lengths before it (the packed NRO sections: [`nro_pack`]).
    Concat(Vec<Piece>),
}

#[derive(Clone, Debug)]
pub struct Piece {
    pub len: u64,
    pub data: PieceData,
}

impl Piece {
    pub fn zeros(len: u64) -> Piece {
        Piece {
            len,
            data: PieceData::Zeros,
        }
    }
    pub fn bytes(v: Vec<u8>) -> Piece {
        Piece {
            len: v.len() as u64,
            data: PieceData::Bytes(v),
        }
    }
}

/// One module's pieces:
/// - AArch64 (`arm32_ix: None`): `x0` (original text), `w` (read/write image), `x1` (patch area), optional `x2`.
/// - ARM32 (`arm32_ix: Some(ix)`): `x0` (translated AArch64 `.tr.bin` -> `__TEXT,__dm<tag><m>tr`),
///   `w` (ELF32 guest image `.bin` -> `__DM<tag><m>W,__img`), `arm32_ix` (`.tr.idx` -> `__DATA,__dm<tag><m>ix`).
#[derive(Clone, Debug)]
pub struct ModulePieces {
    pub name: String,
    pub x0: Piece,
    pub w: Piece,
    pub x1: Piece,
    pub x2: Option<Piece>,
    pub arm32_ix: Option<Piece>,
    /// `Some(table)`: not one module but every NRO of `nro.tsv` packed ([`nro_pack`]): `x0` / `w` / `x1` are the NROs' pieces one after another, written as
    /// `__TEXT,__dm<tag>_nro_x0`, `__DM<tag>_NRO_W,__img`, `__TEXT,__dm<tag>_nro_x1`, and the table (`nro_ent` of the engine's loader.c: 32 bytes of name, then the
    /// offset and length of each piece in its section, u64 each) as `__DATA,__dm<tag>_nro_tab`.
    pub nro_tab: Option<Piece>,
}

/// The name a packed NRO set ([`nro_pack`]) carries in reports and error messages (never a section name: those are the engine's fixed `_nro_` names).
pub const NRO_PACK_NAME: &str = "_nro_";

impl ModulePieces {
    /// The section name of piece `suffix` (`x0`, `x1`, `x2`, `tr`, `ix`): `__dm<tag><name><suffix>`, or `__dm<tag>_nro_<suffix>` for the packed NROs.
    fn section(&self, tag: &str, suffix: &str) -> String {
        if self.nro_tab.is_some() {
            format!("__dm{tag}_nro_{suffix}")
        } else {
            format!("__dm{tag}{}{suffix}", self.name)
        }
    }

    /// The name of the module's writable segment: `__DM<tag><name>W`, or `__DM<tag>_NRO_W` for the packed NROs.
    fn w_segment(&self, tag: &str) -> String {
        if self.nro_tab.is_some() {
            format!("__DM{tag}_NRO_W")
        } else {
            format!("__DM{tag}{}W", self.name)
        }
    }
}

/// The NRO modules `dir/nro.tsv` lists (rewritten like the other modules, `<name>.patched.bin` + `<name>.fixups.tsv` in `dir`), packed as the engine's
/// loader.c `nro_pieces` reads them (one set of sections for all of them: a Mach-O file has at most 255 sections), or `None` when `dir` has no NRO.
/// Each NRO's pieces are 16 KiB multiples, so each starts 16 KiB aligned in its section. An NRO with a back patch area (`BACK_LEN`), or a 32-bit one, is refused:
/// the packed sections cannot hold it.
pub fn nro_pack(dir: &Path) -> Result<Option<ModulePieces>> {
    let names = crate::embed::nro_names(dir)?;
    if names.is_empty() {
        return Ok(None);
    }
    let (mut x0, mut w, mut x1) = (Vec::new(), Vec::new(), Vec::new());
    let mut at = [0u64; 3];
    let mut tab: Vec<u8> = Vec::with_capacity(names.len() * NRO_ENT_LEN);
    for n in &names {
        ensure!(
            n.len() < 32,
            "NRO name {n} is 32 bytes or longer (nro.tsv in {})",
            dir.display()
        );
        let p = ModuleSource::in_dir(dir, n).pieces()?;
        ensure!(
            p.arm32_ix.is_none() && p.x2.is_none(),
            "NRO {n} has a back patch area or is 32-bit, which the packed NRO sections do not hold"
        );
        let mut name = [0u8; 32];
        name[..n.len()].copy_from_slice(n.as_bytes());
        tab.extend_from_slice(&name);
        for (k, piece) in [p.x0, p.w, p.x1].into_iter().enumerate() {
            ensure!(
                piece.len % PG == 0,
                "NRO {n}: piece {k} is {:#x} bytes, not a 16 KiB multiple",
                piece.len
            );
            tab.extend_from_slice(&at[k].to_le_bytes());
            tab.extend_from_slice(&piece.len.to_le_bytes());
            at[k] += piece.len;
            [&mut x0, &mut w, &mut x1][k].push(piece);
        }
    }
    let concat = |v: Vec<Piece>| Piece {
        len: v.iter().map(|p| p.len).sum(),
        data: PieceData::Concat(v),
    };
    Ok(Some(ModulePieces {
        name: NRO_PACK_NAME.to_string(),
        x0: concat(x0),
        w: concat(w),
        x1: concat(x1),
        x2: None,
        arm32_ix: None,
        nro_tab: Some(Piece::bytes(tab)),
    }))
}

/// The size of one row of `__dm_nro_tab` (loader.c `nro_ent`: `char name[32]; uint64_t off[3][2]`).
pub const NRO_ENT_LEN: usize = 32 + 6 * 8;

/// A module's rewritten files.
#[derive(Clone, Debug)]
pub struct ModuleSource {
    pub name: String,
    pub patched_bin: PathBuf,
    pub fixups_tsv: PathBuf,
}

impl ModuleSource {
    /// `<dir>/<name>.patched.bin` and `<dir>/<name>.fixups.tsv`, the layout `assemble.py --game` expects.
    pub fn in_dir(dir: &Path, name: &str) -> ModuleSource {
        ModuleSource {
            name: name.to_string(),
            patched_bin: dir.join(format!("{name}.patched.bin")),
            fixups_tsv: dir.join(format!("{name}.fixups.tsv")),
        }
    }

    /// `pieces()` + `section_bytes()`: cut the module's image at the engine's 16K-aligned boundaries.
    /// For ARM32 (`# ARCH\t32` in `fixups.tsv`), reads `<name>.tr.bin`, `<name>.bin`, and `<name>.tr.idx`.
    pub fn pieces(&self) -> Result<ModulePieces> {
        let hdr = FixupsHeader::read(&self.fixups_tsv)?;
        if hdr.get("ARCH").map(str::trim) == Some("32") {
            let dir = self.fixups_tsv.parent().unwrap_or_else(|| Path::new("."));
            let tr_path = abspath(&dir.join(format!("{}.tr.bin", self.name)));
            let bin_path = abspath(&dir.join(format!("{}.bin", self.name)));
            let ix_path = abspath(&dir.join(format!("{}.tr.idx", self.name)));
            let tr_sz = std::fs::metadata(&tr_path)
                .map_err(|e| Error::io(tr_path.display().to_string(), e))?
                .len();
            let bin_sz = std::fs::metadata(&bin_path)
                .map_err(|e| Error::io(bin_path.display().to_string(), e))?
                .len();
            let ix_sz = std::fs::metadata(&ix_path)
                .map_err(|e| Error::io(ix_path.display().to_string(), e))?
                .len();
            ensure!(
                tr_sz % PG == 0,
                "{}: arm32 .tr.bin size ({tr_sz:#x}) is not 16 KiB aligned",
                tr_path.display()
            );
            return Ok(ModulePieces {
                name: self.name.clone(),
                x0: Piece {
                    len: tr_sz,
                    data: PieceData::File {
                        path: tr_path,
                        offset: 0,
                        fill: tr_sz,
                    },
                },
                w: Piece {
                    len: bin_sz,
                    data: PieceData::File {
                        path: bin_path,
                        offset: 0,
                        fill: bin_sz,
                    },
                },
                x1: Piece::zeros(0),
                x2: None,
                nro_tab: None,
                arm32_ix: Some(Piece {
                    len: ix_sz,
                    data: PieceData::File {
                        path: ix_path,
                        offset: 0,
                        fill: ix_sz,
                    },
                }),
            });
        }
        let sz = std::fs::metadata(&self.patched_bin)
            .map_err(|e| Error::io(self.patched_bin.display().to_string(), e))?
            .len();
        let ranges = piece_ranges(&hdr, sz, Mode::Assemble)?;
        let bin = abspath(&self.patched_bin);
        let mk = |&(lo, hi): &(u64, u64)| -> Result<Piece> {
            let fill = sz.min(hi) as i128 - lo as i128;
            if fill < 0 {
                return Err(Error::invalid(format!(
                    "{}: piece {lo:#x}..{hi:#x} starts past the end of the file ({sz:#x})",
                    bin.display()
                )));
            }
            Ok(Piece {
                len: hi - lo,
                data: PieceData::File {
                    path: bin.clone(),
                    offset: lo,
                    fill: fill as u64,
                },
            })
        };
        ensure!(
            ranges.len() == 3 || ranges.len() == 4,
            "{}: unexpected piece count {} (expected 3 or 4)",
            self.fixups_tsv.display(),
            ranges.len()
        );
        let x2 = match ranges.get(3) {
            Some(r) => Some(mk(r)?),
            None => None,
        };
        Ok(ModulePieces {
            name: self.name.clone(),
            x0: mk(&ranges[0])?,
            w: mk(&ranges[1])?,
            x1: mk(&ranges[2])?,
            x2,
            nro_tab: None,
            arm32_ix: None,
        })
    }
}

/// `--synthetic`: one zero page per section, no game files.
pub fn synthetic_pieces(names: &[String]) -> Vec<ModulePieces> {
    names
        .iter()
        .map(|n| ModulePieces {
            name: n.clone(),
            x0: Piece::zeros(PG),
            w: Piece::zeros(PG),
            x1: Piece::zeros(PG),
            x2: None,
            nro_tab: None,
            arm32_ix: None,
        })
        .collect()
}

/// What `build()` returns in its info dict.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssembleInfo {
    pub size: u64,
    pub host_size: u64,
    pub text_end_old: u64,
    pub text_size_new: u64,
    pub game_bytes: u64,
    pub w_bytes: u64,
    pub n_load_commands: usize,
    pub header_slack_used: u64,
    pub header_slack_total: i64,
}

#[derive(Clone, Debug)]
pub struct AssembleReport {
    pub info: AssembleInfo,
    /// The segments of the output, in load-command order (`ordered` in `build()`).
    pub segments: Vec<Segment>,
}

struct DataPart {
    host_off: u64,
    len: u64,
    new_off: u64,
}

/// A fully laid-out assembly: everything but the bulk bytes is computed (and every check has passed).
pub struct Plan {
    host_len: u64,
    content_end: u64,
    total_len: u64,
    old_lc_end: u64,
    new_lc_bytes: Vec<u8>,
    ncmds: u32,
    /// (file offset, module index, 0 = x0 / 1 = x1 / 2 = x2) in section order: all x0, then all x1, then any x2.
    game_secs: Vec<(u64, usize, u8)>,
    w_offsets: Vec<u64>,
    data_parts: Vec<DataPart>,
    /// The nn::jit images (`__TEXT,__dm<tag>_jit`): (file offset, the image).
    jit_writes: Vec<(u64, Piece)>,
    /// [`IMAGE_INFO_SEGMENT`]: (file offset, the host's `__objc_imageinfo`).
    image_info: Option<(u64, Vec<u8>)>,
    /// ARM32 `.tr.idx` sections appended to `__DATA`: `(file_offset, module_index)`.
    arm32_ix_writes: Vec<(u64, usize, u8)>,
    le_old_off: u64,
    le_old_size: u64,
    le_new_off: u64,
    cf_rel: u64,
    cf_size: u64,
    new_cf: Vec<u8>,
    report: AssembleReport,
}

/// Add `delta` (+`extra` for offsets at/after `extra_at`) to every file offset in this load command that
/// points into `__LINKEDIT` (`retarget` in `build()`).
/// The host's chained-fixups `starts_in_image` array: (where it starts in the blob, its `seg_count` offsets). The count is the blob's word: it must fit in the blob before it is
/// reserved (a crafted `u32` would ask for ~16 GiB; review finding 4.1).
fn read_old_starts(cf: &[u8]) -> Result<(usize, Vec<u32>)> {
    let starts_off = rd_u32(cf, 4)? as usize;
    let old_count = rd_u32(cf, starts_off)? as usize;
    let room = cf.len().saturating_sub(starts_off + 4) / 4;
    ensure!(
        old_count <= room,
        "the host's chained-fixups blob counts {old_count} segments but holds room for {room} after its starts_in_image at {starts_off:#x}"
    );
    let mut old_arr: Vec<u32> = Vec::with_capacity(old_count);
    for i in 0..old_count {
        old_arr.push(rd_u32(cf, starts_off + 4 + 4 * i)?);
    }
    Ok((starts_off, old_arr))
}

fn retarget(b: &mut [u8], cmd: u32, delta: i128, extra_at: u64, extra: u64) -> Result<()> {
    fn add32(b: &mut [u8], off: usize, delta: i128, extra_at: u64, extra: u64) -> Result<()> {
        let v = rd_u32(b, off)?;
        if v != 0 {
            let bump = if u64::from(v) >= extra_at {
                extra as i128
            } else {
                0
            };
            wr_u32(
                b,
                off,
                to_u32(v as i128 + delta + bump, "re-pointed __LINKEDIT offset")?,
            )?;
        }
        Ok(())
    }
    if LINKEDIT_DATA.contains(&cmd) {
        add32(b, 8, delta, extra_at, extra)?;
    } else if cmd == LC_DYLD_INFO || cmd == LC_DYLD_INFO_ONLY {
        for off in [8, 16, 24, 32, 40] {
            add32(b, off, delta, extra_at, extra)?; // rebase/bind/weak/lazy/export off
        }
    } else if cmd == LC_SYMTAB {
        add32(b, 8, delta, extra_at, extra)?; // symoff
        add32(b, 16, delta, extra_at, extra)?; // stroff
    } else if cmd == LC_DYSYMTAB {
        for off in [32, 40, 48, 56, 64, 72] {
            add32(b, off, delta, extra_at, extra)?; // toc/modtab/extrefsym/indirectsym/extrel/locrel
        }
    }
    Ok(())
}

impl Plan {
    /// Lay out the assembly of `host` + `modules` under a single `tag`.
    pub fn new<R: ReadAt + ?Sized>(host: &R, modules: &[ModulePieces], tag: &str) -> Result<Plan> {
        let tags = vec![tag; modules.len()];
        Self::new_with_tags(host, modules, &tags)
    }

    /// Lay out the assembly of `host` + `modules`, where each module `i` uses section/segment tag `tags[i]`
    /// (empty for a single-program app, or `"p0"`, `"p1"`, … for a multi-program app).
    /// Reads only the host's header, load commands and chained-fixups blob.
    pub fn new_with_tags<R: ReadAt + ?Sized>(
        host: &R,
        modules: &[ModulePieces],
        tags: &[&str],
    ) -> Result<Plan> {
        Self::new_with_jits(host, modules, tags, &[])
    }

    /// [`Plan::new_with_tags`] plus, for each `(tag, image)` of `jits`, the program's nn::jit image (`jit.img` of nxnative's `tools/jit_capture.py`) as the
    /// section `__TEXT,__dm<tag>_jit`, 16 KiB aligned and padded to a 16 KiB multiple (the engine's hle_jit.c remaps it from the binary on iOS: `jit_section`,
    /// gen_embed.py `--jit`), laid after the game's x0/x1/x2 sections.
    pub fn new_with_jits<R: ReadAt + ?Sized>(
        host: &R,
        modules: &[ModulePieces],
        tags: &[&str],
        jits: &[(&str, Piece)],
    ) -> Result<Plan> {
        ensure!(
            modules.len() == tags.len(),
            "module/tag count mismatch ({} vs {})",
            modules.len(),
            tags.len()
        );
        let host_len = host.len().map_err(|e| Error::io("host length", e))?;
        let head = read_vec(host, 0, 32, "host header")?;
        let magic = rd_u32(&head, 0)?;
        ensure!(magic == MH_MAGIC_64, "not a 64-bit Mach-O ({magic:#x})");
        let sizeofcmds = rd_u32(&head, 20)? as u64;
        let lc_area = read_vec(host, 0, 32 + sizeofcmds, "host load commands")?;
        let (hdr, lcs, segs) = parse(&lc_area)?;
        // dict comprehension semantics: a later segment of the same name wins
        let mut byname: HashMap<&str, usize> = HashMap::new();
        for (i, s) in segs.iter().enumerate() {
            byname.insert(s.name.as_str(), i);
        }
        let (text, le) = match (byname.get("__TEXT"), byname.get("__LINKEDIT")) {
            (Some(&t), Some(&l)) => (&segs[t], &segs[l]),
            _ => return Err(Error::invalid("host has no __TEXT/__LINKEDIT")),
        };
        ensure!(
            text.fileoff == 0 && text.vmaddr == 0,
            "the host's __TEXT is not at file/vm 0"
        );
        for name in HIGH_SEGMENTS {
            if let Some(&i) = byname.get(name) {
                ensure!(
                    segs[i].vmaddr >= 0x1000_0000,
                    "the prebuild must place {name} high (a gap after __TEXT for the game); rebuild the host with assemble_prebuild.sh"
                );
            }
        }
        if let Some((a, b)) = first_vm_overlap(&segs) {
            return Err(Error::invalid(format!(
                "the host's segments {a} and {b} overlap in memory: the prebuild linked it with a __DATA_CONST that does not fit below __DATA (give DM_DATA_CONST_ADDR more room, a 16 KiB multiple) and the assembler will not build on it"
            )));
        }
        // The sizes are the host's word (review r2, N3): `fileoff + filesize` and the `align(.. + 0x3fff)` of the layout below wrap near 2^64 (a panic in a debug build, a wrong layout in a release one).
        ensure!(
            le.fileoff.checked_add(le.filesize) == Some(host_len),
            "__LINKEDIT is not the last file segment"
        );
        ensure!(
            text.filesize <= host_len,
            "__TEXT's filesize {:#x} is past the end of the host ({host_len:#x} bytes)",
            text.filesize
        );

        // ---- lay the game's x0/x1(/x2) (or arm32 tr) into __TEXT, right after the host's __TEXT content --------
        let mut x0x1: Vec<(String, usize, u8, u64)> = Vec::new(); // (section name, module, 0|1|2, len)
        let mut nro_tags = std::collections::HashSet::new();
        for (i, m) in modules.iter().enumerate() {
            let tag = tags[i];
            ensure!(
                m.nro_tab.is_none() || (m.arm32_ix.is_none() && m.x2.is_none()),
                "the packed NRO sections hold no 32-bit code and no back patch area"
            );
            if m.nro_tab.is_some() {
                ensure!(
                    nro_tags.insert(tag),
                    "more than one packed NRO set for tag {tag:?}"
                );
            }
            if m.arm32_ix.is_some() {
                x0x1.push((m.section(tag, "tr"), i, 0, m.x0.len));
            } else {
                x0x1.push((m.section(tag, "x0"), i, 0, m.x0.len));
            }
        }
        for (i, m) in modules.iter().enumerate() {
            if m.arm32_ix.is_none() {
                x0x1.push((m.section(tags[i], "x1"), i, 1, m.x1.len));
            }
        }
        for (i, m) in modules.iter().enumerate() {
            if m.arm32_ix.is_none()
                && let Some(x2) = &m.x2
            {
                x0x1.push((m.section(tags[i], "x2"), i, 2, x2.len));
            }
        }
        let content_end = checked_align(text.filesize, PG)?;
        let mut game_secs: Vec<Section> = Vec::new();
        let mut game_offsets: Vec<(u64, usize, u8)> = Vec::new();
        let mut cur = content_end;
        for (sname, mi, kind, len) in &x0x1 {
            cur = checked_align(cur, PG)?;
            game_secs.push(Section::plain(
                sname,
                cur,
                *len,
                to_u32(cur as i128, "game section offset")?,
                14,
                S_REGULAR,
            ));
            game_offsets.push((cur, *mi, *kind));
            cur = cur
                .checked_add(*len)
                .ok_or_else(|| Error::invalid("game __TEXT section size overflow"))?;
        }
        let mut jit_writes: Vec<(u64, Piece)> = Vec::new();
        let mut jit_tags = std::collections::HashSet::new();
        for (tag, img) in jits {
            ensure!(
                jit_tags.insert(*tag),
                "more than one nn::jit image for tag {tag:?}"
            );
            let len = checked_align(img.len, PG)?;
            cur = checked_align(cur, PG)?;
            game_secs.push(Section::plain(
                &format!("__dm{tag}_jit"),
                cur,
                len,
                to_u32(cur as i128, "nn::jit image offset")?,
                14,
                S_REGULAR,
            ));
            jit_writes.push((cur, img.clone()));
            cur = cur
                .checked_add(len)
                .ok_or_else(|| Error::invalid("nn::jit image size overflow"))?;
        }
        let text_new_size = checked_align(cur, PG)?;
        let gap_end = HIGH_SEGMENTS
            .iter()
            .filter_map(|n| byname.get(n).map(|&i| segs[i].vmaddr))
            .min()
            .unwrap_or(1 << 62);
        ensure!(
            text_new_size <= gap_end,
            "the game's sections do not fit in the gap the prebuild reserved"
        );

        // ---- the copy of __objc_imageinfo, where dyld's early look at the file finds it (IMAGE_INFO_SEGMENT). A game that leaves no page free in the gap goes without it, as before.
        let host_info = HIGH_SEGMENTS
            .iter()
            .filter_map(|n| byname.get(n))
            .flat_map(|&i| &segs[i].secs)
            .find(|s| s.name == IMAGE_INFO_SECTION && s.offset != 0 && s.size != 0);
        let mut image_info: Option<(u64, Vec<u8>)> = None;
        let mut info_seg: Option<Segment> = None;
        if let Some(s) = host_info
            && text_new_size + PG <= gap_end
        {
            let len = s.size.min(PG);
            let bytes = read_vec(
                host,
                u64::from(s.offset),
                len,
                "the host's __objc_imageinfo",
            )?;
            info_seg = Some(Segment {
                name: IMAGE_INFO_SEGMENT.into(),
                vmaddr: text_new_size,
                vmsize: PG,
                fileoff: text_new_size,
                filesize: PG,
                maxprot: VM_PROT_R,
                initprot: VM_PROT_R,
                flags: 0,
                secs: vec![Section::plain(
                    IMAGE_INFO_SECTION,
                    text_new_size,
                    len,
                    to_u32(text_new_size as i128, "__objc_imageinfo offset")?,
                    s.align.min(14),
                    s.flags,
                )],
            });
            image_info = Some((text_new_size, bytes));
        }
        let low_start = text_new_size + if info_seg.is_some() { PG } else { 0 };

        // ---- W segments: place in [low_start, gap_end) while they fit; any that would exceed
        //      gap_end overflow cleanly above __DATA (before __LINKEDIT) so > 2 GB games assemble
        //      without moving the host's __DATA_CONST / __DATA virtual addresses. -------------------------
        let mut w_low: Vec<Segment> = Vec::new();
        let mut w_high_mods: Vec<usize> = Vec::new();
        let mut w_offsets: Vec<u64> = vec![0; modules.len()];
        let mut vm = low_start;
        let mut wfo = low_start;
        let mut overflowed = false;
        for (i, m) in modules.iter().enumerate() {
            let w_size = checked_align(m.w.len, PG)?;
            let vm_aligned = checked_align(vm, PG)?;
            let fits_in_gap = !overflowed
                && vm_aligned
                    .checked_add(w_size)
                    .is_some_and(|end| end <= gap_end);
            if fits_in_gap {
                let sec = Section::plain(
                    "__img",
                    vm_aligned,
                    m.w.len,
                    to_u32(wfo as i128, "W section offset")?,
                    14,
                    S_REGULAR,
                );
                w_low.push(Segment {
                    name: m.w_segment(tags[i]),
                    vmaddr: vm_aligned,
                    vmsize: w_size,
                    fileoff: wfo,
                    filesize: w_size,
                    maxprot: 3,
                    initprot: 3,
                    flags: 0,
                    secs: vec![sec],
                });
                w_offsets[i] = wfo;
                vm = vm_aligned + m.w.len;
                wfo = wfo
                    .checked_add(w_size)
                    .ok_or_else(|| Error::invalid("W segment file offset overflow"))?;
            } else {
                overflowed = true;
                w_high_mods.push(i);
            }
        }

        // ---- the chained-fixups blob: seg_count must equal the number of LC_SEGMENT_64 commands, and the
        //      per-segment structs are indexed by a segment's position in the load-command list. ------------
        let cf_lc = lcs
            .iter()
            .find(|l| l.cmd == LC_DYLD_CHAINED_FIXUPS)
            .ok_or_else(|| Error::invalid("the host has no LC_DYLD_CHAINED_FIXUPS"))?;
        let cf_off = rd_u32(&lc_area, cf_lc.off + 8)? as u64;
        let cf_size = rd_u32(&lc_area, cf_lc.off + 12)? as u64;
        ensure!(
            cf_off >= le.fileoff && cf_off + cf_size <= le.fileoff + le.filesize,
            "the chained-fixups blob ({cf_off:#x}+{cf_size:#x}) is not inside __LINKEDIT"
        );
        let cf = read_vec(host, cf_off, cf_size, "chained-fixups blob")?;
        let (starts_off, old_arr) = read_old_starts(&cf)?;
        let old_count = old_arr.len();
        let insert_at = starts_off + 4 + 4 * old_count;
        let insert_abs = cf_off + insert_at as u64;
        let added = modules.len() as i64 + i64::from(info_seg.is_some());
        let grow_raw = 4 * (segs.len() as i64 + added - old_count as i64);
        ensure!(
            grow_raw >= 0,
            "the host's fixups blob counts more segments than it has plus the game's"
        );
        let grow = align(grow_raw as u64, 8); // one u32 per new segment, 8-padded
        let le_size_new = le.filesize + grow;

        // ---- file placement of the host's writable content (its vmaddr is untouched) ---------------------
        let mut data_parts: Vec<DataPart> = Vec::new();
        let mut fpos = align(wfo, PG);
        let mut data_new: HashMap<&str, u64> = HashMap::new();
        for name in ["__DATA_CONST", "__DATA"] {
            let i = *byname
                .get(name)
                .ok_or_else(|| Error::invalid(format!("KeyError: the host has no {name}")))?;
            let seg = &segs[i];
            data_new.insert(name, fpos);
            ensure!(
                seg.fileoff
                    .checked_add(seg.filesize)
                    .is_some_and(|end| end <= host_len),
                "{name} extends past the end of the host"
            );
            data_parts.push(DataPart {
                host_off: seg.fileoff,
                len: seg.filesize,
                new_off: fpos,
            });
            fpos = align(fpos + seg.filesize, PG);
        }
        let le_new_off = fpos;

        // ---- rebuild the segments: __TEXT (grown), the W segments, __DATA_CONST/__DATA (moved in file),
        //      __LINKEDIT (moved, and grown by the fixups array) -- ascending vmaddr, __LINKEDIT last ------
        let mut new_text = text.clone();
        new_text.filesize = text_new_size;
        new_text.vmsize = text_new_size;
        new_text.secs.extend(game_secs);
        let moved = |name: &str| -> Result<Segment> {
            let seg = &segs[byname[name]];
            let mut s = seg.clone();
            let new_off = data_new[name];
            let delta = new_off as i128 - seg.fileoff as i128;
            s.fileoff = new_off;
            for sec in &mut s.secs {
                if sec.offset != 0 {
                    sec.offset = to_u32(sec.offset as i128 + delta, "moved section offset")?;
                }
            }
            Ok(s)
        };
        let new_dc = moved("__DATA_CONST")?;
        let mut new_dd = moved("__DATA")?;
        // pieces of the game's data in __DATA, after the host's: the arm32 index tables (`ix`), and the packed NROs' table (`nro_tab`)
        let mut arm32_ix_writes: Vec<(u64, usize, u8)> = Vec::new(); // (file offset, module, 0 = ix | 1 = nro_tab)
        let mut le_new_off = le_new_off;
        if modules
            .iter()
            .any(|m| m.arm32_ix.is_some() || m.nro_tab.is_some())
        {
            let mut dd_rel = align(new_dd.vmsize.max(new_dd.filesize), 16);
            for (i, m) in modules.iter().enumerate() {
                for (kind, piece) in [(0u8, &m.arm32_ix), (1u8, &m.nro_tab)] {
                    let Some(piece) = piece else { continue };
                    let (sname, align_log2) = if kind == 0 {
                        (m.section(tags[i], "ix"), 4)
                    } else {
                        (m.section(tags[i], "tab"), 3)
                    };
                    ensure!(
                        sname.len() <= 16,
                        "section name {sname} is longer than 16 bytes"
                    );
                    let rel = align(dd_rel, 1 << align_log2);
                    let foff = new_dd.fileoff + rel;
                    new_dd.secs.push(Section::plain(
                        &sname,
                        new_dd.vmaddr + rel,
                        piece.len,
                        to_u32(foff as i128, "game data section offset")?,
                        align_log2,
                        S_REGULAR,
                    ));
                    arm32_ix_writes.push((foff, i, kind));
                    dd_rel = rel + piece.len;
                }
            }
            let grown = checked_align(dd_rel, PG)?;
            new_dd.filesize = grown;
            new_dd.vmsize = grown;
            le_new_off = new_dd
                .fileoff
                .checked_add(grown)
                .ok_or_else(|| Error::invalid("host __DATA fileoff overflow"))?;
        }
        let mut data_two = vec![new_dc, new_dd];
        data_two.sort_by_key(|s| s.vmaddr); // stable, like Python's sorted()
        // Any W segments that did not fit below __DATA_CONST go above __DATA (both in VM and in file),
        // keeping ascending vmaddr and fileoff order with __LINKEDIT last.
        let mut w_high: Vec<Segment> = Vec::new();
        if !w_high_mods.is_empty() {
            let mut high_vm = data_two.iter().try_fold(0u64, |acc, s| {
                let end = s
                    .vmaddr
                    .checked_add(s.vmsize)
                    .ok_or_else(|| Error::invalid("host data segment vm range overflow"))?;
                Ok::<u64, Error>(acc.max(checked_align(end, PG)?))
            })?;
            let mut high_fo = checked_align(le_new_off, PG)?;
            for i in w_high_mods {
                let m = &modules[i];
                let w_size = checked_align(m.w.len, PG)?;
                let sec = Section::plain(
                    "__img",
                    high_vm,
                    m.w.len,
                    to_u32(high_fo as i128, "W section offset")?,
                    14,
                    S_REGULAR,
                );
                w_high.push(Segment {
                    name: m.w_segment(tags[i]),
                    vmaddr: high_vm,
                    vmsize: w_size,
                    fileoff: high_fo,
                    filesize: w_size,
                    maxprot: 3,
                    initprot: 3,
                    flags: 0,
                    secs: vec![sec],
                });
                w_offsets[i] = high_fo;
                high_vm = high_vm
                    .checked_add(w_size)
                    .ok_or_else(|| Error::invalid("overflow W segment vmaddr overflow"))?;
                high_fo = high_fo
                    .checked_add(w_size)
                    .ok_or_else(|| Error::invalid("overflow W segment fileoff overflow"))?;
            }
            le_new_off = high_fo;
        }
        let mut new_le = le.clone();
        new_le.fileoff = le_new_off;
        new_le.filesize = le_size_new;
        new_le.vmsize = new_le.vmsize.max(checked_align(le_size_new, PG)?);
        if !arm32_ix_writes.is_empty()
            && let Some(dd) = data_two.iter().find(|s| s.name == "__DATA")
        {
            let dd_end = dd
                .vmaddr
                .checked_add(dd.vmsize)
                .ok_or_else(|| Error::invalid("host __DATA vmaddr overflow"))?;
            new_le.vmaddr = new_le.vmaddr.max(checked_align(dd_end, PG)?);
        }
        if let Some(last_high) = w_high.last() {
            let high_end = last_high
                .vmaddr
                .checked_add(last_high.vmsize)
                .ok_or_else(|| Error::invalid("overflow W segment vmaddr overflow"))?;
            new_le.vmaddr = new_le.vmaddr.max(checked_align(high_end, PG)?);
        }
        new_le.secs = Vec::new();
        let mut ordered: Vec<Segment> = vec![new_text];
        ordered.extend(info_seg);
        ordered.extend(w_low);
        ordered.extend(data_two);
        ordered.extend(w_high);
        ordered.push(new_le);
        if let Some((a, b)) = first_vm_overlap(&ordered) {
            return Err(Error::invalid(format!(
                "the assembled image would have {a} and {b} overlapping in memory"
            )));
        }

        // ---- extend the fixups blob: one seg_info_offset per segment, structs moved by `grow` ------------
        let mut idx: HashMap<&str, usize> = HashMap::new();
        for (i, s) in ordered.iter().enumerate() {
            idx.insert(s.name.as_str(), i);
        }
        let mut new_arr = vec![0u32; ordered.len()];
        for (i, s) in segs.iter().enumerate() {
            let o = *old_arr.get(i).ok_or_else(|| {
                Error::invalid(format!(
                    "IndexError: the fixups blob has no entry for segment {i} ({})",
                    s.name
                ))
            })?;
            if o != 0 {
                let j = *idx.get(s.name.as_str()).ok_or_else(|| {
                    Error::invalid(format!("KeyError: segment {} has chained fixups but is not carried into the output", s.name))
                })?;
                new_arr[j] = to_u32(o as i128 + grow as i128, "seg_info_offset")?;
            }
        }
        let mut new_cf = cf[..starts_off].to_vec();
        new_cf.extend((ordered.len() as u32).to_le_bytes());
        for v in &new_arr {
            new_cf.extend(v.to_le_bytes());
        }
        let pad = grow as i64 - (4 * new_arr.len() as i64 - 4 * old_count as i64);
        if pad > 0 {
            new_cf.resize(new_cf.len() + pad as usize, 0); // keep the blob 8-aligned
        }
        if insert_at <= cf.len() {
            new_cf.extend_from_slice(&cf[insert_at..]);
        }
        wr_u32(
            &mut new_cf,
            8,
            to_u32(rd_u32(&cf, 8)? as i128 + grow as i128, "imports_offset")?,
        )?;
        wr_u32(
            &mut new_cf,
            12,
            to_u32(rd_u32(&cf, 12)? as i128 + grow as i128, "symbols_offset")?,
        )?;
        ensure!(
            new_cf.len() as u64 == cf_size + grow,
            "chained-fixups blob grew to {} (want {})",
            new_cf.len(),
            cf_size + grow
        );
        let cf_rel = cf_off - le.fileoff;

        // ---- rebuild the load-command stream: segments (ascending vmaddr, __LINKEDIT last) then the rest --
        let mut rebuilt: Vec<Vec<u8>> = Vec::new();
        for s in &ordered {
            rebuilt.push(seg_lc_bytes(s)?);
        }
        let delta_le = le_new_off as i128 - le.fileoff as i128;
        for lc in &lcs {
            if lc.cmd == LC_SEGMENT_64 {
                continue;
            }
            let mut b = lc_area[lc.off..lc.off + lc.cmdsize as usize].to_vec();
            retarget(&mut b, lc.cmd, delta_le, insert_abs, grow)?;
            if lc.cmd == LC_DYLD_CHAINED_FIXUPS {
                let datasize = to_u32(
                    rd_u32(&b, 12)? as i128 + grow as i128,
                    "chained fixups datasize",
                )?;
                wr_u32(&mut b, 12, datasize)?;
            }
            rebuilt.push(b);
        }
        let new_lc_bytes: Vec<u8> = rebuilt.concat();
        let first_sec_off = hdr
            .first_sec_off
            .ok_or_else(|| Error::invalid("the host has no file-backed section"))?;
        let header_room = first_sec_off as i64 - 32;
        if new_lc_bytes.len() as i64 > header_room {
            return Err(Error::invalid(format!(
                "host header slack too small: need {}, have {header_room} (prebuild the host with -Wl,-headerpad)",
                new_lc_bytes.len()
            )));
        }

        // ---- the file's final length: the furthest end of anything written --------------------------------
        let mut total = content_end.min(host_len).max(low_start);
        for (i, m) in modules.iter().enumerate() {
            total = total.max(w_offsets[i] + m.w.len);
        }
        for p in &data_parts {
            total = total.max(p.new_off + p.len);
        }
        total = total.max(le_new_off + le_size_new);

        let info = AssembleInfo {
            size: total,
            host_size: host_len,
            text_end_old: content_end,
            text_size_new: text_new_size,
            game_bytes: x0x1.iter().map(|x| x.3).sum::<u64>()
                + jit_writes.iter().map(|(_, p)| p.len).sum::<u64>(),
            w_bytes: modules.iter().map(|m| m.w.len).sum(),
            n_load_commands: rebuilt.len(),
            header_slack_used: new_lc_bytes.len() as u64,
            header_slack_total: header_room,
        };
        Ok(Plan {
            host_len,
            content_end,
            total_len: total,
            old_lc_end: hdr.lc_end,
            ncmds: rebuilt.len() as u32,
            new_lc_bytes,
            game_secs: game_offsets,
            jit_writes,
            image_info,
            w_offsets,
            data_parts,
            arm32_ix_writes,
            le_old_off: le.fileoff,
            le_old_size: le.filesize,
            le_new_off,
            cf_rel,
            cf_size,
            new_cf,
            report: AssembleReport {
                info,
                segments: ordered,
            },
        })
    }

    pub fn report(&self) -> &AssembleReport {
        &self.report
    }

    /// Write the assembled image into `out` (a pre-sized file: unwritten ranges stay zero). Peak memory is
    /// one [`CHUNK`] plus the load commands and the fixups blob.
    pub fn write<R: ReadAt + ?Sized, W: WriteAt + ?Sized>(
        &self,
        host: &R,
        modules: &[ModulePieces],
        out: &mut W,
    ) -> Result<()> {
        out.set_len(self.total_len)
            .map_err(|e| Error::io("sizing the output", e))?;
        let mut buf = vec![0u8; CHUNK];
        // host header + __TEXT content (`out = host[:content_end]`), then the rebuilt load commands over it
        let head_len = self.content_end.min(self.host_len);
        copy_range(host, 0, out, 0, head_len, &mut buf, "host __TEXT")?;
        out.write_all_at(&self.new_lc_bytes, 32)
            .map_err(|e| Error::io("writing load commands", e))?;
        let new_lc_end = 32 + self.new_lc_bytes.len() as u64;
        if new_lc_end < self.old_lc_end {
            let tail = vec![0u8; (self.old_lc_end - new_lc_end) as usize];
            out.write_all_at(&tail, new_lc_end)
                .map_err(|e| Error::io("clearing trailing load-command bytes", e))?;
        }
        let mut counts = [0u8; 8];
        counts[..4].copy_from_slice(&self.ncmds.to_le_bytes());
        counts[4..].copy_from_slice(&(self.new_lc_bytes.len() as u32).to_le_bytes());
        out.write_all_at(&counts, 16)
            .map_err(|e| Error::io("writing ncmds/sizeofcmds", e))?;
        // the game's x0 / x1 / x2 sections, then the W segments
        for &(off, mi, kind) in &self.game_secs {
            let m = &modules[mi];
            let (piece, label) = match kind {
                0 => (&m.x0, "x0"),
                1 => (&m.x1, "x1"),
                _ => (m.x2.as_ref().expect("x2 piece present"), "x2"),
            };
            write_piece(piece, out, off, &mut buf, &format!("{} {label}", m.name))?;
        }
        for (off, img) in &self.jit_writes {
            write_piece(img, out, *off, &mut buf, "nn::jit image")?;
        }
        if let Some((off, bytes)) = &self.image_info {
            out.write_all_at(bytes, *off)
                .map_err(|e| Error::io("writing the copy of __objc_imageinfo", e))?;
        }
        for (i, m) in modules.iter().enumerate() {
            write_piece(
                &m.w,
                out,
                self.w_offsets[i],
                &mut buf,
                &format!("{} W", m.name),
            )?;
        }
        // the host's __DATA_CONST / __DATA, moved in the file
        for p in &self.data_parts {
            copy_range(
                host,
                p.host_off,
                out,
                p.new_off,
                p.len,
                &mut buf,
                "host data segment",
            )?;
        }
        for &(off, mi, kind) in &self.arm32_ix_writes {
            let m = &modules[mi];
            let (piece, label) = if kind == 0 {
                (m.arm32_ix.as_ref().expect("arm32_ix piece present"), "ix")
            } else {
                (
                    m.nro_tab.as_ref().expect("nro_tab piece present"),
                    "nro_tab",
                )
            };
            write_piece(piece, out, off, &mut buf, &format!("{} {label}", m.name))?;
        }
        // __LINKEDIT with the chained-fixups blob replaced by the grown one
        let before = self.cf_rel;
        copy_range(
            host,
            self.le_old_off,
            out,
            self.le_new_off,
            before,
            &mut buf,
            "host __LINKEDIT (before fixups)",
        )?;
        out.write_all_at(&self.new_cf, self.le_new_off + before)
            .map_err(|e| Error::io("writing the chained-fixups blob", e))?;
        let after_old = before + self.cf_size;
        copy_range(
            host,
            self.le_old_off + after_old,
            out,
            self.le_new_off + before + self.new_cf.len() as u64,
            self.le_old_size - after_old,
            &mut buf,
            "host __LINKEDIT (after fixups)",
        )?;
        Ok(())
    }
}

fn write_piece<W: WriteAt + ?Sized>(
    piece: &Piece,
    out: &mut W,
    dst: u64,
    buf: &mut [u8],
    what: &str,
) -> Result<()> {
    match &piece.data {
        PieceData::Zeros => Ok(()),
        PieceData::Bytes(v) => {
            ensure!(
                v.len() as u64 <= piece.len,
                "{what}: piece bytes exceed its length"
            );
            out.write_all_at(v, dst)
                .map_err(|e| Error::io(what.to_string(), e))
        }
        PieceData::File { path, offset, fill } => {
            let f = File::open(path).map_err(|e| Error::io(path.display().to_string(), e))?;
            ensure!(*fill <= piece.len, "{what}: piece fill exceeds its length");
            copy_range(&f, *offset, out, dst, *fill, buf, what)
        }
        PieceData::Concat(v) => {
            ensure!(
                v.iter().map(|p| p.len).sum::<u64>() <= piece.len,
                "{what}: concatenated pieces exceed its length"
            );
            let mut at = dst;
            for p in v {
                write_piece(p, out, at, buf, what)?;
                at += p.len;
            }
            Ok(())
        }
    }
}

/// The files a piece reads (a concatenation's, recursively).
fn piece_files<'a>(p: &'a Piece, v: &mut Vec<&'a Path>) {
    match &p.data {
        PieceData::File { path, .. } => v.push(path.as_path()),
        PieceData::Concat(c) => c.iter().for_each(|q| piece_files(q, v)),
        PieceData::Zeros | PieceData::Bytes(_) => {}
    }
}

/// Do two paths name the same file (same device and inode)? False when either does not exist.
fn same_file(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (std::fs::metadata(a), std::fs::metadata(b)) {
        (Ok(x), Ok(y)) => x.dev() == y.dev() && x.ino() == y.ino(),
        _ => false,
    }
}

/// The game side of an assembly.
#[derive(Clone, Debug)]
pub enum Game {
    /// `--game <dir> --modules ...`: `<dir>/<name>.patched.bin` + `.fixups.tsv`.
    Dir { dir: PathBuf, modules: Vec<String> },
    /// Explicit per-module files (they need not share a directory).
    Sources(Vec<ModuleSource>),
    /// `--synthetic`: a zero page per section.
    Synthetic { modules: Vec<String> },
}

/// The program's nn::jit image in a game directory ([`Game::Dir`]): built by nxnative's `tools/jit_capture.py` (or `ibuilder_pipeline::jit`) from captures of a
/// Mac run (`DM_JIT_CAPTURE`), beside its `jit.tsv` / `jit.out`, which the engine reads from the serve directory (`DM_JIT_SERVE`).
pub const JIT_IMG: &str = "jit.img";

/// `<dir>/jit/jit.img` (staged by `ibuilder-pipeline::jit`) or `<dir>/jit.img` as the piece of a `__dm<tag>_jit` section
/// (the file, padded with zeros to a 16 KiB multiple), or `None` when neither exists.
pub fn jit_piece(dir: &Path) -> Result<Option<Piece>> {
    for candidate in [dir.join("jit").join(JIT_IMG), dir.join(JIT_IMG)] {
        let path = abspath(&candidate);
        match std::fs::metadata(&path) {
            Ok(m) if m.is_file() => {
                let size = m.len();
                ensure!(size > 0, "{}: the nn::jit image is empty", path.display());
                return Ok(Some(Piece {
                    len: checked_align(size, PG)?,
                    data: PieceData::File {
                        path,
                        offset: 0,
                        fill: size,
                    },
                }));
            }
            Ok(_) => continue,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(Error::io(path.display().to_string(), e)),
        }
    }
    Ok(None)
}

impl Game {
    /// The program's nn::jit image: `<dir>/jit.img` of a [`Game::Dir`] ([`jit_piece`]); never one for the other kinds.
    pub fn jit(&self) -> Result<Option<Piece>> {
        match self {
            Game::Dir { dir, .. } => jit_piece(dir),
            Game::Sources(_) | Game::Synthetic { .. } => Ok(None),
        }
    }

    pub fn pieces(&self) -> Result<Vec<ModulePieces>> {
        match self {
            Game::Dir { dir, modules } => {
                let mut v = modules
                    .iter()
                    .map(|n| ModuleSource::in_dir(dir, n).pieces())
                    .collect::<Result<Vec<_>>>()?;
                // the NROs `dir/nro.tsv` lists (games that load modules at run time: nn::ro::LoadModule)
                v.extend(nro_pack(dir)?);
                Ok(v)
            }
            Game::Sources(v) => v.iter().map(ModuleSource::pieces).collect(),
            Game::Synthetic { modules } => Ok(synthetic_pieces(modules)),
        }
    }
}

/// `assemble.build(host, out, game_dir, modules, synthetic, tag)`: assemble `host` + `game` into the file
/// `out`. Layout and checks come first; the output file is created only once they pass, and a partial file
/// is removed if writing fails.
pub fn assemble_files(host: &Path, out: &Path, game: &Game, tag: &str) -> Result<AssembleReport> {
    let host_file = File::open(host).map_err(|e| Error::io(host.display().to_string(), e))?;
    let modules = game.pieces()?;
    let tags = vec![tag; modules.len()];
    let jits: Vec<(&str, Piece)> = game.jit()?.map(|p| (tag, p)).into_iter().collect();
    assemble_modules_to_file(host, &host_file, out, &modules, &tags, &jits)
}

/// Assemble a multi-program application: `host` + every `(tag, game)` (e.g. `("p0", prog0)`, `("p1", prog1)`, …)
/// into one loadable Mach-O dylib `out` so the engine can switch programs via `DM_EMBED_TAG`.
pub fn assemble_multi_files(
    host: &Path,
    out: &Path,
    programs: &[(&str, Game)],
) -> Result<AssembleReport> {
    let host_file = File::open(host).map_err(|e| Error::io(host.display().to_string(), e))?;
    let mut modules = Vec::new();
    let mut tags = Vec::new();
    let mut jits: Vec<(&str, Piece)> = Vec::new();
    for (tag, game) in programs {
        let pieces = game.pieces()?;
        tags.resize(modules.len() + pieces.len(), *tag);
        modules.extend(pieces);
        jits.extend(game.jit()?.map(|p| (*tag, p)));
    }
    assemble_modules_to_file(host, &host_file, out, &modules, &tags, &jits)
}

fn assemble_modules_to_file(
    host: &Path,
    host_file: &File,
    out: &Path,
    modules: &[ModulePieces],
    tags: &[&str],
    jits: &[(&str, Piece)],
) -> Result<AssembleReport> {
    let plan = Plan::new_with_jits(host_file, modules, tags, jits)?;
    // Python reads every input into memory before it writes, so `out == input` happens to work there. Streaming
    // would truncate the input under our feet: refuse instead.
    let mut inputs: Vec<&Path> = vec![host];
    for m in modules {
        for p in [
            Some(&m.x0),
            Some(&m.w),
            Some(&m.x1),
            m.x2.as_ref(),
            m.arm32_ix.as_ref(),
            m.nro_tab.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            piece_files(p, &mut inputs);
        }
    }
    for (_, p) in jits {
        piece_files(p, &mut inputs);
    }
    for input in inputs {
        if same_file(input, out) {
            return Err(Error::invalid(format!(
                "the output {} is also an input ({}); the assembler streams and would overwrite it",
                out.display(),
                input.display()
            )));
        }
    }
    // A new file, never the old one truncated: the app may still have the previous framework mapped, and rewriting the pages of a mapped, signed image in place
    // gets a process killed when one of them is read again. Written to a sibling temp file and renamed, so `out` is never missing or half-written.
    static TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let seq = TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = {
        let mut os = out.as_os_str().to_os_string();
        os.push(format!(".part.{}.{seq}", std::process::id()));
        std::path::PathBuf::from(os)
    };
    sweep_stale_parts(out);
    let mut out_file = File::create(&tmp).map_err(|e| Error::io(tmp.display().to_string(), e))?;
    if let Err(e) = plan.write(host_file, modules, &mut out_file) {
        drop(out_file);
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = out_file.sync_all() {
        drop(out_file);
        let _ = std::fs::remove_file(&tmp);
        return Err(Error::io(tmp.display().to_string(), e));
    }
    drop(out_file);
    if let Err(e) = std::fs::rename(&tmp, out) {
        let _ = std::fs::remove_file(&tmp);
        return Err(Error::io(out.display().to_string(), e));
    }
    Ok(plan.report)
}

/// Removes `<out>.part.<pid>.<seq>` files a killed earlier process left next to `out` (iOS ends a background build without warning). `out` sits
/// in the framework folder the signer seals, so a stray part would be sealed into it and keep a whole binary's worth of disk. Parts of this
/// process are kept: another assembly of it may be writing one.
fn sweep_stale_parts(out: &Path) {
    let (Some(dir), Some(name)) = (out.parent(), out.file_name()) else {
        return;
    };
    let prefix = format!("{}.part.", name.to_string_lossy());
    let own = format!("{prefix}{}.", std::process::id());
    let Ok(rd) = std::fs::read_dir(if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    }) else {
        return;
    };
    for e in rd.flatten() {
        let n = e.file_name();
        let n = n.to_string_lossy();
        if n.starts_with(&prefix) && !n.starts_with(&own) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

#[cfg(test)]
mod stale_part_tests {
    use super::sweep_stale_parts;

    #[test]
    fn sweep_removes_other_process_parts_only() {
        let dir = std::env::temp_dir().join(format!("macho-sweep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let out = dir.join("gameapp");
        let stale = dir.join("gameapp.part.1.1");
        let own = dir.join(format!("gameapp.part.{}.7", std::process::id()));
        let other = dir.join("Info.plist");
        for p in [&out, &stale, &own, &other] {
            std::fs::write(p, b"x").unwrap();
        }
        sweep_stale_parts(&out);
        assert!(!stale.exists());
        assert!(own.exists() && out.exists() && other.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::MemSink;
    use crate::writer::{
        chained_fixups_blob, dylib_id_command, linkedit_command, load_dylib_command, symtab_command,
    };

    /// A miniature host shaped like the prebuild's output: __TEXT at 0, __DATA_CONST/__DATA placed high,
    /// __LINKEDIT last, with a chained-fixups blob that has `starts_in_image` for the two data segments.
    pub(crate) fn synthetic_host(headerpad_slack: u64) -> Vec<u8> {
        const SG_READ_ONLY: u32 = 0x10;
        let text_size = 0x8000u64;
        let dc_off = 0x8000u64;
        let dd_off = 0xC000u64;
        let le_off = 0x10000u64;
        // __LINKEDIT payload: [cf][exports][funcstarts][symtab 2 nlists][strtab], 8-aligned blobs
        let mut cf = chained_fixups_blob(4);
        // make seg 1 (__DATA_CONST) and seg 2 (__DATA) carry a starts struct each
        // starts_in_image at 32: seg_count(4) + 4 offsets; put two 8-byte structs after it, 8-aligned
        let starts_struct_off = 32 + 4 + 16;
        cf.resize(starts_struct_off + 24, 0xEE);
        cf[36 + 4..36 + 8].copy_from_slice(&(starts_struct_off as u32).to_le_bytes());
        cf[36 + 8..36 + 12].copy_from_slice(&((starts_struct_off + 8) as u32).to_le_bytes());
        // imports_offset / symbols_offset after the structs (counts stay 0)
        let imp = (starts_struct_off + 24) as u32;
        cf[8..12].copy_from_slice(&imp.to_le_bytes());
        cf[12..16].copy_from_slice(&imp.to_le_bytes());
        while !cf.len().is_multiple_of(8) {
            cf.push(0);
        }
        let exports: Vec<u8> = (0..24u8).map(|i| 0x30 + i).collect();
        let fstarts: Vec<u8> = vec![0x10, 0x20, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00];
        let nlists: Vec<u8> = (0..32u8).map(|i| 0x50 + i).collect();
        let strtab: Vec<u8> = b"\0_a\0_b\0\0\0\0\0\0".to_vec();
        let mut le = Vec::new();
        let mut offs = [0u64; 5];
        for (i, blob) in [&cf, &exports, &fstarts, &nlists, &strtab]
            .iter()
            .enumerate()
        {
            offs[i] = le.len() as u64;
            le.extend_from_slice(blob);
            while le.len() % 8 != 0 {
                le.push(0);
            }
        }
        let secs_text = vec![
            Section::plain(
                "__text",
                0x4000,
                0x100,
                0x4000,
                2,
                S_ATTR_PURE_INSTRUCTIONS | S_ATTR_SOME_INSTRUCTIONS,
            ),
            Section::plain("__const", 0x4400, 0x40, 0x4400, 4, S_REGULAR),
        ];
        let segs = [
            Segment {
                name: "__TEXT".into(),
                vmaddr: 0,
                vmsize: text_size,
                fileoff: 0,
                filesize: text_size,
                maxprot: VM_PROT_RX,
                initprot: VM_PROT_RX,
                flags: 0,
                secs: secs_text,
            },
            Segment {
                name: "__DATA_CONST".into(),
                vmaddr: 0x7fff_0000,
                vmsize: 0x4000,
                fileoff: dc_off,
                filesize: 0x4000,
                maxprot: VM_PROT_RW,
                initprot: VM_PROT_RW,
                flags: SG_READ_ONLY,
                secs: vec![Section::plain(
                    "__got",
                    0x7fff_0000,
                    0x20,
                    dc_off as u32,
                    3,
                    6,
                )],
            },
            Segment {
                name: "__DATA".into(),
                vmaddr: 0x8000_0000,
                vmsize: 0x8000,
                fileoff: dd_off,
                filesize: 0x4000,
                maxprot: VM_PROT_RW,
                initprot: VM_PROT_RW,
                flags: 0,
                secs: vec![
                    Section::plain("__data", 0x8000_0000, 0x100, dd_off as u32, 3, S_REGULAR),
                    Section::plain("__bss", 0x8000_4000, 0x4000, 0, 3, 1),
                ],
            },
            Segment {
                name: "__LINKEDIT".into(),
                vmaddr: 0x8000_8000,
                vmsize: 0x4000,
                fileoff: le_off,
                filesize: le.len() as u64,
                maxprot: VM_PROT_R,
                initprot: VM_PROT_R,
                flags: 0,
                secs: vec![],
            },
        ];
        let mut dysym = crate::writer::dysymtab_command(2, 0, 0, 0);
        // a few nonzero table offsets into __LINKEDIT, to check they are re-pointed
        dysym[56..60].copy_from_slice(&((le_off + offs[4]) as u32).to_le_bytes()); // indirectsymoff
        let mut lcs: Vec<Vec<u8>> = Vec::new();
        for s in &segs {
            lcs.push(seg_lc_bytes(s).unwrap());
        }
        lcs.push(dylib_id_command("@rpath/H.framework/H").unwrap());
        lcs.push(
            linkedit_command(LC_DYLD_CHAINED_FIXUPS, le_off + offs[0], cf.len() as u64).unwrap(),
        );
        lcs.push(
            linkedit_command(LC_DYLD_EXPORTS_TRIE, le_off + offs[1], exports.len() as u64).unwrap(),
        );
        lcs.push(
            symtab_command(le_off + offs[3], 2, le_off + offs[4], strtab.len() as u64).unwrap(),
        );
        lcs.push(dysym);
        lcs.push(
            linkedit_command(LC_FUNCTION_STARTS, le_off + offs[2], fstarts.len() as u64).unwrap(),
        );
        lcs.push(load_dylib_command("/usr/lib/libSystem.B.dylib", 0x054F2803, 0x10000).unwrap());
        let sizeofcmds: usize = lcs.iter().map(Vec::len).sum();
        assert!(
            32 + sizeofcmds as u64 + headerpad_slack <= 0x4000,
            "test host layout"
        );
        let mut f = vec![0u8; (le_off as usize) + le.len()];
        for (i, v) in [
            MH_MAGIC_64,
            CPU_TYPE_ARM64,
            0,
            MH_DYLIB,
            lcs.len() as u32,
            sizeofcmds as u32,
            MH_NOUNDEFS | MH_DYLDLINK | MH_TWOLEVEL,
            0,
        ]
        .iter()
        .enumerate()
        {
            f[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
        }
        let mut p = 32;
        for c in &lcs {
            f[p..p + c.len()].copy_from_slice(c);
            p += c.len();
        }
        for (i, b) in f[0x4000..0x8000].iter_mut().enumerate() {
            *b = (i % 251) as u8 ^ 0x5A; // host __TEXT content
        }
        for (i, b) in f[dc_off as usize..dd_off as usize].iter_mut().enumerate() {
            *b = (i % 241) as u8 ^ 0xC0; // __DATA_CONST
        }
        for (i, b) in f[dd_off as usize..le_off as usize].iter_mut().enumerate() {
            *b = (i % 239) as u8 ^ 0xD0; // __DATA
        }
        f[le_off as usize..].copy_from_slice(&le);
        f
    }

    fn pieces3() -> Vec<ModulePieces> {
        let mk = |tag: u8, n: usize| {
            Piece::bytes((0..n).map(|i| tag.wrapping_add((i % 7) as u8)).collect())
        };
        vec![
            ModulePieces {
                name: "main".into(),
                x0: mk(0x10, 0x8000),
                w: mk(0x20, 0x4000),
                x1: mk(0x30, 0x4000),
                x2: None,
                nro_tab: None,
                arm32_ix: None,
            },
            ModulePieces {
                name: "sdk".into(),
                x0: mk(0x40, 0x4000),
                w: mk(0x50, 0x8000),
                x1: mk(0x60, 0x4000),
                x2: None,
                nro_tab: None,
                arm32_ix: None,
            },
        ]
    }

    #[test]
    fn assembled_layout_is_valid() {
        let host = synthetic_host(0x200);
        let mods = pieces3();
        let plan = Plan::new(&host, &mods, "").unwrap();
        let mut out = MemSink::default();
        plan.write(&host, &mods, &mut out).unwrap();
        let out = out.0;
        assert_eq!(out.len() as u64, plan.report().info.size);
        let (hdr, lcs, segs) =
            parse(&out[..32 + u32::from_le_bytes(out[20..24].try_into().unwrap()) as usize])
                .unwrap();
        let names: Vec<&str> = segs.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "__TEXT",
                "__DMmainW",
                "__DMsdkW",
                "__DATA_CONST",
                "__DATA",
                "__LINKEDIT"
            ]
        );
        // __TEXT grew to cover x0 x0 x1 x1 (sections after the host's own two)
        let text = &segs[0];
        let sec_names: Vec<&str> = text.secs.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            sec_names,
            [
                "__text",
                "__const",
                "__dmmainx0",
                "__dmsdkx0",
                "__dmmainx1",
                "__dmsdkx1"
            ]
        );
        assert_eq!(text.filesize, text.vmsize);
        assert_eq!(text.filesize % PG, 0);
        for s in &text.secs[2..] {
            assert_eq!(s.addr % PG, 0);
            assert_eq!(u64::from(s.offset), s.addr, "__TEXT maps identity");
            assert_eq!(s.align, 14);
        }
        // sizes the loader checks (x0 = r16(TEXT_END), x1 = patch area)
        assert_eq!(text.secs[2].size, 0x8000);
        assert_eq!(text.secs[3].size, 0x4000);
        // W segments: rw, file == vm, page-aligned, in the free gap
        for (i, w) in segs[1..3].iter().enumerate() {
            assert_eq!(w.maxprot, 3);
            assert_eq!(w.initprot, 3);
            assert_eq!(w.fileoff, w.vmaddr);
            assert_eq!(w.fileoff % PG, 0);
            assert!(w.vmaddr >= text.vmsize && w.vmaddr + w.vmsize < 0x7fff_0000);
            assert_eq!(w.secs[0].name, "__img");
            assert_eq!(w.secs[0].size, mods[i].w.len);
        }
        // the host's writable segments keep vmaddr, flags and section content, but moved in the file
        let dc = &segs[3];
        assert_eq!(dc.vmaddr, 0x7fff_0000);
        assert_eq!(dc.flags, 0x10, "SG_READ_ONLY must survive");
        assert_eq!(dc.fileoff % PG, 0);
        assert_eq!(
            &out[dc.fileoff as usize..(dc.fileoff + dc.filesize) as usize],
            &host[0x8000..0xC000]
        );
        assert_eq!(u64::from(dc.secs[0].offset), dc.fileoff);
        let dd = &segs[4];
        assert_eq!(
            &out[dd.fileoff as usize..(dd.fileoff + dd.filesize) as usize],
            &host[0xC000..0x10000]
        );
        assert_eq!(dd.secs[1].offset, 0, "__bss stays offset 0");
        // __LINKEDIT is the last file segment and ends at EOF
        let le = &segs[5];
        assert_eq!(le.fileoff + le.filesize, out.len() as u64);
        assert_eq!(le.fileoff % PG, 0);
        // piece bytes landed at their offsets, zero-padded
        let ms = &text.secs;
        assert_eq!(
            &out[ms[2].offset as usize..ms[2].offset as usize + 0x8000],
            match &mods[0].x0.data {
                PieceData::Bytes(v) => v.as_slice(),
                _ => unreachable!(),
            }
        );
        assert_eq!(
            &out[segs[2].fileoff as usize..segs[2].fileoff as usize + 0x8000],
            match &mods[1].w.data {
                PieceData::Bytes(v) => v.as_slice(),
                _ => unreachable!(),
            }
        );
        // host __TEXT content is untouched past the load commands
        assert_eq!(&out[0x4000..0x8000], &host[0x4000..0x8000]);
        // header counts match the rebuilt stream
        assert_eq!(hdr.ncmds as usize, lcs.len());
        assert_eq!(plan.report().info.n_load_commands, lcs.len());
        assert_eq!(
            plan.report().info.game_bytes,
            0x8000 + 0x4000 + 0x4000 + 0x4000
        );
        assert_eq!(plan.report().info.w_bytes, 0x4000 + 0x8000);
    }

    /// What the dyld of iOS 26 does with a framework before it maps its segments (`MachOAnalyzer::hasSwiftOrObjC`): the first `__objc_imageinfo` of a `__DATA*` segment, read at its vm
    /// address in the file as it lies. `None`: past the end of the file, where dyld faults.
    fn early_image_info(file: &[u8]) -> Option<&[u8]> {
        let cmds = u32::from_le_bytes(file[20..24].try_into().unwrap()) as usize;
        let (_, _, segs) = parse(&file[..32 + cmds]).unwrap();
        let s = segs
            .iter()
            .filter(|s| s.name.starts_with("__DATA"))
            .flat_map(|s| &s.secs)
            .find(|s| s.name == IMAGE_INFO_SECTION)
            .expect("the host is Objective-C");
        file.get(s.addr as usize..s.addr as usize + 8)
    }

    /// Pokémon Legends: Arceus on iOS 26: the host's `__objc_imageinfo` lies 800 MB up in memory, and dyld looks for it there in the file (see [`IMAGE_INFO_SEGMENT`]).
    #[test]
    fn the_dyld_of_ios_26_finds_the_image_info_inside_the_file() {
        const INFO: [u8; 8] = [0, 0, 0, 0, 0x40, 0, 0, 0];
        let plain = synthetic_host(0x200);
        let host = with_image_info(plain.clone(), &INFO);
        assert_eq!(
            early_image_info(&host),
            None,
            "the host alone: what crashed"
        );
        let mods = pieces3();
        let plan = Plan::new(&host, &mods, "").unwrap();
        let mut out = MemSink::default();
        plan.write(&host, &mods, &mut out).unwrap();
        assert_eq!(early_image_info(&out.0), Some(&INFO[..]));
        let segs = &plan.report().segments;
        let names: Vec<&str> = segs.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "__TEXT",
                IMAGE_INFO_SEGMENT,
                "__DMmainW",
                "__DMsdkW",
                "__DATA_CONST",
                "__DATA",
                "__LINKEDIT"
            ]
        );
        let (info, text) = (&segs[1], &segs[0]);
        assert_eq!(info.vmaddr, info.fileoff);
        assert_eq!(info.vmaddr, text.vmsize);
        assert_eq!((info.vmsize, info.filesize, info.initprot), (PG, PG, 1));
        // the host's own is where the runtime looks for it, unchanged
        let own = segs[4]
            .secs
            .iter()
            .find(|s| s.name == IMAGE_INFO_SECTION)
            .unwrap();
        assert_eq!(own.addr, 0x7fff_0100);
        assert_eq!(
            &out.0[own.offset as usize..own.offset as usize + 8],
            &INFO[..]
        );
        // the fixups blob counts the page too, and the host's two structs follow their segments
        let cmds = u32::from_le_bytes(out.0[20..24].try_into().unwrap()) as usize;
        let (_, lcs, _) = parse(&out.0[..32 + cmds]).unwrap();
        let cf = lcs
            .iter()
            .find(|l| l.cmd == LC_DYLD_CHAINED_FIXUPS)
            .unwrap();
        let at = rd_u32(&out.0, cf.off + 8).unwrap() as usize;
        let (_, starts) = read_old_starts(&out.0[at..]).unwrap();
        assert_eq!(starts.len(), segs.len());
        for (i, s) in segs.iter().enumerate() {
            assert_eq!(
                starts[i] != 0,
                s.name.starts_with("__DATA") && i != 1,
                "{}",
                s.name
            );
        }
        // a host with no Objective-C gets no page
        let plan = Plan::new(&plain, &mods, "").unwrap();
        assert!(
            plan.report()
                .segments
                .iter()
                .all(|s| s.name != IMAGE_INFO_SEGMENT)
        );
    }

    /// `host` with an `__objc_imageinfo` of `info` 0x100 bytes into its `__DATA_CONST` (in place of the `__got`)
    fn with_image_info(mut host: Vec<u8>, info: &[u8; 8]) -> Vec<u8> {
        let cmds = u32::from_le_bytes(host[20..24].try_into().unwrap()) as usize;
        let at = host[32..32 + cmds]
            .windows(16)
            .position(|w| w == b"__got\0\0\0\0\0\0\0\0\0\0\0")
            .unwrap()
            + 32;
        host[at..at + 16].copy_from_slice(b"__objc_imageinfo");
        host[at + 32..at + 40].copy_from_slice(&0x7fff_0100u64.to_le_bytes());
        host[at + 40..at + 48].copy_from_slice(&8u64.to_le_bytes());
        host[at + 48..at + 52].copy_from_slice(&0x8100u32.to_le_bytes());
        host[at + 64..at + 68].copy_from_slice(&0u32.to_le_bytes()); // flags: a regular section
        host[0x8100..0x8108].copy_from_slice(info);
        host
    }

    /// The host's segment sizes are the file's word (review r2, N3): `align(x + 16383)` and `fileoff + filesize` wrapped in a release build and panicked in a debug one. A size that cannot be inside
    /// the host is refused before any of that arithmetic.
    #[test]
    fn a_host_whose_segment_sizes_overflow_is_refused_not_wrapped() {
        let host = synthetic_host(0x200);
        let sizeofcmds = u32::from_le_bytes(host[20..24].try_into().unwrap()) as usize;
        let (_, lcs, segs) = parse(&host[..32 + sizeofcmds]).unwrap();
        let seg_lc = |name: &str| {
            lcs.iter()
                .filter(|l| l.cmd == LC_SEGMENT_64)
                .zip(&segs)
                .find(|(_, s)| s.name == name)
                .map(|(l, _)| l.off)
                .unwrap()
        };
        for (name, huge) in [
            ("__TEXT", u64::MAX - 0xf),
            ("__TEXT", 1 << 40),
            ("__DATA_CONST", u64::MAX - 0xf),
            ("__DATA", u64::MAX),
            ("__LINKEDIT", u64::MAX - 0xf),
        ] {
            let mut bad = host.clone();
            let at = seg_lc(name) + 48; // filesize
            bad[at..at + 8].copy_from_slice(&huge.to_le_bytes());
            let r = std::panic::catch_unwind(|| Plan::new(&bad, &pieces3(), "").map(|_| ()));
            let r = r.unwrap_or_else(|_| {
                panic!("{name} filesize {huge:#x}: panicked (a debug-build overflow check)")
            });
            let e = r
                .expect_err(&format!(
                    "{name} filesize {huge:#x} cannot be inside a host of {:#x} bytes",
                    host.len()
                ))
                .to_string();
            assert!(
                e.contains("past the end")
                    || e.contains("not the last file segment")
                    || e.contains("extends past"),
                "{name} {huge:#x}: {e}"
            );
        }
    }

    #[test]
    fn every_linkedit_offset_is_repointed() {
        let host = synthetic_host(0x200);
        let mods = pieces3();
        let plan = Plan::new(&host, &mods, "").unwrap();
        let mut out = MemSink::default();
        plan.write(&host, &mods, &mut out).unwrap();
        let out = out.0;
        let (_, hl, hs) = parse(&host[..32 + rd_u32(&host, 20).unwrap() as usize]).unwrap();
        let (_, ol, os) = parse(&out[..32 + rd_u32(&out, 20).unwrap() as usize]).unwrap();
        let old_le = hs.iter().find(|s| s.name == "__LINKEDIT").unwrap();
        let new_le = os.iter().find(|s| s.name == "__LINKEDIT").unwrap();
        let delta = new_le.fileoff - old_le.fileoff;
        let grow = new_le.filesize - old_le.filesize;
        assert_eq!(grow % 8, 0);
        assert_eq!(grow, 8); // two added segments, 4 bytes each, rounded to 8
        let cf_old = hl.iter().find(|l| l.cmd == LC_DYLD_CHAINED_FIXUPS).unwrap();
        let cf_off_old = rd_u32(&host, cf_old.off + 8).unwrap() as u64;
        let cf_size_old = rd_u32(&host, cf_old.off + 12).unwrap() as u64;
        let ob: Vec<&LoadCmd> = hl.iter().filter(|l| l.cmd != LC_SEGMENT_64).collect();
        let nb: Vec<&LoadCmd> = ol.iter().filter(|l| l.cmd != LC_SEGMENT_64).collect();
        assert_eq!(ob.len(), nb.len());
        for (a, b) in ob.iter().zip(nb.iter()) {
            assert_eq!(
                a.cmd, b.cmd,
                "non-segment commands keep their order (LC_LOAD_DYLIB ordinals)"
            );
            // compare every u32 field of the command that points into LINKEDIT
            let fields: &[usize] = match a.cmd {
                LC_SYMTAB => &[8, 16],
                LC_DYSYMTAB => &[32, 40, 48, 56, 64, 72],
                c if LINKEDIT_DATA.contains(&c) => &[8],
                _ => &[],
            };
            for &f in fields {
                let v_old = rd_u32(&host, a.off + f).unwrap() as u64;
                let v_new = rd_u32(&out, b.off + f).unwrap() as u64;
                if v_old == 0 {
                    assert_eq!(v_new, 0);
                } else {
                    let want = v_old + delta + if v_old >= cf_off_old + 52 { grow } else { 0 }; // 52 = insert_at: starts_in_image (32) + count + 4 entries
                    assert_eq!(v_new, want, "cmd {:#x} field {f}", a.cmd);
                }
            }
            if a.cmd == LC_DYLD_CHAINED_FIXUPS {
                assert_eq!(
                    rd_u32(&out, b.off + 12).unwrap() as u64,
                    cf_size_old + grow,
                    "datasize grows"
                );
            }
        }
        // the fixups blob: seg_count 6, DATA_CONST/DATA keep their starts structs (shifted by grow)
        let cf_new = ol.iter().find(|l| l.cmd == LC_DYLD_CHAINED_FIXUPS).unwrap();
        let cf_off = rd_u32(&out, cf_new.off + 8).unwrap() as usize;
        let cf = &out[cf_off..cf_off + (cf_size_old + grow) as usize];
        assert_eq!(rd_u32(cf, 32).unwrap(), 6);
        let arr: Vec<u32> = (0..6).map(|i| rd_u32(cf, 36 + 4 * i).unwrap()).collect();
        // new order: __TEXT, __DMmainW, __DMsdkW, __DATA_CONST, __DATA, __LINKEDIT
        assert_eq!(arr, [0u32, 0, 0, 52 + 8, 60 + 8, 0], "{arr:?}");
        // imports/symbols offsets moved by grow; the structs and trailing bytes are intact
        let old_cf = &host[cf_off_old as usize..(cf_off_old + cf_size_old) as usize];
        assert_eq!(
            rd_u32(cf, 8).unwrap(),
            rd_u32(old_cf, 8).unwrap() + grow as u32
        );
        assert_eq!(
            rd_u32(cf, 12).unwrap(),
            rd_u32(old_cf, 12).unwrap() + grow as u32
        );
        assert_eq!(&cf[(52 + grow as usize)..], &old_cf[52..]);
        // all other LINKEDIT bytes are copied verbatim
        let rest_old =
            &host[(cf_off_old + cf_size_old) as usize..(old_le.fileoff + old_le.filesize) as usize];
        let rest_new_start = cf_off + cf.len();
        assert_eq!(
            &out[rest_new_start..rest_new_start + rest_old.len()],
            rest_old
        );
    }

    #[test]
    fn synthetic_pieces_are_zero_pages_and_tag_prefixes_names() {
        let host = synthetic_host(0x200);
        let names = vec!["main".to_string(), "sdk".to_string()];
        let mods = synthetic_pieces(&names);
        let plan = Plan::new(&host, &mods, "T").unwrap();
        let segs = &plan.report().segments;
        assert_eq!(segs[1].name, "__DMTmainW");
        assert_eq!(segs[0].secs.last().unwrap().name, "__dmTsdkx1");
        let mut out = MemSink::default();
        plan.write(&host, &mods, &mut out).unwrap();
        let t = &segs[0];
        let s = &t.secs[2];
        assert!(
            out.0[s.offset as usize..(s.offset as u64 + s.size) as usize]
                .iter()
                .all(|&b| b == 0)
        );
    }

    /// the blob's `seg_count` is the file's word: a count the blob cannot hold is an error that says so, not a 16 GiB reservation (review finding 4.1)
    #[test]
    fn a_fixups_blob_that_counts_more_segments_than_it_holds_is_an_error() {
        let mods = pieces3();
        let host = synthetic_host(0x200);
        let (_, lcs, _) =
            parse(&host[..32 + u32::from_le_bytes(host[20..24].try_into().unwrap()) as usize])
                .unwrap();
        let cf_lc = lcs
            .iter()
            .find(|l| l.cmd == LC_DYLD_CHAINED_FIXUPS)
            .unwrap();
        let cf_off =
            u32::from_le_bytes(host[cf_lc.off + 8..cf_lc.off + 12].try_into().unwrap()) as usize;
        let starts_off =
            u32::from_le_bytes(host[cf_off + 4..cf_off + 8].try_into().unwrap()) as usize;
        for count in [u32::MAX, 0x4000_0000, 0x1000] {
            let mut bad = host.clone();
            bad[cf_off + starts_off..cf_off + starts_off + 4].copy_from_slice(&count.to_le_bytes());
            let e = Plan::new(&bad, &mods, "")
                .err()
                .unwrap_or_else(|| panic!("count {count:#x} must be refused"));
            assert!(e.to_string().contains("chained-fixups blob counts"), "{e}");
        }
        // the honest blob is unchanged
        assert!(Plan::new(&host, &mods, "").is_ok());
        // and the reader on its own
        assert!(super::read_old_starts(&[0u8; 4]).is_err());
    }

    #[test]
    fn failure_modes_are_errors_not_panics() {
        let mods = pieces3();
        // not a Mach-O
        assert!(Plan::new(&vec![0u8; 64], &mods, "").is_err());
        // a section name longer than 16 bytes (`__dm` + 10-char module + `x0` = 16 is ok, 11 is not)
        let host = synthetic_host(0x200);
        let long = vec![ModulePieces {
            name: "abcdefghijk".into(),
            x0: Piece::zeros(PG),
            w: Piece::zeros(PG),
            x1: Piece::zeros(PG),
            x2: None,
            nro_tab: None,
            arm32_ix: None,
        }];
        assert!(Plan::new(&host, &long, "").is_err());
        let ok10 = vec![ModulePieces {
            name: "abcdefghij".into(),
            x0: Piece::zeros(PG),
            w: Piece::zeros(PG),
            x1: Piece::zeros(PG),
            x2: None,
            nro_tab: None,
            arm32_ix: None,
        }];
        assert!(Plan::new(&host, &ok10, "").is_ok());
        // header slack: add enough segments that the load commands no longer fit before __text (0x4000)
        let many: Vec<ModulePieces> = (0..60)
            .map(|i| ModulePieces {
                name: format!("m{i}"),
                x0: Piece::zeros(PG),
                w: Piece::zeros(PG),
                x1: Piece::zeros(PG),
                x2: None,
                nro_tab: None,
                arm32_ix: None,
            })
            .collect();
        let e = Plan::new(&host, &many, "").err().expect("must not fit");
        assert!(e.to_string().contains("header slack too small"), "{e}");
        // a host whose writable segments are not high is refused
        let mut low = host.clone();
        // __DATA_CONST vmaddr lives in the 2nd segment command: after header(32) + __TEXT cmd (72+2*80)
        let dc_cmd = 32 + 72 + 2 * 80;
        low[dc_cmd + 24..dc_cmd + 32].copy_from_slice(&0x9000u64.to_le_bytes());
        let e = Plan::new(&low, &mods, "").err().expect("low segment");
        assert!(e.to_string().contains("place __DATA_CONST high"), "{e}");
    }

    /// Where the synthetic host's `__DATA_CONST` command keeps its vmaddr and vmsize: after the header (32) and the `__TEXT` command (72 + 2 sections of 80), 24 and 32 bytes into the command.
    const DC_CMD: usize = 32 + 72 + 2 * 80;
    fn with_data_const(mut host: Vec<u8>, vmaddr: u64, vmsize: u64) -> Vec<u8> {
        host[DC_CMD + 24..DC_CMD + 32].copy_from_slice(&vmaddr.to_le_bytes());
        host[DC_CMD + 32..DC_CMD + 40].copy_from_slice(&vmsize.to_le_bytes());
        host
    }

    /// The contract with the host's link line (docs/ENGINE-UPSTREAM-SYNC.md, "__DATA_CONST"): the next engine's host has a 0x14000-byte `__DATA_CONST`, linked at 0x7ffc0000 below `__DATA` at
    /// 0x80000000. The assembler reads the gap from the host: the game goes under 0x7ffc0000, the host's segments keep their addresses, and nothing overlaps.
    #[test]
    fn the_next_hosts_data_const_placement_assembles() {
        let host = with_data_const(synthetic_host(0x200), 0x7ffc_0000, 0x14000);
        let mods = pieces3();
        let plan = Plan::new(&host, &mods, "").expect("the next host's layout is accepted");
        let mut sink = MemSink::default();
        plan.write(&host, &mods, &mut sink).unwrap();
        let (_, _, segs) =
            parse(&sink.0[..32 + u32::from_le_bytes(sink.0[20..24].try_into().unwrap()) as usize])
                .unwrap();
        let dc = segs.iter().find(|s| s.name == "__DATA_CONST").unwrap();
        let dd = segs.iter().find(|s| s.name == "__DATA").unwrap();
        assert_eq!(
            (dc.vmaddr, dc.vmsize),
            (0x7ffc_0000, 0x14000),
            "the host's segment is not moved"
        );
        assert_eq!(dd.vmaddr, 0x8000_0000);
        for w in segs.iter().filter(|s| s.name.starts_with("__DM")) {
            assert!(
                w.vmaddr + w.vmsize <= 0x7ffc_0000,
                "{} ends at {:#x}, under the host's first high segment",
                w.name,
                w.vmaddr + w.vmsize
            );
        }
        assert_eq!(first_vm_overlap(&segs), None);
    }

    /// The failure the next host's first link had: `__DATA_CONST` (0x14000 bytes) at the shipped 0x7fff0000 runs into `__DATA`. The linker catches it for the host; the assembler says it too,
    /// by name, for a host linked some other way.
    #[test]
    fn a_data_const_that_does_not_fit_below_data_is_refused() {
        let host = with_data_const(synthetic_host(0x200), 0x7fff_0000, 0x14000);
        let e = Plan::new(&host, &pieces3(), "").err().expect("overlap");
        let m = e.to_string();
        assert!(
            m.contains("__DATA_CONST") && m.contains("__DATA") && m.contains("overlap"),
            "{m}"
        );
        // one that ends exactly at __DATA is fine: the shipped host's own layout (0x10000 bytes at 0x7fff0000)
        let ok = with_data_const(synthetic_host(0x200), 0x7fff_0000, 0x10000);
        Plan::new(&ok, &pieces3(), "").expect("a __DATA_CONST that ends where __DATA starts");
    }

    /// `__TEXT` itself cannot cross `__DATA_CONST` (the host's PC-relative addressing fixes `__DATA_CONST` / `__DATA`),
    /// while writable `W` segments that exceed `gap_end` overflow cleanly above `__DATA` (before `__LINKEDIT`).
    #[test]
    fn a_game_that_reaches_the_high_segments_is_refused() {
        let host = with_data_const(synthetic_host(0x200), 0x7ffc_0000, 0x14000);
        // __TEXT alone exceeding gap_end is still refused
        let huge_text = vec![ModulePieces {
            name: "main".into(),
            x0: Piece::zeros(0x7ffc_0000),
            w: Piece::zeros(0x4000),
            x1: Piece::zeros(0x4000),
            x2: None,
            nro_tab: None,
            arm32_ix: None,
        }];
        let e = Plan::new(&host, &huge_text, "")
            .err()
            .expect("__TEXT past the gap must be refused");
        assert!(e.to_string().contains("do not fit in the gap"), "{e}");

        // Under-gap writable image stays below __DATA_CONST (unchanged behavior)
        let big_w = |w: u64| {
            vec![ModulePieces {
                name: "main".into(),
                x0: Piece::zeros(0x8000),
                w: Piece::zeros(w),
                x1: Piece::zeros(0x4000),
                x2: None,
                nro_tab: None,
                arm32_ix: None,
            }]
        };
        let under = Plan::new(&host, &big_w(0x7ff0_0000), "")
            .expect("a writable image that still ends under the gap");
        let under_names: Vec<&str> = under
            .report()
            .segments
            .iter()
            .map(|s| s.name.as_str())
            .collect();
        assert_eq!(
            under_names,
            [
                "__TEXT",
                "__DMmainW",
                "__DATA_CONST",
                "__DATA",
                "__LINKEDIT"
            ]
        );

        // Writable image exceeding gap_end overflows cleanly above __DATA
        let over = Plan::new(&host, &big_w(0x7ffc_0000), "")
            .expect("overflow W segment placed above __DATA");
        let over_segs = &over.report().segments;
        let over_names: Vec<&str> = over_segs.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            over_names,
            [
                "__TEXT",
                "__DATA_CONST",
                "__DATA",
                "__DMmainW",
                "__LINKEDIT"
            ]
        );
        assert_eq!(first_vm_overlap(over_segs), None);
        // Host's __DATA_CONST and __DATA keep their exact linked vmaddrs
        assert_eq!(over_segs[1].vmaddr, 0x7ffc_0000);
        assert_eq!(over_segs[2].vmaddr, 0x8000_0000);
        // Overflow __DMmainW starts right after __DATA in VM and before __LINKEDIT
        assert_eq!(over_segs[3].vmaddr, 0x8000_8000);
        assert_eq!(over_segs[4].vmaddr, 0x8000_8000 + 0x7ffc_0000);

        // Under the shipped 0x7fff_0000 host, 0x7ffc_0000 fits inside the gap without overflowing
        let shipped = synthetic_host(0x200);
        let fits = Plan::new(&shipped, &big_w(0x7ffc_0000), "")
            .expect("fits the shipped layout's larger gap");
        let fits_names: Vec<&str> = fits
            .report()
            .segments
            .iter()
            .map(|s| s.name.as_str())
            .collect();
        assert_eq!(
            fits_names,
            [
                "__TEXT",
                "__DMmainW",
                "__DATA_CONST",
                "__DATA",
                "__LINKEDIT"
            ]
        );
    }

    #[test]
    fn large_over_2gb_switch2_binary_places_overflow_w_above_data() {
        let host = synthetic_host(0x200);
        // 1 GiB __TEXT + 1.5 GiB writable image = 2.5 GiB total (> 0x7fff_0000 2 GB ceiling)
        let mods = vec![ModulePieces {
            name: "main".into(),
            x0: Piece::zeros(0x3800_0000),
            w: Piece::zeros(0x6000_0000),
            x1: Piece::zeros(0x0800_0000),
            x2: None,
            nro_tab: None,
            arm32_ix: None,
        }];
        let plan = Plan::new(&host, &mods, "").expect("2.5 GiB binary must assemble cleanly");
        let segs = &plan.report().segments;
        let names: Vec<&str> = segs.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "__TEXT",
                "__DATA_CONST",
                "__DATA",
                "__DMmainW",
                "__LINKEDIT"
            ]
        );
        assert_eq!(first_vm_overlap(segs), None);
        // Strictly ascending vmaddr and fileoff across all segments
        for w in segs.windows(2) {
            assert!(
                w[0].vmaddr + w[0].vmsize <= w[1].vmaddr,
                "vm order: {} ({:#x}+{:#x}) vs {} ({:#x})",
                w[0].name,
                w[0].vmaddr,
                w[0].vmsize,
                w[1].name,
                w[1].vmaddr
            );
            assert!(
                w[0].fileoff + w[0].filesize <= w[1].fileoff,
                "file order: {} ({:#x}+{:#x}) vs {} ({:#x})",
                w[0].name,
                w[0].fileoff,
                w[0].filesize,
                w[1].name,
                w[1].fileoff
            );
        }
        // Host segments kept their linked vmaddrs
        assert_eq!(segs[1].vmaddr, 0x7fff_0000);
        assert_eq!(segs[2].vmaddr, 0x8000_0000);
        // Overflow __DMmainW placed above __DATA in VM and after __DATA in file
        let w = &segs[3];
        assert_eq!(w.vmaddr, 0x8000_8000);
        assert_eq!(w.vmsize, 0x6000_0000);
        assert_eq!(w.secs[0].addr, w.vmaddr);
        assert_eq!(u64::from(w.secs[0].offset), w.fileoff);
        // __LINKEDIT is last in both VM and file, ending at total size
        let le = &segs[4];
        assert_eq!(le.vmaddr, 0xe000_8000);
        assert_eq!(le.fileoff + le.filesize, plan.report().info.size);
        // Chained-fixups seg_count is 5, with __DATA_CONST at index 1 and __DATA at index 2
        assert_eq!(rd_u32(&plan.new_cf, 32).unwrap(), 5);
        let starts: Vec<u32> = (0..5)
            .map(|i| rd_u32(&plan.new_cf, 36 + 4 * i).unwrap())
            .collect();
        assert_eq!(starts[0], 0); // __TEXT
        assert_ne!(starts[1], 0); // __DATA_CONST
        assert_ne!(starts[2], 0); // __DATA
        assert_eq!(starts[3], 0); // __DMmainW
        assert_eq!(starts[4], 0); // __LINKEDIT
    }

    #[test]
    fn large_over_2gb_multi_module_splits_w_across_host_data_and_supports_64bit_vmaddr() {
        let host = synthetic_host(0x200);
        // main fits below __DATA_CONST (w_low); sdk overflows above __DATA (w_high) and pushes __LINKEDIT vmaddr > 4 GiB
        let mods = vec![
            ModulePieces {
                name: "main".into(),
                x0: Piece::zeros(0x2000_0000),
                w: Piece::zeros(0x3000_0000),
                x1: Piece::zeros(0x0400_0000),
                x2: None,
                nro_tab: None,
                arm32_ix: None,
            },
            ModulePieces {
                name: "sdk".into(),
                x0: Piece::zeros(0x0400_0000),
                w: Piece::zeros(0x9000_0000), // 2.25 GiB: overflows gap_end and pushes __LINKEDIT vmaddr past 4 GiB
                x1: Piece::zeros(0x0400_0000),
                x2: None,
                nro_tab: None,
                arm32_ix: None,
            },
        ];
        let plan = Plan::new(&host, &mods, "").expect("multi-module > 2 GiB binary must assemble");
        let segs = &plan.report().segments;
        let names: Vec<&str> = segs.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "__TEXT",
                "__DMmainW",
                "__DATA_CONST",
                "__DATA",
                "__DMsdkW",
                "__LINKEDIT"
            ]
        );
        assert_eq!(first_vm_overlap(segs), None);
        assert!(segs[1].vmaddr + segs[1].vmsize <= 0x7fff_0000);
        assert_eq!(segs[2].vmaddr, 0x7fff_0000);
        assert_eq!(segs[3].vmaddr, 0x8000_0000);
        assert_eq!(segs[4].vmaddr, 0x8000_8000);
        assert_eq!(segs[5].vmaddr, 0x1_1000_8000); // > 4 GiB 64-bit vmaddr
        // File offsets remain < 4 GiB and strictly ascending
        for w in segs.windows(2) {
            assert!(w[0].fileoff + w[0].filesize <= w[1].fileoff);
        }
        // Chained-fixups seg_count = 6; __DATA_CONST at index 2, __DATA at index 3
        assert_eq!(rd_u32(&plan.new_cf, 32).unwrap(), 6);
        let starts: Vec<u32> = (0..6)
            .map(|i| rd_u32(&plan.new_cf, 36 + 4 * i).unwrap())
            .collect();
        assert_eq!(
            (
                starts[0],
                starts[1],
                starts[2] != 0,
                starts[3] != 0,
                starts[4],
                starts[5]
            ),
            (0, 0, true, true, 0, 0)
        );

        // Total file size exceeding 4 GiB (u32 Mach-O section/linkedit offset limit) is cleanly refused
        let too_big_file = vec![ModulePieces {
            name: "main".into(),
            x0: Piece::zeros(0x4000_0000),
            w: Piece::zeros(0xc000_0000),
            x1: Piece::zeros(0x1000_0000),
            x2: None,
            nro_tab: None,
            arm32_ix: None,
        }];
        let err = Plan::new(&host, &too_big_file, "")
            .err()
            .expect("> 4 GiB file offset must return clean error");
        assert!(err.to_string().contains("32-bit field"), "{err}");
    }

    #[test]
    fn write_is_idempotent_and_deterministic() {
        let host = synthetic_host(0x200);
        let mods = pieces3();
        let plan = Plan::new(&host, &mods, "").unwrap();
        let mut a = MemSink::default();
        let mut b = MemSink::default();
        plan.write(&host, &mods, &mut a).unwrap();
        plan.write(&host, &mods, &mut b).unwrap();
        assert_eq!(a.0, b.0);
    }

    #[test]
    fn back_len_x2_section_is_emitted_with_its_bytes() {
        let dir = std::env::temp_dir().join(format!("ibuilder-macho-x2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // 4 pages: x0 (0x0000..0x4000), w (0x4000..0x8000), x1 (0x8000..0xC000), x2 (0xC000..0x10000)
        let mut bin = vec![0u8; 0x10000];
        bin[0x0000..0x4000].fill(0x11);
        bin[0x4000..0x8000].fill(0x22);
        bin[0x8000..0xC000].fill(0x33);
        bin[0xC000..0x10000].fill(0x44);
        std::fs::write(dir.join("main.patched.bin"), &bin).unwrap();
        std::fs::write(
            dir.join("main.fixups.tsv"),
            "# TEXT_END\t0x4000\n# PATCH_OFF\t-0x4000\n# KEY_PAGE_OFF\t0x8000\n# KEY_PAGE_SIZE\t0x4000\n# FILE_IMAGE_LEN\t0x8000\n# BACK_LEN\t0x4000\n",
        )
        .unwrap();

        let pieces = ModuleSource::in_dir(&dir, "main").pieces().unwrap();
        assert_eq!(pieces.x2.as_ref().map(|p| p.len), Some(0x4000));

        let host = synthetic_host(0x200);
        let mods = vec![pieces];
        let plan = Plan::new(&host, &mods, "").unwrap();
        let text = plan
            .report()
            .segments
            .iter()
            .find(|s| s.name == "__TEXT")
            .unwrap();
        let x2_sec = text
            .secs
            .iter()
            .find(|s| s.name == "__dmmainx2")
            .expect("__dmmainx2 section must be emitted when BACK_LEN != 0");
        assert_eq!(x2_sec.size, 0x4000);

        let mut out = MemSink::default();
        plan.write(&host, &mods, &mut out).unwrap();
        let off = x2_sec.offset as usize;
        assert_eq!(&out.0[off..off + 0x4000], &vec![0x44u8; 0x4000][..]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn linkedit_vmsize_grows_to_cover_filesize() {
        // Synthetic host whose __LINKEDIT vmsize is 0x4000 and filesize sits 8 bytes below 0x4000,
        // so growing chained fixups for added __DM*W segments pushes le_size_new past 0x4000.
        let mut host = synthetic_host(0x200);
        let (_, lcs, segs) = parse(&host).unwrap();
        let old_le = segs.iter().find(|s| s.name == "__LINKEDIT").unwrap();
        assert_eq!(old_le.vmsize, 0x4000);
        let le_lc = lcs
            .iter()
            .find(|lc| lc.cmd == LC_SEGMENT_64 && &host[lc.off + 8..lc.off + 18] == b"__LINKEDIT")
            .unwrap();
        let target_filesize = 0x4000u64;
        let extra = (target_filesize - old_le.filesize) as usize;
        host.resize(host.len() + extra, 0);
        // Patch LC_SEGMENT_64.filesize (offset 48 in segment_command_64) in host header.
        let lc_off = le_lc.off;
        host[lc_off + 48..lc_off + 56].copy_from_slice(&target_filesize.to_le_bytes());

        let mods = pieces3();
        let plan = Plan::new(&host, &mods, "").unwrap();
        let le = plan
            .report()
            .segments
            .iter()
            .find(|s| s.name == "__LINKEDIT")
            .unwrap();
        assert!(
            le.filesize > 0x4000,
            "expected __LINKEDIT filesize ({:#x}) to cross page boundary",
            le.filesize
        );
        assert_eq!(le.vmsize, align(le.filesize, PG));
    }

    #[test]
    fn tight_header_padding_fits_when_rebuilt_lcs_fit_before_first_section() {
        let mods = vec![pieces3().remove(0)];
        let mut tight_host = synthetic_host(0);
        let (_, lcs, _) = parse(&tight_host).unwrap();
        let probe_plan = Plan::new(&tight_host, &mods, "").unwrap();
        // Place __TEXT.__text immediately after the rebuilt load commands (+16 bytes),
        // so old_slack = first_sec_off - old_lc_end < new_lc_bytes.len() <= first_sec_off - 32.
        let text_lc = lcs
            .iter()
            .find(|lc| lc.cmd == LC_SEGMENT_64 && &tight_host[lc.off + 8..lc.off + 14] == b"__TEXT")
            .unwrap();
        let tight_first_sec = (32 + probe_plan.new_lc_bytes.len() + 16) as u32;
        // First section_64 starts at text_lc.off + 72; its `offset` field is at +48.
        let sec_off_pos = text_lc.off + 72 + 48;
        tight_host[sec_off_pos..sec_off_pos + 4].copy_from_slice(&tight_first_sec.to_le_bytes());
        let (tight_hdr, _, _) = parse(&tight_host).unwrap();
        let old_slack = tight_hdr.first_sec_off.unwrap() - tight_hdr.lc_end;
        assert!(
            old_slack < probe_plan.new_lc_bytes.len() as u64,
            "test setup must have old_slack ({old_slack}) < new_lc_bytes.len() ({})",
            probe_plan.new_lc_bytes.len()
        );
        let plan = Plan::new(&tight_host, &mods, "")
            .expect("rebuilt load commands fit in [32, first_sec_off)");
        let mut out = MemSink::default();
        plan.write(&tight_host, &mods, &mut out).unwrap();
        let (out_hdr, _, _) = parse(&out.0).unwrap();
        assert_eq!(out_hdr.lc_end, 32 + plan.new_lc_bytes.len() as u64);
        assert!(out_hdr.lc_end <= out_hdr.first_sec_off.unwrap());
    }

    #[test]
    fn arm32_sections_are_embedded_in_text_w_and_data() {
        let host = synthetic_host(0x200);
        let tr_bytes = vec![0xAAu8; 0x4000];
        let w_bytes = vec![0xBBu8; 0x2000];
        let ix_bytes = vec![0xCCu8; 0x100];
        let mods = vec![ModulePieces {
            name: "main".into(),
            x0: Piece::bytes(tr_bytes.clone()),
            w: Piece::bytes(w_bytes.clone()),
            x1: Piece::zeros(0),
            x2: None,
            nro_tab: None,
            arm32_ix: Some(Piece::bytes(ix_bytes.clone())),
        }];
        let plan = Plan::new(&host, &mods, "").expect("arm32 plan must succeed");
        let mut out = MemSink::default();
        plan.write(&host, &mods, &mut out).unwrap();
        let (_, _, segs) = parse(&out.0).unwrap();
        let text = segs.iter().find(|s| s.name == "__TEXT").unwrap();
        let tr_sec = text.secs.iter().find(|s| s.name == "__dmmaintr").unwrap();
        assert_eq!(tr_sec.size, 0x4000);
        assert_eq!(tr_sec.offset as u64 % PG, 0);
        assert_eq!(
            &out.0[tr_sec.offset as usize..tr_sec.offset as usize + 0x4000],
            tr_bytes.as_slice()
        );
        let w_seg = segs.iter().find(|s| s.name == "__DMmainW").unwrap();
        let w_sec = w_seg.secs.iter().find(|s| s.name == "__img").unwrap();
        assert_eq!(w_sec.size, 0x2000);
        assert_eq!(
            &out.0[w_sec.offset as usize..w_sec.offset as usize + 0x2000],
            w_bytes.as_slice()
        );
        let data = segs.iter().find(|s| s.name == "__DATA").unwrap();
        let ix_sec = data.secs.iter().find(|s| s.name == "__dmmainix").unwrap();
        assert_eq!(ix_sec.size, 0x100);
        assert_eq!(
            &out.0[ix_sec.offset as usize..ix_sec.offset as usize + 0x100],
            ix_bytes.as_slice()
        );
        assert!(first_vm_overlap(&segs).is_none());
    }

    #[test]
    fn nros_of_nro_tsv_are_packed_with_their_table() {
        let dir = std::env::temp_dir().join(format!("ibuilder-macho-nro-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // two 3-piece NROs: nro0 one page each, nro1 x0 two pages; byte = 0x10 * NRO + piece
        let fix = "# TEXT_END\t{te}\n# PATCH_OFF\t-0x4000\n# KEY_PAGE_OFF\t{kp}\n# KEY_PAGE_SIZE\t0x4000\n# FILE_IMAGE_LEN\t{fl}\n";
        for (k, x0_pages) in [(0u8, 1usize), (1, 2)] {
            let mut bin = vec![0u8; (x0_pages + 2) * 0x4000];
            let x0 = x0_pages * 0x4000;
            bin[..x0].fill(0x10 * k + 1);
            bin[x0..x0 + 0x4000].fill(0x10 * k + 2);
            bin[x0 + 0x4000..].fill(0x10 * k + 3);
            std::fs::write(dir.join(format!("nro{k}.patched.bin")), &bin).unwrap();
            let t = fix
                .replace("{te}", &format!("{x0:#x}"))
                .replace("{kp}", &format!("{:#x}", x0 + 0x4000))
                .replace("{fl}", &format!("{:#x}", x0 + 0x4000));
            std::fs::write(dir.join(format!("nro{k}.fixups.tsv")), t).unwrap();
        }
        std::fs::write(
            dir.join("nro.tsv"),
            "# name\tsha256\tsize\tnrr\twhere\nnro0\taa\t1\tx.nrr\tloose a\nrefused\tbb\nnro1\tcc\t2\tx.nrr\tloose b\n",
        )
        .unwrap();
        assert_eq!(
            crate::embed::nro_names(&dir).unwrap(),
            vec!["nro0".to_string(), "nro1".to_string()]
        );
        let pack = nro_pack(&dir).unwrap().expect("two NROs");
        assert_eq!(
            (pack.x0.len, pack.w.len, pack.x1.len),
            (0xC000, 0x8000, 0x8000)
        );
        let tab = match &pack.nro_tab.as_ref().unwrap().data {
            PieceData::Bytes(v) => v.clone(),
            _ => unreachable!(),
        };
        assert_eq!(tab.len(), 2 * NRO_ENT_LEN);
        let q = |row: usize, i: usize| {
            let o = row * NRO_ENT_LEN + 32 + i * 8;
            u64::from_le_bytes(tab[o..o + 8].try_into().unwrap())
        };
        assert_eq!(&tab[..5], b"nro0\0");
        assert_eq!(&tab[NRO_ENT_LEN..NRO_ENT_LEN + 5], b"nro1\0");
        assert_eq!(
            (0..6).map(|i| q(0, i)).collect::<Vec<_>>(),
            [0, 0x4000, 0, 0x4000, 0, 0x4000]
        );
        assert_eq!(
            (0..6).map(|i| q(1, i)).collect::<Vec<_>>(),
            [0x4000, 0x8000, 0x4000, 0x4000, 0x4000, 0x4000]
        );

        // the game dir's modules plus the packed NROs, under the engine's fixed `_nro_` names
        let host = synthetic_host(0x200);
        let game = Game::Dir {
            dir: dir.clone(),
            modules: Vec::new(),
        };
        let mods = game.pieces().unwrap();
        assert_eq!(mods.len(), 1);
        let plan = Plan::new(&host, &mods, "").unwrap();
        let mut out = MemSink::default();
        plan.write(&host, &mods, &mut out).unwrap();
        let (_, _, segs) = parse(&out.0).unwrap();
        let text = segs.iter().find(|s| s.name == "__TEXT").unwrap();
        let sec = |name: &str| text.secs.iter().find(|s| s.name == name).unwrap().clone();
        let (x0, x1) = (sec("__dm_nro_x0"), sec("__dm_nro_x1"));
        let at = |off: u32, rel: usize| out.0[off as usize + rel];
        assert_eq!(
            (
                x0.size,
                at(x0.offset, 0),
                at(x0.offset, 0x4000),
                at(x0.offset, 0xBFFF)
            ),
            (0xC000, 0x01, 0x11, 0x11)
        );
        assert_eq!(
            (x1.size, at(x1.offset, 0), at(x1.offset, 0x4000)),
            (0x8000, 0x03, 0x13)
        );
        let w_seg = segs.iter().find(|s| s.name == "__DM_NRO_W").unwrap();
        let w = w_seg.secs.iter().find(|s| s.name == "__img").unwrap();
        assert_eq!(
            (w.size, at(w.offset, 0), at(w.offset, 0x4000)),
            (0x8000, 0x02, 0x12)
        );
        let data = segs.iter().find(|s| s.name == "__DATA").unwrap();
        let t = data.secs.iter().find(|s| s.name == "__dm_nro_tab").unwrap();
        assert_eq!(t.size as usize, tab.len());
        assert_eq!(t.offset % 8, 0);
        assert_eq!(
            &out.0[t.offset as usize..t.offset as usize + tab.len()],
            tab.as_slice()
        );
        assert!(first_vm_overlap(&segs).is_none());

        // no nro.tsv: no pack
        std::fs::remove_file(dir.join("nro.tsv")).unwrap();
        assert!(nro_pack(&dir).unwrap().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn nros_embed_alongside_main_and_sdk_with_headers_and_tab() {
        let dir = std::env::temp_dir().join(format!(
            "ibuilder-macho-main-sdk-nro-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let write_mod = |name: &str, x0_pages: usize, tag: u8| {
            let x0 = x0_pages * 0x4000;
            let mut bin = vec![0u8; (x0_pages + 2) * 0x4000];
            bin[..x0].fill(tag | 0x01);
            bin[x0..x0 + 0x4000].fill(tag | 0x02);
            bin[x0 + 0x4000..].fill(tag | 0x03);
            std::fs::write(dir.join(format!("{name}.patched.bin")), &bin).unwrap();
            let fix = format!(
                "# TEXT_END\t{x0:#x}\n# PATCH_OFF\t-0x4000\n# KEY_PAGE_OFF\t{:#x}\n# KEY_PAGE_SIZE\t0x4000\n# FILE_IMAGE_LEN\t{:#x}\n",
                x0 + 0x4000,
                x0 + 0x4000
            );
            std::fs::write(dir.join(format!("{name}.fixups.tsv")), fix).unwrap();
        };
        write_mod("main", 2, 0x10);
        write_mod("sdk", 1, 0x20);
        write_mod("nro0", 1, 0xA0);
        write_mod("nro1", 2, 0xB0);
        std::fs::write(
            dir.join("nro.tsv"),
            "# name\tsha256\tsize\tnrr\twhere\nnro0\t00\t16384\ta.nrr\tloose a.nro\nnro1\t11\t32768\ta.nrr\tlz4 b.nrolz\n",
        )
        .unwrap();

        let host = synthetic_host(0x200);
        let game = Game::Dir {
            dir: dir.clone(),
            modules: vec!["main".into(), "sdk".into()],
        };
        let mods = game.pieces().unwrap();
        assert_eq!(mods.len(), 3); // main, sdk, _nro_

        // Verify empty tag
        let plan = Plan::new(&host, &mods, "").unwrap();
        let mut out = MemSink::default();
        plan.write(&host, &mods, &mut out).unwrap();
        let (_, lcs, segs) = parse(&out.0).unwrap();
        let seg_names: Vec<&str> = segs.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            seg_names,
            [
                "__TEXT",
                "__DMmainW",
                "__DMsdkW",
                "__DM_NRO_W",
                "__DATA_CONST",
                "__DATA",
                "__LINKEDIT"
            ]
        );
        let text = &segs[0];
        let text_secs: Vec<&str> = text.secs.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            text_secs,
            [
                "__text",
                "__const",
                "__dmmainx0",
                "__dmsdkx0",
                "__dm_nro_x0",
                "__dmmainx1",
                "__dmsdkx1",
                "__dm_nro_x1"
            ]
        );
        let nro_x0 = text.secs.iter().find(|s| s.name == "__dm_nro_x0").unwrap();
        assert_eq!(nro_x0.size, 0xC000);
        assert_eq!(out.0[nro_x0.offset as usize], 0xA1);
        assert_eq!(out.0[nro_x0.offset as usize + 0x4000], 0xB1);

        let nro_w = segs[3].secs.iter().find(|s| s.name == "__img").unwrap();
        assert_eq!(nro_w.size, 0x8000);
        assert_eq!(out.0[nro_w.offset as usize], 0xA2);
        assert_eq!(out.0[nro_w.offset as usize + 0x4000], 0xB2);

        let nro_x1 = text.secs.iter().find(|s| s.name == "__dm_nro_x1").unwrap();
        assert_eq!(nro_x1.size, 0x8000);
        assert_eq!(out.0[nro_x1.offset as usize], 0xA3);
        assert_eq!(out.0[nro_x1.offset as usize + 0x4000], 0xB3);

        let data = segs.iter().find(|s| s.name == "__DATA").unwrap();
        let tab_sec = data.secs.iter().find(|s| s.name == "__dm_nro_tab").unwrap();
        assert_eq!(tab_sec.size as usize, 2 * NRO_ENT_LEN);
        let tab = &out.0[tab_sec.offset as usize..tab_sec.offset as usize + tab_sec.size as usize];
        assert_eq!(&tab[..5], b"nro0\0");
        assert_eq!(&tab[NRO_ENT_LEN..NRO_ENT_LEN + 5], b"nro1\0");
        let entry_u64 = |row: usize, idx: usize| {
            let o = row * NRO_ENT_LEN + 32 + idx * 8;
            u64::from_le_bytes(tab[o..o + 8].try_into().unwrap())
        };
        assert_eq!(
            [0, 1, 2, 3, 4, 5].map(|i| entry_u64(0, i)),
            [0, 0x4000, 0, 0x4000, 0, 0x4000]
        );
        assert_eq!(
            [0, 1, 2, 3, 4, 5].map(|i| entry_u64(1, i)),
            [0x4000, 0x8000, 0x4000, 0x4000, 0x4000, 0x4000]
        );

        // Chained-fixups seg_count updated for all 7 segments
        let cf_lc = lcs
            .iter()
            .find(|l| l.cmd == LC_DYLD_CHAINED_FIXUPS)
            .unwrap();
        let cf_off = rd_u32(&out.0, cf_lc.off + 8).unwrap() as usize;
        assert_eq!(rd_u32(&out.0, cf_off + 32).unwrap(), 7);
        assert!(first_vm_overlap(&segs).is_none());

        // Verify non-empty tag prefixes NRO sections/segment properly
        let tagged = Plan::new(&host, &mods, "G").unwrap();
        let tsegs = &tagged.report().segments;
        assert!(tsegs.iter().any(|s| s.name == "__DMG_NRO_W"));
        let ttext = tsegs.iter().find(|s| s.name == "__TEXT").unwrap();
        assert!(ttext.secs.iter().any(|s| s.name == "__dmG_nro_x0"));
        assert!(ttext.secs.iter().any(|s| s.name == "__dmG_nro_x1"));
        let tdata = tsegs.iter().find(|s| s.name == "__DATA").unwrap();
        assert!(tdata.secs.iter().any(|s| s.name == "__dmG_nro_tab"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn multi_program_tags_embed_distinct_sections_and_segments() {
        let host = synthetic_host(0x2000);
        let p0 = ModulePieces {
            name: "main".into(),
            x0: Piece::bytes(vec![0x11; 0x4000]),
            w: Piece::bytes(vec![0x12; 0x4000]),
            x1: Piece::bytes(vec![0x13; 0x4000]),
            x2: None,
            arm32_ix: None,
            nro_tab: None,
        };
        let p1 = ModulePieces {
            name: "main".into(),
            x0: Piece::bytes(vec![0x21; 0x4000]),
            w: Piece::bytes(vec![0x22; 0x4000]),
            x1: Piece::bytes(vec![0x23; 0x4000]),
            x2: None,
            arm32_ix: None,
            nro_tab: None,
        };
        let mods = vec![p0, p1];
        let plan = Plan::new_with_tags(&host, &mods, &["p0", "p1"]).unwrap();
        let mut out = MemSink::default();
        plan.write(&host, &mods, &mut out).unwrap();
        let (_, _, segs) = parse(&out.0).unwrap();
        assert!(first_vm_overlap(&segs).is_none());
        let text = segs.iter().find(|s| s.name == "__TEXT").unwrap();
        assert!(text.secs.iter().any(|s| s.name == "__dmp0mainx0"));
        assert!(text.secs.iter().any(|s| s.name == "__dmp0mainx1"));
        assert!(text.secs.iter().any(|s| s.name == "__dmp1mainx0"));
        assert!(text.secs.iter().any(|s| s.name == "__dmp1mainx1"));
        assert!(segs.iter().any(|s| s.name == "__DMp0mainW"));
        assert!(segs.iter().any(|s| s.name == "__DMp1mainW"));
    }

    /// The nn::jit image of a game directory (`jit.img`) is laid as `__TEXT,__dm<tag>_jit` after the game's sections, 16 KiB aligned and zero-padded to a
    /// 16 KiB multiple (gen_embed.py `--jit`); a directory without one adds no section, and two images under one tag are refused.
    #[test]
    fn jit_image_of_the_game_dir_is_a_text_section() {
        let dir = std::env::temp_dir().join(format!("ibuilder-macho-jit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let x0 = 0x4000usize;
        let mut bin = vec![0u8; 3 * 0x4000];
        bin[..x0].fill(0x11);
        bin[x0..x0 + 0x4000].fill(0x12);
        bin[x0 + 0x4000..].fill(0x13);
        std::fs::write(dir.join("main.patched.bin"), &bin).unwrap();
        std::fs::write(
            dir.join("main.fixups.tsv"),
            format!(
                "# TEXT_END\t{x0:#x}\n# PATCH_OFF\t-0x4000\n# KEY_PAGE_OFF\t{:#x}\n# KEY_PAGE_SIZE\t0x4000\n# FILE_IMAGE_LEN\t{:#x}\n",
                x0 + 0x4000,
                x0 + 0x4000
            ),
        )
        .unwrap();
        let game = Game::Dir {
            dir: dir.clone(),
            modules: vec!["main".into()],
        };
        assert!(game.jit().unwrap().is_none());
        let host = synthetic_host(0x200);
        let mods = game.pieces().unwrap();
        let plain = Plan::new(&host, &mods, "").unwrap();
        let text = plain
            .report()
            .segments
            .iter()
            .find(|s| s.name == "__TEXT")
            .unwrap();
        assert!(!text.secs.iter().any(|s| s.name.ends_with("_jit")));

        std::fs::write(dir.join(JIT_IMG), vec![0x5Au8; 0x4100]).unwrap();
        let img = game.jit().unwrap().unwrap();
        assert_eq!(img.len, 0x8000);
        for tag in ["", "p1"] {
            let plan = Plan::new_with_jits(&host, &mods, &[tag], &[(tag, img.clone())]).unwrap();
            let mut out = MemSink::default();
            plan.write(&host, &mods, &mut out).unwrap();
            let (_, _, segs) = parse(&out.0).unwrap();
            assert!(first_vm_overlap(&segs).is_none());
            let text = segs.iter().find(|s| s.name == "__TEXT").unwrap();
            let names: Vec<&str> = text.secs.iter().map(|s| s.name.as_str()).collect();
            let jit_name = format!("__dm{tag}_jit");
            assert_eq!(names.last().copied(), Some(jit_name.as_str()));
            let jit = text.secs.last().unwrap();
            assert_eq!(
                (jit.size, jit.offset % 0x4000, jit.addr % 0x4000),
                (0x8000, 0, 0)
            );
            let x1 = text
                .secs
                .iter()
                .find(|s| s.name == format!("__dm{tag}mainx1"))
                .unwrap();
            assert!(u64::from(jit.offset) >= u64::from(x1.offset) + x1.size);
            let at = jit.offset as usize;
            assert!(out.0[at..at + 0x4100].iter().all(|&b| b == 0x5A));
            assert!(out.0[at + 0x4100..at + 0x8000].iter().all(|&b| b == 0));
            assert!(text.vmsize >= jit.addr + jit.size);
        }
        let twice =
            Plan::new_with_jits(&host, &mods, &[""], &[("", img.clone()), ("", img.clone())]);
        assert!(
            twice
                .err()
                .unwrap()
                .to_string()
                .contains("more than one nn::jit image")
        );

        // through the file assembler: the output holds the section, and the image is an input it refuses to overwrite
        let host_path = dir.join("host.dylib");
        std::fs::write(&host_path, &host).unwrap();
        let out_path = dir.join("out.dylib");
        let rep = assemble_files(&host_path, &out_path, &game, "").unwrap();
        let text = rep.segments.iter().find(|s| s.name == "__TEXT").unwrap();
        assert!(text.secs.iter().any(|s| s.name == "__dm_jit"));
        let e = assemble_files(&host_path, &dir.join(JIT_IMG), &game, "").unwrap_err();
        assert!(e.to_string().contains("is also an input"), "{e}");

        // staged layout: <dir>/jit/jit.img (as ibuilder-pipeline::jit stages into flat/jit/)
        std::fs::remove_file(dir.join(JIT_IMG)).unwrap();
        assert!(game.jit().unwrap().is_none());
        std::fs::create_dir_all(dir.join("jit")).unwrap();
        std::fs::write(dir.join("jit").join(JIT_IMG), vec![0xA5u8; 0x4100]).unwrap();
        let rep = assemble_files(&host_path, &out_path, &game, "p1").unwrap();
        let text = rep.segments.iter().find(|s| s.name == "__TEXT").unwrap();
        assert!(text.secs.iter().any(|s| s.name == "__dmp1_jit"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
