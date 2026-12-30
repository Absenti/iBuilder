# DirectArchive for `.nsp` / `.xci`: the RomFS mounted, not extracted

Blueprint §2.3. A game in `Documents/games/` is played without writing its `RomFS.img` (2.5 to 12 GB): stage 0
writes a **descriptor** of a few hundred bytes and the host reads the game's files out of the container, through
the app, while it runs. Dated 2026-11-28; every number below was measured on this Mac (M1 Pro, 8 cores) with the
real containers, read only.

## Why the `.nup` way (`DMSRC001`) is not enough

`DMSRC001` + `engine-patches/0539` turn a guest read into a `pread` on the container: right for a `.nup`, whose
files are stored raw. An NCA's RomFS is AES-128-CTR encrypted, often LZ4-stored (`CompressionInfo`), may be
sparse, and an update superposes it on its base (CTR-Ex + an indirect tree). All of that is already decoded, and
proven on real files, by `hc-vfs` for the full extraction. So a read goes through `hc-vfs`, not `pread`, and the
host never sees a key.

A `.nup` can also store a file as a zstd frame or as LZ4B blocks, which a `pread` cannot serve. One such file made the
app copy the whole game: 28 GB for a text file of 23 KB (Resident Evil Requiem), 76 GB for 348 LZ4B files (The Witcher 3).
Since 2026-12-26 such an image takes the way below too: a `DMSRC002` sidecar with the flag `0x10`
(`crates/ibuilder-nup/src/romfs_nup.rs`), read by the app with no key. LZ4B files are decoded block by block; zstd files
whole, at their first read, when all of them together are at most 16 MB (else the game is unpacked as before). Measured on
The Witcher 3 (54 GB, 5,674 files, 81.5 GB of data): image and sidecar 0.4 MB, written in 0.07 s, mounted in 3 ms, every
file read through the engine's own `romfs_image.h` with the SHA-256 the container gives, at 790 MB/s on one thread.

## How it is built

```
 stage 0 (app)                                   boot (host, in process)
 ─────────────                                   ───────────────────────
 ibuilder_direct_write(container, update, img)   dm_romfs_set_fs_ops(ibuilder_hyper_fs_ops())   ← the app, before the boot
   hc_vfs::extract::logical_romfs / _merged        hle_fs mount: romfs_image_open(img)
   (same chooser + readers as extract_to)            DMROMFS2 + "<img>.src" magic DMSRC002
   → RomFS tables → DM index (BFS, sorted)           → ops->romfs_open(NULL, "<img>.src", &end)   ┐
   → img: DMROMFS2, header + index, data = hole    ReadFile(handle, off, buf, n)                    │ Rust:
   → img.src: DMSRC002 (paths Documents-relative)    → romfs_image_src_pread                       │ romfs_nca::Mount
                                                     → ops->romfs_read_safe_bounce(h, img off, …) ┘ hc_vfs::direct
```

