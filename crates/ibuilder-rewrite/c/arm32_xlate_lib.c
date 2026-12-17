// In-process C library wrapper around upstream dm/tools/arm32_xlate.c.
// Compiles cleanly for macOS and iOS (aarch64-apple-ios) without spawning clang or reading stdin.
#include <errno.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static const uint8_t *g_ib_thumb_buf = NULL;
static size_t g_ib_thumb_pos = 0;
static size_t g_ib_thumb_len = 0;

static size_t ib_thumb_fread(void *ptr, size_t sz, size_t nm, FILE *stream) {
    if (stream == stdin) {
        size_t need = sz * nm;
        if (!g_ib_thumb_buf || need == 0 || g_ib_thumb_pos + need > g_ib_thumb_len) {
            return 0;
        }
        memcpy(ptr, g_ib_thumb_buf + g_ib_thumb_pos, need);
        g_ib_thumb_pos += need;
        return nm;
    }
    return fread(ptr, sz, nm, stream);
}

static int ib_thumb_ferror(FILE *stream) {
    return stream == stdin ? 0 : ferror(stream);
}

#define fread ib_thumb_fread
#define ferror ib_thumb_ferror
#define main ib_arm32_xlate_cli_main_unused
#include "tools/arm32_xlate.c"
#undef main
#undef fread
#undef ferror

static void set_err(char *buf, size_t cap, const char *fmt, ...) {
    if (!buf || cap == 0) return;
    va_list ap;
    va_start(ap, fmt);
    vsnprintf(buf, cap, fmt, ap);
    va_end(ap);
}

int ib_arm32_xlate_raw(
    const uint8_t *text,
    uint32_t text_size,
    const char *tr_path,
    const char *idx_path,
    const uint8_t *thumb_recs,
    size_t thumb_len,
    uint32_t *out_tr_size,
    uint32_t *out_lowered,
    uint32_t *out_fb
) {
    g_ib_thumb_buf = thumb_recs;
    g_ib_thumb_pos = 0;
    g_ib_thumb_len = thumb_len;
    int rc = translate_text(
        thumb_len > 0 ? 1 : 0,
        text,
        text_size,
        tr_path,
        idx_path,
        0,
        0,
        out_tr_size,
        out_lowered,
        out_fb
    );
    g_ib_thumb_buf = NULL;
    g_ib_thumb_pos = 0;
    g_ib_thumb_len = 0;
    return rc;
}

