#ifndef HOST_PROFILE_H
#define HOST_PROFILE_H

/* Pure helpers of the device signing path (gameapp_shim_rust.c): where the provisioning profile of the process is, and what the kernel's entitlements
 * blob holds. Under LiveContainer the main bundle is the guest's, which has no embedded.mobileprovision; the profile iOS checks is the one beside the
 * executable the kernel started. */
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

#ifndef CS_OPS_ENTITLEMENTS_BLOB
#define CS_OPS_ENTITLEMENTS_BLOB 7
#endif

/* "<dir>/Exe" -> "<dir>/embedded.mobileprovision". 0, or -1 (no folder, or it does not fit: out is then ""). */
static inline int host_profile_path(const char *exe_path, char *out, size_t cap)
{
    if (out == NULL || cap == 0) return -1;
    out[0] = 0;
    const char *slash = exe_path ? strrchr(exe_path, '/') : NULL;
    if (slash == NULL) return -1;
    int n = snprintf(out, cap, "%.*s/embedded.mobileprovision", (int) (slash - exe_path), exe_path);
    if (n < 0 || (size_t) n >= cap) { out[0] = 0; return -1; }
    return 0;
}

/* csops(CS_OPS_ENTITLEMENTS_BLOB) answers a blob: magic 0xfade7171, total length (both big-endian), then the XML plist. Returns the XML inside buf and
 * its length, or NULL when there is none or the blob is cut. */
static inline const uint8_t *entitlements_blob_xml(const uint8_t *buf, size_t size, size_t *xml_len)
{
    if (xml_len) *xml_len = 0;
    if (buf == NULL || xml_len == NULL || size <= 8) return NULL;
    uint32_t magic = (uint32_t) buf[0] << 24 | (uint32_t) buf[1] << 16 | (uint32_t) buf[2] << 8 | buf[3];
    uint32_t total = (uint32_t) buf[4] << 24 | (uint32_t) buf[5] << 16 | (uint32_t) buf[6] << 8 | buf[7];
    if (magic != 0xfade7171U || total <= 8 || total > size) return NULL;
    size_t n = total - 8;
    while (n > 0 && buf[8 + n - 1] == 0) n--;
    if (n == 0) return NULL;
    *xml_len = n;
    return buf + 8;
}

/* The XML plist inside a .mobileprovision (a CMS envelope around plain text), or NULL. */
static inline const uint8_t *profile_xml(const uint8_t *prov, size_t size, size_t *xml_len)
{
    static const char head[] = "<?xml", tail[] = "</plist>";
    if (xml_len) *xml_len = 0;
    if (prov == NULL || xml_len == NULL) return NULL;
    const uint8_t *start = NULL;
    for (size_t i = 0; i + sizeof tail - 1 <= size; i++) {
        if (start == NULL && memcmp(prov + i, head, sizeof head - 1) == 0) start = prov + i;
        if (start != NULL && memcmp(prov + i, tail, sizeof tail - 1) == 0) {
            *xml_len = (size_t) (prov + i - start) + sizeof tail - 1;
            return start;
        }
    }
    return NULL;
}

#endif /* HOST_PROFILE_H */