| piece | file | what |
|---|---|---|
| logical stream | `crates/hc-vfs/src/extract.rs` (appended, nothing above changed) | `Opened`, `logical_romfs`, `logical_merged_romfs`, `LogicalRomFs::read_at`: the exact bytes `extract_to` / `extract_with_update` write, at any offset (`Image`, `Merged`, `choose_program`, `open_merge` reused) |
| random-access reader | `crates/hc-vfs/src/direct.rs` | `DirectRomFs`: N worker threads, each with its own `File` + stream on its stack (the decoders borrow their file and a sparse one is not `Sync`); a shared LRU of decoded blocks (256 KiB × 64), in-flight dedup, read-ahead of 4 blocks on sequential reads; identity check at open; a solid `.ncz` refused (`Error::SolidNcz`) unless allowed, then 1 worker |
| synthetic containers | `crates/hc-vfs/src/testgen.rs` (doc-hidden) | NSP/XCI/NSZ builders: XTS header, key area, CTR, LZ4 `CompressionInfo` (multi-set), CTR-Ex merge pair, NCZ solid and `NCZBLOCK`, RomFS with nested and empty directories |
| descriptor + mount | `crates/ibuilder-nup/src/romfs_nca.rs` | `DMSRC002` encode/decode, the RomFS tree walker (empty dirs included, duplicates/loops/bad names refused), the DM index, `write_descriptor`, `Mount` (re-checks identity + SHA-256 of the RomFS tables), `image_index` |
| tool | `crates/ibuilder-nup/src/bin/romfs-direct.rs` | `write`, `manifest` (per-file SHA-256 of a full extraction), `check` (every file through the mount, compared; `--bench`), `synth` |
| C ABI | `crates/ibuilder-ffi/src/direct.rs`, `include/ibuilder.h` | `ibuilder_direct_set_keys`, `ibuilder_direct_write`, `ibuilder_hyper_fs_ops` (the bound `hyper_fs_ops_t`) |
| contract | `contracts/hyper_abi.h` | seam 1 documented; `romfs_close` appended to `hyper_fs_ops_t` |
| host | `engine-patches/0550-romfs-source-nca.patch` | `dm/host/hyper_fs_seam.h` (verbatim copy of the typedef), the seam slot, `romfs_image_src_load_ops`, the seam branch of `romfs_image_src_pread`, `dm_romfs_set_fs_ops`, ReadFile via `romfs_image_has_src` |
| tests | `crates/hc-vfs/src/direct.rs` (7), `crates/ibuilder-nup/src/romfs_nca.rs` (5), `crates/ibuilder-ffi/tests/hyper_fs_seam.rs` (2), `contracts/tests/romfs_nca_test.c` + `scripts/test-romfs-source-nca.sh`, `contracts/tests/t_direct_wp.c` + `scripts/test-direct-wp.sh` | synthetic: plain, LZ4, merged (one and two containers), NSZ block/solid, identity, eviction under contention; parity header ⇄ patch ⇄ Rust; the C path; the guest copy against the engine's real write tracker and fault handler |

### The image and the sidecar

The image is the DMROMFS1 layout the host already validates, magic `DMROMFS2`, its data region a hole: a file's
image offset is `32 + its offset in the logical RomFS`, so **one segment** maps the whole image
(`[32, 32 + len) → logical [0, len)`). The index is built from the RomFS directory and file tables, children
byte-sorted, breadth-first, empty directories kept.

`<image>.src` (`DMSRC002`, little-endian): header `0x60` (flags merged / LZ4 / solid-ncz, title id, logical length,
RomFS tables window and their SHA-256, counts), four strings (container, update container, programme NCA, update
NCA), then segments `{image offset, length, logical offset, source 0, 0}`. **Paths are relative to Documents**
(`IBUILDER_DOCS_ROOT`, else `$HOME/Documents`, the rule of `DMSRC001`): a container outside it is refused when
writing, an absolute or `..` path when reading. **No key** is in it. A mount refuses a container whose title,
NCA names, flags, length or RomFS tables hash differ from the sidecar's (another version at the same path).

### Refusals (each with its reason in the log)

| case | where | answer |
|---|---|---|
| no `hyper_fs_ops_t` registered | host, `romfs_image_open` | `NULL`, `ENOSYS`, `[RED] … needs the app's file-system seam … dm_romfs_set_fs_ops` |
| sidecar missing | host | `ENOENT`, `[RED] … its sidecar … is missing` |
| the seam refuses (no keys, container changed, tables changed) | Rust → host | `HYPER_E_IO` → `EIO`; the reason on stderr as `[DirectArchive] …` |
| a file of the index past the mapped range | host | `EINVAL` |
| solid `.ncz` | writer and mount | `DirectArchive: … flux zstd continu (solid) : aucun accès aléatoire possible … — extraire RomFS.img` |
| container outside Documents / absolute path in a sidecar | writer / reader | refused, names Documents |

## Measured (real files, every file of the RomFS)

Oracle: `hc-vfs` `extract` (Grizzy, South Park) / `extract_update` with IVFC verification (MK8D) → `RomFS.img`,
`romfsck`, then `romfs-direct manifest` = per-file SHA-256. Direct: `romfs-direct check` (Rust mount) and
`scripts/test-romfs-source-nca.sh` (C ABI + the 0550 host header: `romfs_image_open` → `romfs_image_src_pread`,
CommonCrypto SHA-256). Both compared line by line with the oracle.

