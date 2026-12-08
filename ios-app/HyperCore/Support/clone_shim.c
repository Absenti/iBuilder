// clone_shim.c -- the one syscall Swift cannot call directly without the Darwin overlay games.
#include "clone_shim.h"

#include <errno.h>
#include <string.h>
#include <sys/clonefile.h>

int hc_clonefile(const char *src, const char *dst) {
    if (src == NULL || dst == NULL) { return EINVAL; }
    // flags 0: no CLONE_NOFOLLOW / CLONE_NOOWNERCOPY -- a save has no symlinks and keeping the
    // owner is what the app's own copy does.
    if (clonefile(src, dst, 0) == 0) { return 0; }
    return errno;
}

const char *hc_clonefile_error(int err) {
    return strerror(err);
}
