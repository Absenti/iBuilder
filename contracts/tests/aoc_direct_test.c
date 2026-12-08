/* DLC (add-on content) through the PATCHED HOST's own services, DirectArchive images (docs/DLC.md).
 *
 * Build + run: scripts/test-aoc-direct.sh (it writes the descriptors with `romfs-direct write-aoc`, the expected manifests from the full images, and compiles this against the
 * patched engine tree: target/host-work-next/engine after scripts/build-host.sh, or ENGINE_TREE).
 *
 *   aoc_direct_test <docs root> <prod.keys> <aoc dir> <manifest dir> <index>...
 *
 * <aoc dir> is what DM_AOC_DIR names: <index>.img (DMROMFS2) + <index>.img.src (DMSRC002, a container of Documents).  <manifest dir>/<index>.tsv is
 * "/path TAB size TAB sha256" for every file of that DLC, made from the FULL image (an independent route).  This program does what the guest does, through the host's own
 * functions (hle_fs.c and hle_misc.c compiled as the host compiles them, found by their mangled names in the "swforce" section as t_pctl.c does):
 *   1. nn::fs::MountAddOnContent with NO seam registered: refused (never zeros);
 *   2. dm_romfs_set_fs_ops(ibuilder_hyper_fs_ops()), as the app does before the boot;
 *   3. nn::aoc::CountAddOnContent / ListAddOnContent: every index once, sorted (the image and its sidecar are one DLC), pages;
 *   4. nn::fs::QueryMountAddOnContentCacheSize, MountAddOnContent, GetFileSize, ReadFile of every file: SHA-256 equal to the manifest's;
 *   5. one mount name for each DLC in turn, Unmount between (Pokemon Friends' AocVersionCheker pattern);
 *   6. an index the host has not: "target not found" (fs 2-1002), the earlier minimum cache size; a DLC image whose sidecar is missing is refused the same way (engine-patches-next/0551:
 *      not fatal), never read as zeros.
 */
#include <CommonCrypto/CommonDigest.h>
#include <mach-o/getsect.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/clonefile.h>
#include <sys/stat.h>
#include <unistd.h>

#include "dm/host/hle_fs.c"
#include "ibuilder.h"

struct dm_flags g_flag; uint64_t g_t0_ns; uint64_t now_ns(void) { return 0; }
void dm_guest_write_prepare(void *a, size_t n) { (void)a; (void)n; }
extern const struct mach_header_64 _mh_execute_header;

static int checks, fails;
#define CHECK(c, ...) do { checks++; if (!(c)) { fails++; printf("  FAIL "); } else printf("  ok   "); printf(__VA_ARGS__); printf("\n"); } while (0)

static void *hook(const char *name) {
    unsigned long bytes = 0;
    const hle_force_ent *e = (const hle_force_ent *)getsectiondata(&_mh_execute_header, "__DATA", "swforce", &bytes);
    void *fn = NULL; unsigned count = 0;
    for (size_t i = 0; e && i < bytes / sizeof *e; i++) if (!strcmp(e[i].name, name)) { count++; fn = (void *)e[i].fn; }
    if (count != 1 || !fn) { printf("FAIL: the host registers %u takeovers of %s (one expected)\n", count, name); exit(1); }
    return fn;
}

static int (*aoc_count)(void);
static int (*aoc_list)(int *, int, int);
static Result (*fs_query)(size_t *, int);
static Result (*fs_mount)(const char *, int, void *, size_t);
static void (*fs_unmount)(const char *);
static Result (*fs_open)(uint64_t *, const char *, int);
static Result (*fs_read)(size_t *, uint64_t, int64_t, void *, size_t);
static Result (*fs_size)(int64_t *, uint64_t);
static void (*fs_close)(uint64_t);

static void hexs(const unsigned char *d, char *out) { for (int i = 0; i < CC_SHA256_DIGEST_LENGTH; i++) sprintf(out + 2 * i, "%02x", d[i]); }

