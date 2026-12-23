// clone_shim.h -- APFS cloning for the save snapshots, from Swift.
//
// `Saves.snapshot` wants a copy of `Documents/games/<TitleID>/save` that costs nothing: on APFS a
// clone shares the extents with the original until one side is written, so a 200 MB save snapshots
// in milliseconds.  CoreFoundation's copyItem always copies the bytes; clonefile(2) is the door.
#ifndef HYPERCORE_CLONE_SHIM_H
#define HYPERCORE_CLONE_SHIM_H

#include <stdint.h>
#ifndef __cplusplus
#include <stdatomic.h>
#endif

#ifdef __cplusplus
extern "C" {
#endif

/// Clones `src` (a file or a whole directory tree) to `dst`, which must not exist yet.
/// Returns 0 on success, otherwise the errno clonefile(2) reported (ENOTSUP, EXDEV, EEXIST, ...).
int hc_clonefile(const char *src, const char *dst);

/// strerror for an errno value returned by hc_clonefile.  Never NULL for a real errno.
const char *hc_clonefile_error(int err);

#ifndef __cplusplus
/// Relaxed atomic store/load helpers for FFI cancel/progress pointers shared with Rust AtomicI32/AtomicI64.
static inline void hc_atomic_store_i32(int32_t *p, int32_t v) {
    atomic_store_explicit((_Atomic int32_t *)p, v, memory_order_relaxed);
}

static inline int64_t hc_atomic_load_i64(const int64_t *p) {
    return atomic_load_explicit((const _Atomic int64_t *)p, memory_order_relaxed);
}
#endif

#ifdef __cplusplus
}
#endif

#endif /* HYPERCORE_CLONE_SHIM_H */