int ib_arm32_xlate_nso(
    const uint8_t *nso,
    size_t fsz,
    const char *out_prefix,
    const uint8_t *thumb_recs,
    size_t thumb_len,
    uint32_t *out_tr_size,
    uint32_t *out_image_size,
    uint32_t *out_lowered,
    uint32_t *out_fb,
    uint32_t *out_level5_site,
    char *err_buf,
    size_t err_cap
) {
    if (!nso || fsz < 0x100 || memcmp(nso, "NSO0", 4) != 0) {
        set_err(err_buf, err_cap, "not an NSO0 (size %zu)", fsz);
        return -1;
    }

    uint32_t flags = rd32(nso + 0x0C);
    if (flags & (1u << 7)) {
        set_err(err_buf, err_cap, "NSO0 uses ZBIC/zstd compression (decompress before ib_arm32_xlate_nso)");
        return -1;
    }
    uint32_t fo[3], mo[3], sz[3], csz[3];
    for (int i = 0; i < 3; i++) {
        fo[i] = rd32(nso + 0x10 + i * 0x10);
        mo[i] = rd32(nso + 0x14 + i * 0x10);
        sz[i] = rd32(nso + 0x18 + i * 0x10);
        csz[i] = rd32(nso + 0x60 + i * 4);
    }
    uint32_t bss_sz = rd32(nso + 0x3C);

    uint64_t file_end64 = 0;
    for (int i = 0; i < 3; i++) {
        uint64_t seg_end = (uint64_t)mo[i] + (uint64_t)sz[i];
        if (seg_end > file_end64) file_end64 = seg_end;
        if (sz[i]) {
            uint64_t src_len = (flags & (1u << i)) ? (uint64_t)csz[i] : (uint64_t)sz[i];
            if ((uint64_t)fo[i] + src_len > (uint64_t)fsz) {
                set_err(err_buf, err_cap, "NSO0 truncated in segment %d", i);
                return -1;
            }
        }
    }
    if (file_end64 > 0x40000000ull || file_end64 + (uint64_t)bss_sz > 0xFFFFFF00ull) {
        set_err(err_buf, err_cap, "NSO0 image size out of range");
        return -1;
    }
    uint32_t file_end = (uint32_t)file_end64;
    uint32_t image_size = (uint32_t)(((uint64_t)file_end + (uint64_t)bss_sz + 0x3FFFull) & ~0x3FFFull);

    uint8_t *img = calloc(1, file_end ? file_end : 1);
    if (!img) {
        set_err(err_buf, err_cap, "out of memory allocating %u bytes", file_end);
        return -1;
    }

    for (int i = 0; i < 3; i++) {
        if (!sz[i]) continue;
        if (flags & (1u << i)) {
            if (lz4_decompress(nso + fo[i], csz[i], img + mo[i], sz[i])) {
                set_err(err_buf, err_cap, "LZ4 decompress failed for segment %d", i);
                free(img);
                return -1;
            }
        } else {
            memcpy(img + mo[i], nso + fo[i], sz[i]);
        }
    }

    char bid[33];
    for (int i = 0; i < 16; i++) {
        snprintf(bid + i * 2, sizeof(bid) - (size_t)(i * 2), "%02x", nso[0x40 + i]);
    }
    bid[32] = 0;

    char p_bin[1024], p_tr[1024], p_idx[1024], p_fix[1024];
    int n0 = snprintf(p_bin, sizeof p_bin, "%s.bin", out_prefix);
    int n1 = snprintf(p_tr, sizeof p_tr, "%s.tr.bin", out_prefix);
    int n2 = snprintf(p_idx, sizeof p_idx, "%s.tr.idx", out_prefix);
    int n3 = snprintf(p_fix, sizeof p_fix, "%s.fixups.tsv", out_prefix);
    if (n0 < 0 || (size_t)n0 >= sizeof p_bin || n1 < 0 || (size_t)n1 >= sizeof p_tr ||
        n2 < 0 || (size_t)n2 >= sizeof p_idx || n3 < 0 || (size_t)n3 >= sizeof p_fix) {
        set_err(err_buf, err_cap, "output path too long");
        free(img);
        return -1;
    }

    if (write_all(p_bin, img, file_end)) {
        set_err(err_buf, err_cap, "failed to write %s", p_bin);
        free(img);
        return -1;
    }

    uint32_t tr_sz = 0, nl = 0, nfb = 0;
    uint32_t site = level5_interval(img + mo[0], sz[0]);
    if (site && image_size > UINT32_MAX - 0x4000) {
        set_err(err_buf, err_cap, "image_size overflow for timing page");
        free(img);
        return -1;
    }

    g_ib_thumb_buf = thumb_recs;
    g_ib_thumb_pos = 0;
    g_ib_thumb_len = thumb_len;
    int tr_rc = translate_text(
        thumb_len > 0 ? 1 : 0,
        img + mo[0],
        sz[0],
        p_tr,
        p_idx,
        site,
        image_size,
        &tr_sz,
        &nl,
        &nfb
    );
    g_ib_thumb_buf = NULL;
    g_ib_thumb_pos = 0;
    g_ib_thumb_len = 0;

    if (tr_rc) {
        set_err(err_buf, err_cap, "translate_text failed");
        free(img);
        return -1;
    }

    FILE *ff = fopen(p_fix, "w");
    if (!ff) {
        set_err(err_buf, err_cap, "failed to open %s: %s", p_fix, strerror(errno));
        free(img);
        return -1;
    }
    fprintf(ff, "# ARCH\t32\n");
    fprintf(ff, "# BUILD_ID\t%s\n", bid);
    fprintf(ff, "# TEXT_END\t%x\n", mo[0] + sz[0]);
    fprintf(ff, "# RO_OFF\t%x\n", mo[1]);
    fprintf(ff, "# DATA_OFF\t%x\n", mo[2]);
    fprintf(ff, "# FILE_IMAGE_LEN\t%x\n", file_end);
    if (site) {
        fprintf(ff, "# FPS_CUT_MODE\t%x\n", image_size);
        image_size += 0x4000;
    }
    fprintf(ff, "# IMAGE_SIZE\t%x\n", image_size);
    fprintf(ff, "# TR_CODE_SIZE\t%x\n", tr_sz);
    fprintf(ff, "# FALLBACK_COUNT\t%x\n", nfb);
    if (fclose(ff) != 0) {
        set_err(err_buf, err_cap, "failed to close %s", p_fix);
        free(img);
        return -1;
    }

    if (out_tr_size) *out_tr_size = tr_sz;
    if (out_image_size) *out_image_size = image_size;
    if (out_lowered) *out_lowered = nl;
    if (out_fb) *out_fb = nfb;
    if (out_level5_site) *out_level5_site = site;
    free(img);
    return 0;
}
