/* DirectArchive for .nsp / .xci through the C ABI and the patched host header (engine-patches/0550).
 *
 * Build + run: scripts/test-romfs-source-nca.sh (needs a host tree with 0550, i.e. target/host-work/engine
 * after scripts/build-host.sh, and target/release/libibuilder_ffi.a).
 *
 *   romfs_nca_test <container> <update container or -> <image> <prod.keys> <manifest out> [<random reads>]
 *
 * with IBUILDER_DOCS_ROOT set to the Documents root the container paths are relative to.  It does what the
 * app and the host do, in order:
 *   1. ibuilder_direct_set_keys, then ibuilder_direct_write: the DMROMFS2 image + DMSRC002 sidecar;
 *   2. romfs_image_open with NO seam registered: refused, errno ENOSYS (never zeros);
 *   3. dm_romfs_fs_ops = ibuilder_hyper_fs_ops() (what dm_romfs_set_fs_ops stores), romfs_image_open: mounted;
 *   4. every file of the index read with romfs_image_src_pread -- hle_fs.c's ReadFile path -- in 1 MiB
 *      requests, SHA-256 per file written to <manifest out> as "path<TAB>size<TAB>sha256" (the script
 *      compares it with the full extraction's), sequential throughput printed;
 *   5. random 64 KiB reads on a fresh mount, throughput printed;
 *   6. the sidecar moved away: refused (ENOENT); put back.
 */
#include <CommonCrypto/CommonDigest.h>
#include <assert.h>
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <time.h>

#include "dm/host/romfs_image.h"
#include "ibuilder.h"

static double now(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return (double)t.tv_sec + (double)t.tv_nsec / 1e9;
}

static uint64_t *g_parent;

/* "/a/b/c" of entry k (entry 0 is the root, its name empty). */
static void path_of(const romfs_img *m, uint64_t k, char *out, size_t cap) {
    if (k == 0) { out[0] = 0; return; }
    path_of(m, g_parent[k], out, cap);
    size_t n = strlen(out);
    const img_ent *x = &m->e[k];
    snprintf(out + n, cap - n, "/%.*s", (int)x->nlen, m->names + x->name);
}

static const romfs_img *g_m;

static int by_offset(const void *a, const void *b) {
    uint64_t x = g_m->e[*(const uint64_t *)a].a, y = g_m->e[*(const uint64_t *)b].a;
    return x < y ? -1 : x > y;
}