| container | RomFS | descriptor (image allocated / sidecar) | files: Rust mount | files: C ABI | sequential (Rust / C) | random 64 KiB, cold, 1 thread / 4 threads |
|---|---|---|---|---|---|---|
| Grizzy `.nsp` (LZ4, 37 714 blocks) | 2 498 038 284 B, 227 files, 9 dirs | 32 KiB (2.50 GB apparent, a hole) / 188 B | **227/227 identical** | **227/227 identical** | 191 MB/s / 144 MB/s | 16.7 MB/s (p50 4.0 ms) / 53 MB/s |
| MK8D SuperXCI (base + v4.0.0, 3647 indirect ranges) | 12 132 167 960 B, 6597 files, 1121 dirs | 368 KiB / 236 B | **6597/6597 identical** | **6597/6597 identical** | 164 MB/s / 116 MB/s | 12.7 MB/s (p50 5.1 ms) / 41 MB/s |
| South Park `.nsz` (solid zstd) | 5 860 106 080 B, 499 files | refused by default; with the opt-in: 48 KiB / 191 B | **499/499 identical** (opt-in) | refused (by design) | 739 MB/s (no AES) | **2.8 s p50 per read**: why it is refused |

Mount time: 0.02–0.07 s (South Park with the opt-in: 4.8 s, the tables sit at the end of the solid stream).
Descriptor writing: 0.02–0.06 s. For comparison, the full extraction took 53 s (Grizzy) and 545 s (MK8D, with the
IVFC check), and writes 2.5 / 12.1 GB.

### Where the time goes

`ibuilder_shadersplit::aes::Aes128` is a byte-wise software AES: **36 MB/s per core** for AES-128-CTR (measured).
Everything above except South Park is bounded by it (Grizzy decrypts 1.32 GB stored for 2.5 GB; MK8D 12 GB).
Both Apple targets have the ARMv8 `aes` feature statically (`rustc --print cfg --target aarch64-apple-ios`):
replacing `Schedule::encrypt_block` with `vaeseq_u8`/`vaesmcq_u8` (one `#[target_feature(enable = "aes")]`
function, one `unsafe` call at the boundary) would lift every NCA read — extraction included — by one to two
orders of magnitude. Not done here: it is outside this change's crates and needs that `unsafe`.
Block size trade-off (Grizzy, measured): 64 KiB blocks give 37 MB/s random but 139 MB/s sequential (LZ4 blocks
straddle cache blocks and are decoded twice); 256 KiB gives the numbers above. The default is 256 KiB.

### Hardware AES (2026-11-28): the bound above is lifted

`ibuilder_shadersplit::aes` now runs on the ARMv8 Cryptography Extension (`AESE`+`AESMC` / `AESD`+`AESIMC`, eight
blocks in flight) wherever the target has `aes` — statically on `aarch64-apple-ios`, `-ios-sim` and `-darwin`; run-time
detection on another aarch64; the table implementation otherwise, or with `IBUILDER_AES_SOFTWARE=1`. The one
`unsafe` is the private module `aes::hw`. `hc-vfs`'s CTR (`ctr::xor_keystream_from`, used by `Ctr`, CTR-Ex and
the sparse reader) makes its keystream 32 blocks per call, XTS a sector per call. Same bytes: every hash below is
equal before (HEAD `ae93d6f`) and after. Measured on the same Mac, the containers in the page cache.

| measure | before | after |
|---|---|---|
| AES-128 one core, microbench (`cargo test --release -p hc-vfs --test aes_throughput -- --ignored --nocapture`) | 141 MB/s encrypt, 297 decrypt (one block per call) | 4.8 GB/s per call, **14.2 GB/s** in batches; CTR 8.4 GB/s, XTS 5.5 GB/s |
| Grizzy `extract` (ExeFS master `cd30ec8c…`, RomFS.img SHA-256 `b4f4ee98…`) | 37.4 s (AES 88 % of the samples) | **3.7 s** (AES 3 %; the rest is LZ4 + `write`) |
| MK8D `extract_update` + IVFC (master `6042bbef…`, ExeFS `f44c32e0…`, RomFS.img `0acb82eb…`) | 583.7 s | **135.4 s** (40 s CPU: now I/O) |
| Grizzy direct: sequential / random 64 KiB 1 thread / 4 threads | 174 / 16.8 / 51.8 MB/s | **577 / 103 / 327 MB/s** |
| MK8D direct: sequential / random 64 KiB 1 thread / 4 threads | 114 / 11.9 / 30.3 MB/s | **842 / 183 / 1055 MB/s** (p50 0.35 ms) |