/* every file of <manifest dir>/<index>.tsv read through <name>:/path with nn::fs::ReadFile (1 MiB requests) and compared; returns the number of files that match */
static int read_all(const char *name, const char *tsv, int *total) {
    FILE *f = fopen(tsv, "r");
    if (!f) { printf("FAIL: cannot open %s\n", tsv); exit(1); }
    char line[2048]; int ok = 0; *total = 0;
    while (fgets(line, sizeof line, f)) {
        char *path = strtok(line, "\t"), *size = strtok(NULL, "\t"), *want = strtok(NULL, "\t\n");
        if (!path || !size || !want) continue;
        (*total)++;
        char full[2200]; snprintf(full, sizeof full, "%s:%s", name, path);
        uint64_t h; int64_t fsz = -1; long long sz = atoll(size);
        if (fs_open(&h, full, MODE_READ) != RES_OK) { printf("  FAIL open %s\n", full); continue; }
        fs_size(&fsz, h);
        CC_SHA256_CTX c; CC_SHA256_Init(&c);
        unsigned char *buf = malloc(1 << 20); long long done = 0; int bad = 0;
        while (done < sz) {
            size_t got = 0, n = (size_t)(sz - done) < (1u << 20) ? (size_t)(sz - done) : (1u << 20);
            if (fs_read(&got, h, done, buf, n) != RES_OK || got == 0) { bad = 1; break; }
            CC_SHA256_Update(&c, buf, (CC_LONG)got); done += (long long)got;
        }
        free(buf); fs_close(h);
        unsigned char d[CC_SHA256_DIGEST_LENGTH]; CC_SHA256_Final(d, &c); char hx[65]; hexs(d, hx);
        if (!bad && fsz == sz && done == sz && !strcmp(hx, want)) ok++; else printf("  FAIL %s: size %lld/%lld, sha %s vs %s\n", full, (long long)fsz, sz, hx, want);
    }
    fclose(f);
    return ok;
}

