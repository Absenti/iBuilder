// clone_shim.h -- APFS cloning for the save snapshots, from Swift.
//
// `Saves.snapshot` wants a copy of `Documents/games/<TitleID>/save` that costs nothing: on APFS a
// clone shares the extents with the original until one side is written, so a 200 MB save snapshots
// in milliseconds.  CoreFoundation's copyItem always copies the bytes; clonefile(2) is the door.
#ifndef HYPERCORE_CLONE_SHIM_H
#define HYPERCORE_CLONE_SHIM_H

#ifdef __cplusplus
extern "C" {
#endif

/// Clones `src` (a file or a whole directory tree) to `dst`, which must not exist yet.
/// Returns 0 on success, otherwise the errno clonefile(2) reported (ENOTSUP, EXDEV, EEXIST, ...).
int hc_clonefile(const char *src, const char *dst);

/// strerror for an errno value returned by hc_clonefile.  Never NULL for a real errno.
const char *hc_clonefile_error(int err);

#ifdef __cplusplus
}
#endif

#endif /* HYPERCORE_CLONE_SHIM_H */