Every file through the mount: 227/227 and 6597/6597 identical to the manifests. The "36 MB/s" above was the
end-to-end rate (1.32 GB decrypted in 37 s); the cipher alone measured 141 MB/s.

## The chain reads the image too: one reader for stage 0 and stage 3

The host is not the only reader of `RomFS.img`: the profile lists every file (size, first 32 bytes), the shader split and its
probe scan the game's files, and the GL/Vulkan layer (`ibuilder-glvk`) walks them. They all go through **one** reader,
`ibuilder_shadersplit::image` (the crate every one of them already used, or now depends on):

```
 stage 0 / stage 3 (cli adapter, with the run's config)            every reader of a RomFS image in the chain
 ─────────────────────────────────────────────────────            ───────────────────────────────────────────
 adapters::prepare_romfs(romfs, view)                              ImageFile::open(img)   (split, probe, glvk walk)
   ibuilder_nup::image_data::register(img, keys)                   profile romfs::Image::open(img)
     <img>.src DMSRC001 → NupExtents  (pread on the .nup's extents)   DMROMFS1 → pread on the image file
     <img>.src DMSRC002 → NcaMount    (romfs_nca::Mount, keys=)       DMROMFS2 → image_data(img) (the registered ReadAt)
   ibuilder_shadersplit::image::register_image_data(img, data)             none → refused by name, never zeros
```

* `source::ReadAt` is the `pread` the readers take (`FileSource` holds one: a `File`, or the registered data); `image::is_image`
  is true for `DMROMFS1` and `DMROMFS2`, so a descriptor is a tree, never "a file that is not an image" (glvk took it for main).
* A registration is tied to the image **file** (device, inode, length, mtime): an image written again needs a new one, so a
  reader can never serve another build's container.
* `image_data::open` refuses before handing a reader out: a missing sidecar, one that is neither format, a `.nup` shorter than
  an extent it names, an index entry outside the mapped range, a `DMSRC002` without keys. A read that starts in no mapped range
  is an `io::Error`. The image is then not registered and every reader refuses it (`image::unregistered`: "a hole is never
  read as zeros").
* Who registers: the profile adapter (stage 0) and `ShaderBackend::prepare_romfs` (a default method of the pipeline trait),
  which stage 3 calls before the split and the layer, and the verdicts before a probe. A stage 3 that resumes in a later
  process (stage 1 and the profile skipped) therefore registers again. The split's former stop "refuses a descriptor by name"
  is gone; the profile no longer swaps the image for `romfs_manifest.tsv` (stage 1 still writes it as its proof that the
  descriptor serves every file).

## The full image (no DirectArchive): DMROMFS1, the descriptor's layout

Without `IBUILDER_ROMFS_SOURCE` (or when DirectArchive is refused), stage 1 for a `.nsp`/`.xci` used to keep `hc-vfs`'s
`RomFS.img`: the **raw Nintendo RomFS**, which no reader of the chain and not the host takes (the profile read 2.5 GB of it as
a text manifest, 5.3 GB RSS, and failed). The C# app's `nx_extract --romfs-image` wrote a `DMROMFS1` (header, files packed
breadth-first, index). Now `romfs_nca::write_image` writes the `DMROMFS1` of the **descriptor's layout**: the same
`DmLayout` (tables, tree, index) as `write_descriptor`, every file at `32 + its offset in the logical RomFS`, and the data
region filled with the logical stream itself (read through `hc_vfs::direct`, several decoding threads, 1 MiB chunks copied to
their offsets, never in memory; `.part` then rename). `hc-vfs` extracts the ExeFS and the control data only
(`Options::without_romfs`, which existed).

