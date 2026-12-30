/* hyper_abi.h -- iBuilderNX's single C source of truth between Swift, Rust and C/Obj-C.
 *
 * Blueprint: "HyperCore 2.0 / Gold Master v5", section 4.2.  This header is a copy of the
 * contract that SwiftUI (ios-app/), the Rust core (crates/) and the engine seams compile
 * against; crates/hc-flags/tests/header_sync.rs fails if the two drift apart.
 *
 * Rules
 *   * Plain C.  No C++, no Rust type, no Objective-C.
 *   * Every entry point catches its own errors: nothing throws across a language boundary.
 *   * The engine (vendor/nxnative or the prebuilt host) calls iBuilderNX only through the
 *     three seam tables at the bottom of this file.
 */
#ifndef HYPER_ABI_H
#define HYPER_ABI_H

#include <stdint.h>
#include <stddef.h>
#include <stdbool.h>
#include <sys/types.h>

#define HYPER_ABI_VERSION 1u

/* ---- result codes -------------------------------------------------------------------- */
#define HYPER_OK              0
#define HYPER_E_BAD_ARG     (-1)
#define HYPER_E_BUSY        (-2)
#define HYPER_E_IO          (-3)
#define HYPER_E_UNSUPPORTED (-4)
#define HYPER_E_PANIC       (-99)

/* ---- HyperExperimentalFlags: per-game acceleration, never part of the guaranteed core ----
 * Stored as a u32 in Documents/games/<title id>/hyperflags.tsv ("flags\t<hex>"), one file per
 * game, so switching a flag never touches another game's caches.  0 = the guaranteed core.
 */
typedef enum : uint32_t {
    HYPER_EXP_NONE                  = 0,
    HYPER_EXP_MEMORYLESS_2FRAME     = 1u << 0, /* câblé : DM_NVN_MEMLESS=1, DM_NVN_MS_FUSE=1 */
    HYPER_EXP_METALFX_UPSCALER      = 1u << 1, /* câblé : DM_PRESENT_UPSCALE=metalfx, DM_NVN_MFX_DIRECT=1 */
    HYPER_EXP_SMART_MIP_DROP_8GB    = 1u << 2, /* câblé : DM_NVN_TEX_MIP_SKIP=1 */
    HYPER_EXP_BYPASS_NEURAL_UPSCALE = 1u << 3, /* écarté : DM_UPSCALER est inatteignable dans l'hôte générique (DM_GAME_UPSCALER_N = 0) */
    HYPER_EXP_FUNC_CONST_FOLDING    = 1u << 4, /* écarté : aucun commutateur moteur */
    HYPER_EXP_UMA_ZERO_COPY_64K     = 1u << 5, /* écarté : aucun commutateur moteur */
    HYPER_EXP_VM_REMAP_16K_ONLY     = 1u << 6, /* écarté : aucun commutateur moteur */
    HYPER_EXP_MTL_BINDLESS_TIER2    = 1u << 7, /* écarté 2026-11-28: deux caches de shaders (76 000), aucun gain — voir docs/ENGINE-ACCEL.md §0 */
    HYPER_EXP_NV2MSL_COMPILER       = 1u << 8, /* écarté : aucun décodeur hc-nv2msl dans le dépôt */
    HYPER_EXP_INDIRECT_CMD_BUFFER   = 1u << 9  /* écarté 2026-11-28: MTLDrawIndexedPrimitivesIndirectArguments couvre NVN */
} hyper_experimental_flags_t;

/* The flags that are ON unless the user turns them on: everything else must stay OFF. */
#define HYPER_EXP_DEFAULT 0u

/* ---- the shader bridge (NativeAOT .NET framework, dlopen'ed in Build sessions only) ---- */
#define HYPER_SHADER_BRIDGE_OK              0
#define HYPER_SHADER_BRIDGE_E_ARG         (-1)
#define HYPER_SHADER_BRIDGE_E_EXCEPTION   (-2)
#define HYPER_SHADER_BRIDGE_E_NOT_BUILT   (-3) /* the stub: this build carries no translator */

/* Same contract as ibuilder_tool_fn in crates/ibuilder-ffi/include/ibuilder.h: argv is the
 * tool's command line, program name first ("<jobs.json> <out dir>"); stdout/stderr are
 * malloc()ed NUL-terminated strings or NULL and are released with hyper_shader_bridge_free. */
typedef int (*hyper_shader_bridge_fn)(int argc, const char **argv,
                                      char **out_stdout, char **out_stderr);
void hyper_shader_bridge_free(char *text);
/* "0.1.0+<chain>" when built from a source tree, "stub" in the bootstrap framework. */
const char *hyper_shader_bridge_version(void);

