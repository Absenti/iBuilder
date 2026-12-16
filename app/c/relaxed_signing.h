#ifndef RELAXED_SIGNING_H
#define RELAXED_SIGNING_H

#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

#ifndef CS_OPS_STATUS
#define CS_OPS_STATUS 0
#endif

#ifndef CS_DEBUGGED
#define CS_DEBUGGED 0x10000000U
#endif

/* Pure decision: returns the relaxed signing environment reason ("trollstore", "mac", "jit"),
 * or NULL when iOS enforces normal code-signing validation for frameworks loaded from Documents.
 * Priority: trollstore (_TrollStore marker next to bundle) > mac (isiOSAppOnMac) > jit (CS_DEBUGGED via csops),
 * so permanent environments are not stamped as ephemeral JIT builds when a debugger/JIT is also attached. */
static inline const char *relaxed_signing_env(uint32_t cs_flags, int has_trollstore_marker, int is_ios_on_mac)
{
    if (has_trollstore_marker != 0) return "trollstore";
    if (is_ios_on_mac != 0) return "mac";
    if ((cs_flags & CS_DEBUGGED) != 0) return "jit";
    return NULL;
}

/* Pure path helper: given a bundle path (e.g. "/var/containers/Bundle/Application/<UUID>/App.app"),
 * writes "<parent>/_TrollStore" into out. Returns 0 on success, -1 on invalid input or truncation. */
static inline int trollstore_marker_path(const char *bundle_path, char *out, size_t cap)
{
    if (bundle_path == NULL || out == NULL || cap == 0) return -1;
    out[0] = 0;
    size_t len = strlen(bundle_path);
    while (len > 1 && bundle_path[len - 1] == '/') len--;
    if (len == 0) return -1;
    const char *slash = NULL;
    for (size_t i = len; i > 0; i--) {
        if (bundle_path[i - 1] == '/') {
            slash = bundle_path + (i - 1);
            break;
        }
    }
    if (slash == NULL) return -1;
    size_t parent_len = (size_t) (slash - bundle_path);
    int n;
    if (parent_len == 0) {
        n = snprintf(out, cap, "/_TrollStore");
    } else {
        n = snprintf(out, cap, "%.*s/_TrollStore", (int) parent_len, bundle_path);
    }
    if (n < 0 || (size_t) n >= cap) {
        out[0] = 0;
        return -1;
    }
    return 0;
}

#endif /* RELAXED_SIGNING_H */