Why this layout and not `nx_extract`'s packing: one index builder for both paths (no second walker), and a full image and a
descriptor of the same container list **the same files at the same offsets** — stage 3 sees the same `(path, offset, length,
bytes)` either way, so its outputs cannot differ by construction. The cost is the Nintendo RomFS header and tables (a few MB,
unlisted) left in the data region. Converting the profile and the split to read a Nintendo RomFS instead was the other option:
two more readers, and the host would still need a `DMROMFS1` to boot.

A `.nsz` whose programme is **one zstd stream** is always refused by DirectArchive, so stage 1 writes its image in full (the
app first re-cuts such a file in blocks when it sits in its games folder, `hc_vfs::repack`: this is what is left, a file opened
in place, or built before the re-cut). The stream only reads forward, the RomFS keeps its tables at its end and the ExeFS sits
behind it: two readers decoded it four times and copied the game twice to a temporary file (`ncz::Spill`) before the image.
`romfs_nca::write_image_in_order` writes the data first, in the stream's order and at its final place, reads the tables back
from the image's `.part`, and leaves the container open for the ExeFS (`extract::extract_opened_with`), whose few MB are the
only thing kept on the side (`Ncz::keep_except`). Same bytes, measured on an M1 Pro (2026-12-23), stage 1 without the profile:

| `.nsz` (one stream) | before | after | written besides the image, before / after |
|---|---|---|---|
| Plants vs Zombies, 5.35 GB | 48.2 s | 10.8 s | 13.5 GB / 90 MB |
| Mario Kart 8 Deluxe, 4.91 GB | 38.0 s | 9.7 s | 14.5 GB / 30 MB |
| Mortal Kombat 11, 5.95 GB | 26.0 s | 6.2 s | 14.0 GB / 84 MB |

A base merged with an update, a sparse or an LZ4-stored RomFS keep the readers of before: their image is not a run of the stream.

### Measured: the whole CLI chain, three ways (2026-11-28, M1 Pro, machine shared with another build)

`ibuilder --nsp grizzy.nsp --keys prod.keys --shaders --shader-chain 6c53446391cc` (the container an APFS clone under
`IBUILDER_DOCS_ROOT`), stage 1 → profile → rewrite → split → build → assemble → ad hoc sign, every run cold (own shader cache):

| run | stage 1 | RomFS.img | split | build | total | peak footprint | stage 3 output |
|---|---|---|---|---|---|---|---|
| (a) `IBUILDER_ROMFS_SOURCE=1`: DMROMFS2 + DMSRC002 | 3.7 s | 2 498 048 341 B apparent, 32 KiB allocated, sidecar 188 B | 29.2 s (21 990 shaders, decoded through the mount) | 168 s | 216 s | 420 MB | library 1 733 356 244 B, 56 885 members |
| (b) full: DMROMFS1 (`write_image`, 8 threads) | 11.1 s (image in 7.9 s; `hc-vfs` extract took 53 s) | 2 498 048 341 B | 0.8 s (21 990, page cache) | 134 s | 152 s | 397 MB | same |
| (c) DMSRC001 over (b)'s image (every file one raw extent of a "container") | — (`--exefs`/`--romfs`) | 64 KiB allocated, sidecar 5 485 B | 1.2 s (21 990, `pread`) | 289 s (loaded machine) | 298 s | 409 MB | same |

* (b)'s data region (bytes `32 .. 32 + 2 498 038 284`) has the SHA-256 of `hc-vfs`'s raw `RomFS.img` (`b4f4ee98…5d39`); its
  index and its header past the magic are byte-identical to (a)'s descriptor (`d7511b1d…`, `72580649…`).
* Libraries, `libdiff` (a)↔(b) and (b)↔(c): 56 885 members, 56 883 byte-identical, 2 differing only in their build-time
  line (`c1_full.tsv`, `cb_extent.tsv`), 0 different. `shader_map.tsv`, `shader_pairs.tsv`, `shader_facts.tsv`,
  `pso_*.tsv` and the rewrite byte-identical; the signed `DmGameProbe` (194 209 392 B) has the same SHA-256 in all three
  (`f7d8f54b…`); `codesign --verify --strict` passes; each run wrote its framework stamp (`gameapp.framework`).
* What DirectArchive costs in stage 3: the split decodes what it reads (software AES-CTR + LZ4, `hc_vfs::direct`), 29 s
  here against 1 s from a full image in the page cache.