int main(int argc, char **argv) {
    if (argc < 6) { fprintf(stderr, "usage: %s <container> <update|-> <image> <prod.keys> <manifest out> [random reads]\n", argv[0]); return 2; }
    const char *container = argv[1], *update = strcmp(argv[2], "-") ? argv[2] : NULL, *img = argv[3], *keys = argv[4], *mout = argv[5];
    int nrand = argc > 6 ? atoi(argv[6]) : 0;
    char msg[2048];

    if (ibuilder_direct_set_keys(keys) != 0) { ibuilder_last_error(msg, sizeof msg); fprintf(stderr, "set_keys: %s\n", msg); return 1; }
    double t0 = now();
    if (ibuilder_direct_write(container, update, img, msg, sizeof msg) != 0) { fprintf(stderr, "direct_write: %s\n", msg); return 1; }
    printf("descriptor (%.3f s): %s\n", now() - t0, msg);

    /* 2. no seam: refused by name, never served as zeros */
    assert(dm_romfs_fs_ops == NULL);
    errno = 0;
    romfs_img *m = romfs_image_open(img);
    if (m || errno != ENOSYS) { fprintf(stderr, "FAIL: a DMSRC002 image opened without a seam (errno %d)\n", errno); return 1; }
    printf("no seam registered: refused (ENOSYS)\n");

    /* 3. the app's table, as dm_romfs_set_fs_ops stores it */
    dm_romfs_fs_ops = (const hyper_fs_ops_t *)ibuilder_hyper_fs_ops();
    t0 = now();
    m = romfs_image_open(img);
    if (!m) { perror("romfs_image_open"); return 1; }
    assert(m->src_ops && m->src_h > 0 && m->src_fd < 0 && romfs_image_has_src(m));
    printf("mounted through the seam in %.3f s: %llu entries, %llu bytes mapped\n", now() - t0, (unsigned long long)m->n, (unsigned long long)m->src_size);

    /* 4. every file, through ReadFile's call */
    g_parent = calloc(m->n, sizeof *g_parent);
    uint64_t *files = malloc(m->n * sizeof *files), nf = 0;
    for (uint64_t k = 0; k < m->n; k++) {
        const img_ent *x = &m->e[k];
        if (!x->type) for (uint64_t c = x->a; c < x->a + x->b; c++) g_parent[c] = k;
        else files[nf++] = k;
    }
    g_m = m;
    qsort(files, nf, sizeof *files, by_offset);   /* in image order: a sequential pass */
    FILE *out = fopen(mout, "w");
    if (!out) { perror(mout); return 1; }
    const size_t chunk = 1 << 20;
    uint8_t *buf = malloc(chunk);
    uint64_t total = 0;
    t0 = now();
    for (uint64_t i = 0; i < nf; i++) {
        const img_ent *x = &m->e[files[i]];
        CC_SHA256_CTX c; CC_SHA256_Init(&c);
        for (uint64_t off = 0; off < x->b;) {
            size_t n = x->b - off < chunk ? (size_t)(x->b - off) : chunk;
            ssize_t r = romfs_image_src_pread(m, x->a + off, buf, n);
            if (r != (ssize_t)n) { fprintf(stderr, "FAIL: read %zd of %zu at image 0x%llx\n", r, n, (unsigned long long)(x->a + off)); return 1; }
            CC_SHA256_Update(&c, buf, (CC_LONG)n);
            off += n;
        }
        unsigned char d[32]; CC_SHA256_Final(d, &c);
        char p[4096]; path_of(m, files[i], p, sizeof p);
        fprintf(out, "%s\t%llu\t", p, (unsigned long long)x->b);
        for (int b = 0; b < 32; b++) fprintf(out, "%02x", d[b]);
        fputc('\n', out);
        total += x->b;
    }
    fclose(out);
    double el = now() - t0;
    printf("every file read through romfs_image_src_pread: %llu files, %llu bytes in %.1f s = %.0f MB/s (1 MiB requests)\n",
           (unsigned long long)nf, (unsigned long long)total, el, (double)total / 1e6 / el);
    romfs_image_close(m);

    /* 5. random 64 KiB reads inside files, on a fresh mount */
    if (nrand > 0) {
        m = romfs_image_open(img);
        if (!m) { perror("romfs_image_open (bench)"); return 1; }
        uint64_t weights = 0, x = 0x9E3779B97F4A7C15ull;
        for (uint64_t i = 0; i < nf; i++) if (m->e[files[i]].b >= 65536) weights += m->e[files[i]].b - 65536 + 1;
        if (weights) {
            t0 = now();
            for (int r = 0; r < nrand; r++) {
                x ^= x << 13; x ^= x >> 7; x ^= x << 17;
                uint64_t w = x % weights, at = 0;
                for (uint64_t i = 0; i < nf; i++) { const img_ent *e = &m->e[files[i]]; if (e->b < 65536) continue;
                    uint64_t span = e->b - 65536 + 1; if (w < span) { at = e->a + w; break; } w -= span; }
                if (romfs_image_src_pread(m, at, buf, 65536) != 65536) { fprintf(stderr, "FAIL: random read at 0x%llx\n", (unsigned long long)at); return 1; }
            }
            el = now() - t0;
            printf("random 64 KiB reads: %d in %.2f s = %.1f MB/s, %.0f reads/s (one thread, cold mount)\n", nrand, el, nrand * 65536.0 / 1e6 / el, nrand / el);
        }
        romfs_image_close(m);
    }

    /* 6. the sidecar gone: refused, never zeros */
    char src[4096], moved[4096];
    snprintf(src, sizeof src, "%s.src", img); snprintf(moved, sizeof moved, "%s.src.away", img);
    if (rename(src, moved)) { perror("rename"); return 1; }
    errno = 0;
    m = romfs_image_open(img);
    int e = errno;
    rename(moved, src);
    if (m || e != ENOENT) { fprintf(stderr, "FAIL: an image without its sidecar opened (errno %d)\n", e); return 1; }
    printf("sidecar missing: refused (ENOENT)\n");
    printf("romfs source nca: OK\n");
    return 0;
}