/* ---- seam 1: the file system the engine reads a game through -----------------------------
 * DirectArchive: the guest never sees RomFS.img.  Every read goes through a 64 KiB host bounce
 * buffer (Verrou #19) so a protected guest page is never handed to pread().
 *
 * Bound (engine-patches/0550, crates/ibuilder-ffi/src/direct.rs): the app passes the table that
 * ibuilder_hyper_fs_ops returns to the host's `int dm_romfs_set_fs_ops(const hyper_fs_ops_t *)`
 * before the in-process boot.  The host then mounts a DMROMFS2 image whose `<image>.src` sidecar
 * is DMSRC002 (an NCA RomFS) through it; without a table it refuses such an image (ENOSYS).
 *   romfs_open: `rel_path` is the DMSRC002 sidecar, relative to the Documents root or absolute;
 *       `title_id` is NULL or the 16-hex title expected.  Returns a handle >= 1 and, in
 *       *out_size, the end of the image range the sidecar maps; or a HYPER_E_* (< 0).
 *   romfs_read_safe_bounce: `len` bytes at IMAGE offset `offset` into `guest_buf` (memcpy from a
 *       64 KiB bounce buffer, never a system call on guest memory).  Returns the bytes copied
 *       (fewer only at the end of the mapped range or, for a .nup read in place, of the file `offset`
 *       is in: the caller asks again for the rest) or a HYPER_E_* (< 0).  Thread-safe.
 *       The write into guest_buf: the host prepared the whole range (dm_guest_write_prepare), and the
 *       graphics layer may protect a page of it again at any moment, so the copy may fault; the host's
 *       handler unprotects and records that page and the store runs again.  So an implementation holds
 *       no lock another read needs while it writes guest_buf, and never makes a reference (Rust
 *       `&mut [u8]`) over it: a raw-pointer copy only.  scripts/test-direct-wp.sh checks both.
 *   ro_load_aot_nro_dylib: `sha256` is the 32-byte digest of the NRO the guest loads.  Looks for
 *       `<bundle>/Frameworks/nro_<sha256 hex>.dylib` inside the signed app bundle only (the folder
 *       ibuilder_direct_set_nro_dirs registered; never Documents, which the Files app can write: a
 *       dylib there would be code injection), dlopen()s it once (RTLD_NOW | RTLD_LOCAL) and caches
 *       the handle.  Returns true with *out_dl_handle set, or false with *out_dl_handle = NULL
 *       (no such dylib, no bundle registered, or dlopen failed).
 *   romfs_close: releases a handle (appended in ABI version 1: the table had no close before it
 *       was bound; NULL in a table that cannot close).
 * engine-patches/0550 carries a verbatim copy of this typedef (dm/host/hyper_fs_seam.h);
 * crates/ibuilder-ffi/tests/hyper_fs_seam.rs fails when the two, or the Rust struct, drift apart.
 */
typedef struct {
    int     (*romfs_open)(const char *title_id, const char *rel_path, uint64_t *out_size);
    ssize_t (*romfs_read_safe_bounce)(int handle, uint64_t offset, void *guest_buf, size_t len);
    bool    (*ro_load_aot_nro_dylib)(const uint8_t sha256[32], void **out_dl_handle);
    void    (*romfs_close)(int handle);
} hyper_fs_ops_t;

/* ---- seam 2: Metal hooks the engine calls ----------------------------------------------- */
typedef struct {
    void *(*acquire_pso_archive)(const char *title_id, bool is_bindless, uint32_t chunk_idx);
    void *(*lookup_graphics_pso_async)(uint64_t pso_hash, bool *out_should_skip_draw);
    void *(*lookup_compute_pso_blocking)(uint64_t compute_hash); /* never skipped: culling/physics depend on it */
    void  (*bind_pass_heaps_and_memoryless)(void *encoder, void *pass_desc, uint64_t rt_id, bool was_sampled);
    void  (*present_frame_paced)(void *cmd_buf, void *src_tex, void *drawable);
    void *(*try_alloc_uma_buffer)(void *guest_ptr, size_t len);
} hyper_mtl_hooks_t;

/* ---- seam 3: process lifecycle ---------------------------------------------------------- */
typedef struct {
    size_t   (*probe_safe_guest_va_size)(bool *out_has_eva);
    size_t   (*get_guest_ctx_tsd_byte_offset)(void); /* inline TSD, zero-clobber (NZCV + x0..x15 intact) */
    uint64_t (*scale_cntpct_24m_to_19m2)(uint64_t raw_apple_ticks);
    void     (*on_app_will_resign_active)(void);
    uint32_t (*get_active_experimental_flags)(void);
} hyper_lifecycle_hooks_t;

#endif /* HYPER_ABI_H */