* MK8D SuperXCI, `--update` the same file, `IBUILDER_ROMFS_SOURCE=1` (merged DMSRC002, 6 597 files, 12 132 167 960 B
  of RomFS, image 368 KiB allocated): stage 1 14.1 s, split **800 s** (29 650 shaders: the merged 12 GB read through the
  mount on a loaded machine), build 634 s, rc 0, library 2 677 932 034 B, framework assembled, signed, stamped; peak
  footprint 846 MB, in the split. Not compared with a full MK8D run (12 GB more on disk); the hardware AES of the
  "Where the time goes" note is what that split time is waiting on.
* A real `.nup` (Fast Fusion, 3.6 GB) has zstd-stored files, so `IBUILDER_ROMFS_SOURCE=1` fell back to the full pack
  there, chain rc 0 (since 2026-12-26 only when they are more than 16 MB together); DMSRC001 is covered by (c) and by
  `image_data::tests`.

## The guest write under the graphics write tracker (2026-11-28)

The seam writes guest memory: `romfs_read_safe_bounce` copies each 64 KiB bounce into `guest_buf`, and the graphics layer
may protect a page of it `PROT_READ` again at any moment (`dm/gfx/nvn/nvn_dirty.c` sees the game's CPU writes to NVN pools
that way). An external review asked three questions. Each is answered from the code (engine lines: `target/host-work/engine`
after `scripts/build-host.sh`, the shipped tree plus `engine-patches/`) and by a test on the real tracker. **None is a bug
here: nothing in the engine or in `hyper_fs_ops_t` changed.**

| | the risk | the code | verdict |
|---|---|---|---|
| A | the fault handler claims guest code's stores only: a write fault at a tracked address from `_platform_memmove` called by Rust would crash | `crash.c:162-167` (`on_crash`): for SIGSEGV and SIGBUS, `is_write` is ESR.WnR, then every page-fault hook gets `si_addr`; no PC test. Installed for both with `SA_SIGINFO\|SA_ONSTACK` (`crash.c:256-270`), at every boot (`main.c:115`). `nvn_dirty.c:231-244` (`on_fault`) ignores the context (`(void)uc`) and claims a write inside any live range (`release_page`, or the page already writable, or a protection change in flight) | holds. Every fault the test provokes is at `_platform_memmove+0x4c` (libsystem_platform), called from `ibuilder_ffi::direct::romfs_read_safe_bounce+0x19c`; all are claimed |
| B | the re-protect is `mprotect(PROT_READ)`, then `dirty = 0`: a fault between the two leaves the page writable and clean, and later writes are lost | there is no dirty bit to clear. "Written" is `gen[page] > stamp` (`nvn_dirty.c:486-495`); every uploader takes its stamp **first**, then protects, then reads (`nvn_mtl.m:5218-5219`, `5339-5340`, `4266`, `6034-6037`, `10657`, `10755`; `hle_nvn.c:461`, `478-479`, `543-544`). The protect takes each page NONE→BUSY by CAS, `mprotect`s, then stores PROT (`nvn_dirty.c:422-442`); the handler takes PROT→BUSY, `mprotect`s it writable, stores a new generation, then NONE (`:200-220`). BUSY is the signal-safe lock both sides use (CAS and a bounded `sched_yield` wait, `:66-77`); neither publishes a state before its `mprotect` has landed | the safe order: a store lands before the protect (the read after it sees it) or faults after it (a generation above the stamp). One degraded case, logged `[RED]`: a page left BUSY for over 2 s is skipped (`:71-72`) |
| C | Rust keeps a lock of the `hc_vfs::direct` cache across the guest copy (a SIGBUS there stalls every reader), or makes a `&mut [u8]` over guest memory (undefined behaviour) | `ibuilder-ffi/src/direct.rs`: `mount()` clones the `Arc<Mount>` and releases MOUNTS in the same statement (`:70-72`); `read_image_at` (`:162`) decodes into the thread's own bounce, host memory, and returns, `hc_vfs::direct::read_at` having released the cache lock (`hc-vfs/src/direct.rs:547`, `:558`) and the read-ahead one (`:493`); the guest copy (`:175`) is `ptr::copy_nonoverlapping` to a raw `*mut u8`, no reference | holds: no lock, no reference. The copy stays in Rust. With the copy stopped inside the handler, another read through the same mount completes: 64 of 64 probes |