int main(int argc, char **argv) {
    if (argc < 6) { fprintf(stderr, "usage: %s <docs root> <prod.keys> <aoc dir> <manifest dir> <index>...\n", argv[0]); return 2; }
    const char *docs = argv[1], *keys = argv[2], *aoc = argv[3], *mdir = argv[4];
    int n = argc - 5, want[256];
    if (n > 256) return 2;
    for (int i = 0; i < n; i++) want[i] = atoi(argv[5 + i]);
    for (int i = 0; i < n; i++) for (int j = i + 1; j < n; j++) if (want[j] < want[i]) { int t = want[i]; want[i] = want[j]; want[j] = t; }
    char msg[1024];
    setenv("IBUILDER_DOCS_ROOT", docs, 1);
    setenv("DM_AOC_DIR", aoc, 1);
    if (ibuilder_direct_set_keys(keys) != 0) { ibuilder_last_error(msg, sizeof msg); fprintf(stderr, "set_keys: %s\n", msg); return 1; }

    aoc_count = hook("_ZN2nn3aoc17CountAddOnContentEv");
    aoc_list = hook("_ZN2nn3aoc16ListAddOnContentEPiii");
    fs_query = hook("_ZN2nn2fs31QueryMountAddOnContentCacheSizeEPmi");
    fs_mount = hook("_ZN2nn2fs17MountAddOnContentEPKciPvm");
    fs_unmount = hook("_ZN2nn2fs7UnmountEPKc");
    fs_open = hook("_ZN2nn2fs8OpenFileEPNS0_10FileHandleEPKci");
    fs_read = hook("_ZN2nn2fs8ReadFileEPmNS0_10FileHandleElPvm");
    fs_size = hook("_ZN2nn2fs11GetFileSizeEPlNS0_10FileHandleE");
    fs_close = hook("_ZN2nn2fs9CloseFileENS0_10FileHandleE");

    printf("1. no seam registered\n");
    CHECK(fs_mount("aoc", want[0], NULL, 0) != RES_OK, "MountAddOnContent of a DMSRC002 image without the app's seam is refused, never read as zeros");
    CHECK(!h_fs_IsMounted("aoc"), "and leaves nothing mounted");

    printf("2. the app's seam\n");
    CHECK(dm_romfs_set_fs_ops((const hyper_fs_ops_t *)ibuilder_hyper_fs_ops()) == 0, "dm_romfs_set_fs_ops(ibuilder_hyper_fs_ops())");

    printf("3. nn::aoc: the owned list\n");
    CHECK(aoc_count() == n, "CountAddOnContent = %d (each DLC once, though its image has a sidecar beside it): got %d", n, aoc_count());
    int out[300] = {0}; int w = aoc_list(out, 0, 300);
    int same = w == n; for (int i = 0; same && i < n; i++) same = out[i] == want[i];
    CHECK(same, "ListAddOnContent = the indices in ascending order");
    if (n > 1) {
        int page[4] = {0}; int k = aoc_list(page, 1, 1);
        CHECK(k == 1 && page[0] == want[1], "ListAddOnContent(offset 1, count 1) = %d", want[1]);
    }
    CHECK(aoc_list(out, n, 4) == 0, "ListAddOnContent past the end = 0");

    printf("4. nn::fs: cache size, mount, every file\n");
    for (int i = 0; i < n; i++) {
        size_t cache = 0; char tsv[1200]; int total = 0;
        snprintf(tsv, sizeof tsv, "%s/%d.tsv", mdir, want[i]);
        CHECK(fs_query(&cache, want[i]) == RES_OK && cache > 0x40, "index %d: QueryMountAddOnContentCacheSize = %zu (the RomFS table size of the DMROMFS2 image)", want[i], cache);
        Result r = fs_mount("aoc", want[i], NULL, 0);
        CHECK(r == RES_OK, "index %d: MountAddOnContent", want[i]);
        if (r != RES_OK) continue;
        int ok = read_all("aoc", tsv, &total);
        CHECK(total > 0 && ok == total, "index %d: %d of %d files read through the host (hle_fs.c ReadFile -> the app's seam) with the manifest's SHA-256", want[i], ok, total);
        uint64_t h; CHECK(fs_open(&h, "aoc:/no/such/file", MODE_READ) != RES_OK, "index %d: a file the DLC does not hold does not open", want[i]);
        fs_unmount("aoc");
        CHECK(!h_fs_IsMounted("aoc"), "index %d: Unmount releases the name", want[i]);
    }

    if (n > 1) {
        printf("5. one name for each DLC in turn\n");
        char t0[1200], t1[1200]; int tot0, tot1;
        snprintf(t0, sizeof t0, "%s/%d.tsv", mdir, want[0]); snprintf(t1, sizeof t1, "%s/%d.tsv", mdir, want[1]);
        CHECK(fs_mount("AVC", want[0], NULL, 0) == RES_OK, "first DLC under AVC");
        int a = read_all("AVC", t0, &tot0); fs_unmount("AVC");
        CHECK(fs_mount("AVC", want[1], NULL, 0) == RES_OK, "next DLC under the same name");
        int b = read_all("AVC", t1, &tot1);
        CHECK(a == tot0 && b == tot1 && tot0 > 0 && tot1 > 0, "each shows its own files (%d/%d, %d/%d)", a, tot0, b, tot1);
        CHECK(fs_mount("AVC", want[0], NULL, 0) == RES_PATH_EXISTS, "another DLC under a name still in use is refused, as on Horizon");
        fs_unmount("AVC");
    }

    printf("6. an index the host has not, a sidecar that is gone\n");
    size_t cache = 0;
    CHECK(fs_mount("nope", 1999, NULL, 0) == RES_TARGET_NOT_FOUND, "an index with no image answers fs 2-1002 (target not found)");
    CHECK(fs_query(&cache, 1999) == RES_OK && cache == 0x1000, "its cache size is the earlier minimum");
    /* a copy of the first DLC's image as index 11 (an APFS clone: the data region is a hole), its sidecar not there yet */
    char a_img[1100], a_src[1100], b_img[1100], b_src[1100];
    snprintf(a_img, sizeof a_img, "%s/%d.img", aoc, want[0]); snprintf(a_src, sizeof a_src, "%s.src", a_img);
    snprintf(b_img, sizeof b_img, "%s/11.img", aoc); snprintf(b_src, sizeof b_src, "%s.src", b_img);
    CHECK(!clonefile(a_img, b_img, 0), "index 11: an image with no sidecar beside it");
    CHECK(fs_mount("gone", 11, NULL, 0) == RES_TARGET_NOT_FOUND && !h_fs_IsMounted("gone"), "its mount is refused (a DMROMFS2 image holds no data), answered as a DLC the player does not have (engine-patches-next/0551), never served as zeros");
    CHECK(fs_query(&cache, 11) == RES_OK && cache == 0x1000, "its cache size is the minimum");
    CHECK(!clonefile(a_src, b_src, 0), "its sidecar arrives");
    CHECK(fs_mount("back", 11, NULL, 0) == RES_OK, "and it mounts");
    unlink(b_src); unlink(b_img);

    printf("%s: %d checks, %d failed\n", fails ? "FAIL" : "aoc direct: OK", checks, fails);
    return fails ? 1 : 0;
}