One condition is outside the engine: the handler is the host's only while it is the installed one. The app installs a
logger for SIGBUS / SIGSEGV with `signal()` at the start of every chain run (`ibuilder-ffi/src/lib.rs:632` →
`ibuilder-pipeline/src/sys/signals.rs` `install_signal_logger`); the boot's `crash_install` (`main.c:115`) replaces it, so
while a game runs the host's handler is in place, and HyperCore's `ChainRunner` refuses a second run while one is going
(`guard !running`). A logger installed during a game would make the first tracked write, the seam's or any guest store's,
kill the process. Not changed here (`ibuilder-pipeline` is outside this change): `install_signal_logger` taking only a
signal still at `SIG_DFL` would make the order not matter.

### The test: `t_direct_wp` (`contracts/tests/t_direct_wp.c`, `scripts/test-direct-wp.sh`)

It is built against the patched tree: it `#include`s `dm/gfx/nvn/nvn_dirty.c` (as the engine's own `t_dirty_race.c` does, to
read the page states), links `dm/host/crash.c` and calls `crash_install`, and reads through 0550's `romfs_image_src_pread`
and `ibuilder_hyper_fs_ops()` of `libibuilder_ffi.a`. The source is `romfs-direct synth`'s `.nsp` (LZ4-stored RomFS,
`/a/big.bin` 700 000 bytes), checked against its full extraction. No game, no key of a console. Three threads:

* **R**, a game thread's ReadFile (`hle_fs.c:1141-1143`): `dm_guest_write_prepare(dst, n)`, then the seam read, into a
  256 KiB, 16 KiB-aligned buffer registered with `nvn_dirty_add_range` (a memory pool). Passes of random chunking (1 B to
  256 KiB requests, unaligned, in order or shuffled) of a random 256 KiB window of the file; after each pass the buffer must
  be that window; the last pass is a known window.
* **G**, the uploader: over and over, for groups of 1, 4 or 16 pages, a page never read or written since its stamp is
  taken again the engine's way (stamp, `nvn_dirty_protect`, read into G's copy). After each look, for every page: state
  NONE (writable) needs a write recorded since the stamp; writable in the kernel is never state PROT. After R ends, a
  final pass.
* **O**, another game thread: 64 KiB reads through the same mount into host memory, checked. With `T_DIRECT_WP_PROBE=1`,
  at R's first 64 faults the handler (R stopped inside the seam's copy) asks O for one read and waits for it, up to 1 s.

Required: no crash; every pass's buffer and the final one byte-exact; G's copy after the final pass byte-exact (a write the
tracker lost is a page G never takes again); no page writable with no write recorded, during the run and at the end;
faults happened and every one was claimed; in the probe run, every probe served while R was in the handler.

Measured on this Mac (M1 Pro, `getpagesize()` 16 KiB; the machine shared with a `cargo test --workspace` for part of it):

| run | result |
|---|---|
| 500 ms, 20 times | 20/20 passed; 1 056 to 25 332 faults per run (79 233 in all), every one claimed, 0 invariant breaks, 0 stale pages |
| 10 s soak, 20 times | 20/20 passed; 41 804 to 533 934 faults per run (3 447 888 in all), every one claimed; 276 660 to 396 265 looks per run, 0 invariant breaks; 0 stale pages |
| probe (1 s) | 64/64 reads through the mount served while the faulting copy was in the handler, the longest wait 0.05 to 0.52 ms |
| peak stack of R | about 2 KiB for a ReadFile through the seam (cache hit; the handler runs on the alternate stack) |

Each mutation (`MUTANTS=1`) must fail, and does:

| mutation | what it models | caught by |
|---|---|---|
| `stamp-after-protect` (no pause) | B: G protects, then takes its stamp ("mprotect, then dirty = 0") | the invariant, at once: pages in state NONE with no write recorded (4 276 to 7 671 looks) |
| `stamp-after-protect`, 20 µs pause between the two (a preemption) | the same, its window widened | the invariant, the final check (16 of 16 pages stale) and the end state (16 pages writable, none recorded) |
| `guest-pc-only` | A: the hook declines a fault whose PC is not guest code | a crash: `[dm] CRASH sig=10 … pc=_platform_memmove+0x4c lr=…romfs_read_safe_bounce+0x19c` |
| `copy-under-lock` | C: the seam's read wrapped in one mutex every reader takes | the probe: 0 of 1 served, timed out at 1 s |

## What is not verified

* On a device: nothing of this ran on an iPhone. The host dylib with 0550 builds (`scripts/build-host.sh device`,
  78/78, exports 3331 → 3363, `dm_romfs_set_fs_ops` and `dm_romfs_fs_ops` added) and `libibuilder_ffi.a` builds for
  both iOS targets with the three new symbols; no game booted through it.
* The fault path of a guest write is exercised on the Mac only (`scripts/test-direct-wp.sh`, the engine's own
  `crash.c` and `nvn_dirty.c`, the uploader protocol of `nvn_mtl.m` replayed, not `nvn_mtl.m` itself). On an iPhone: the
  device's `_platform_memmove` (another instruction mix), the app's signal logger against the boot's `crash_install`
  (above), a game thread's real stack.
* Sparse bases (Jack Move, Last Stop): they read through the same `Image`/`Merged` code (merge only, as
  `extract_with_update`), not run through the mount here.
* `NCZBLOCK` `.nsz`: synthetic only, as for the extraction.

## What remains for the app

Done since (commit `d8abb66` and this change): the seam registered at the boot (`boot.rs` `FS_OPS`), the keys loaded by
the app, stage 1 writing the descriptor (`RustNsp::extract_nsp`), `ChainRunner` writing `nsp=`/`keys=`, `build-host.sh`
requiring `dm_romfs_set_fs_ops`, stage 0 and stage 3 reading the image through its sidecar, the full image as `DMROMFS1`.

1. **A boot on a device.** Everything above the host stops at the Mac: no DirectArchive game (DMSRC001 or DMSRC002) has
   been booted on an iPhone through `0539` / `0550`.
2. In the app, stage 3 reads a `DMSRC002` image with the keys of the config's `keys=` (`ChainRunner` writes it); a
   chain config without `keys=` falls back to `IBUILDER_PROD_KEYS` / `~/.switch/prod.keys` like stage 1, which an iOS
   sandbox does not have — the stage then stops by name.

## Reproduce

```bash
cargo test --release -p hc-vfs --lib direct && cargo test --release -p ibuilder-nup --lib romfs_nca
cargo test --release -p ibuilder-nup --lib image_data && cargo test --release -p ibuilder-shadersplit --lib image::tests
IBUILDER_DOCS_ROOT=<Documents> IBUILDER_ROMFS_SOURCE=1 target/release/ibuilder --nsp <Documents>/games/game.nsp --keys prod.keys --out <Documents>/a \
  --bundle <engine> --host <host dylib> --shaders --shader-chain <chain> --engine <engine>      # (a); without the variable: (b)
target/release/libdiff <Documents>/a/shaders/<tid>/b-<chain>.img <Documents>/b/shaders/<tid>/b-<chain>.img --ignore-first-line c1_full.tsv --ignore-first-line cb_extent.tsv
cargo test --release -p ibuilder-ffi --test hyper_fs_seam
scripts/build-host.sh device && scripts/test-romfs-source.sh
RUNS=20 SOAK_RUNS=20 MUTANTS=1 scripts/test-direct-wp.sh           # the guest copy against the real write tracker
scripts/test-romfs-source-nca.sh                                   # synthetic; real ones:
target/release/extract game.nsp prod.keys /tmp/ex && target/release/romfs-direct manifest /tmp/ex/RomFS.img > want.tsv
scripts/test-romfs-source-nca.sh <Documents> prod.keys games/game.nsp=want.tsv games/sx.xci+games/sx.xci=want-sx.tsv
target/release/romfs-direct write <Documents> games/game.nsp prod.keys <Documents>/extract/RomFS.img
target/release/romfs-direct check <Documents> <Documents>/extract/RomFS.img prod.keys --manifest want.tsv --bench 1000
```
