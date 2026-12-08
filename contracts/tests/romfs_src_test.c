/* Reads a DMROMFS2 image through its DMSRC001 sidecar, against the patched host header.
 *
 * Build + run: scripts/test-romfs-source.sh  (needs target/host-work/engine, i.e. a built host)
 *
 * It builds, by hand, the two files the host sees:
 *   container     16 bytes "0123456789abcdef"
 *   RomFS.img     DMROMFS2, root with two files: a.txt -> [32,40) of the image, b.bin -> [40,48)
 *   RomFS.img.src segments [32,8)->container 0 and [40,8)->container 8
 * then checks that a read of the image's window returns the container's bytes, that a window
 * straddling two files is served by two preads, and that an image without its sidecar is refused.
 */
#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

#include "dm/host/romfs_image.h"

static void put64(uint8_t *p, uint64_t v) { memcpy(p, &v, 8); }
static void put32(uint8_t *p, uint32_t v) { memcpy(p, &v, 4); }
static void put16(uint8_t *p, uint16_t v) { memcpy(p, &v, 2); }

/* `container` is where the bytes go; `stored` is what the sidecar names: a path relative to the Documents
 * root (IBUILDER_DOCS_ROOT), as the format requires -- 0539 refuses an absolute one. */
static void build(const char *img, const char *container, const char *stored, int with_sidecar) {
    int c = open(container, O_CREAT | O_TRUNC | O_WRONLY, 0644);
    assert(c >= 0);
    assert(write(c, "0123456789abcdef", 16) == 16);
    close(c);

    const uint64_t ioff = 48, n = 3;
    const uint64_t isz = n * 24 + 10;
    uint8_t buf[32 + 82];
    memset(buf, 0, sizeof buf);
    memcpy(buf, "DMROMFS2", 8);
    put64(buf + 8, ioff);
    put64(buf + 16, isz);
    put64(buf + 24, n);
    memcpy(buf + 32 + n * 24, "a.txtb.bin", 10);   /* the name pool, sorted */
    uint8_t *e = buf + 32;
    /* 0: root dir, children 1..2 */
    put64(e + 0, 1); put64(e + 8, 2); put32(e + 16, 0); put16(e + 20, 0); e[22] = 0; e[23] = 0; e += 24;
    /* 1: a.txt, image [32,40) */
    put64(e + 0, 32); put64(e + 8, 8); put32(e + 16, 0); put16(e + 20, 5); e[22] = 1; e[23] = 0; e += 24;
    /* 2: b.bin, image [40,48) */
    put64(e + 0, 40); put64(e + 8, 8); put32(e + 16, 5); put16(e + 20, 5); e[22] = 1; e[23] = 0;

    int f = open(img, O_CREAT | O_TRUNC | O_WRONLY, 0644);
    assert(f >= 0);
    assert(ftruncate(f, (off_t)(ioff + isz)) == 0);   /* the data region is a hole */
    assert(pwrite(f, buf + 32, isz, (off_t)ioff) == (ssize_t)isz);   /* index */
    assert(pwrite(f, buf, 32, 0) == 32);                             /* header */
    close(f);

    if (!with_sidecar) return;
    char src[4096];
    snprintf(src, sizeof src, "%s.src", img);
    uint32_t plen = (uint32_t)strlen(stored);
    uint8_t s[16 + 4096 + 48];
    memset(s, 0, sizeof s);
    memcpy(s, "DMSRC001", 8);
    put32(s + 8, 2);
    put32(s + 12, plen);
    memcpy(s + 16, stored, plen);
    uint8_t *seg = s + 16 + plen;
    put64(seg + 0, 32); put64(seg + 8, 8); put64(seg + 16, 0);
    put64(seg + 24, 40); put64(seg + 32, 8); put64(seg + 40, 8);
    int g = open(src, O_CREAT | O_TRUNC | O_WRONLY, 0644);
    assert(g >= 0);
    assert(write(g, s, 16 + plen + 48) == (ssize_t)(16 + plen + 48));
    close(g);
}

int main(void) {
    const char *dir = "/tmp/ibuildernx-romfs-test";
    mkdir(dir, 0755);
    char img[512], container[512];
    snprintf(img, sizeof img, "%s/RomFS.img", dir);
    snprintf(container, sizeof container, "%s/game.nup", dir);

    setenv("IBUILDER_DOCS_ROOT", dir, 1);   /* the sidecar names "game.nup", resolved against it */

    /* An absolute container path in a sidecar is refused (the format is Documents-relative). */
    build(img, container, container, 1);
    assert(romfs_image_open(img) == NULL && errno == EINVAL);

    build(img, container, "game.nup", 1);
    romfs_img *m = romfs_image_open(img);
    if (!m) { perror("romfs_image_open"); return 1; }
    assert(m->src_fd >= 0 && m->src_n == 2);

    char out[16] = {0};
    assert(romfs_image_src_pread(m, 34, out, 4) == 4);
    assert(memcmp(out, "2345", 4) == 0);                 /* image 34..38 -> container 2..6 */
    memset(out, 0, sizeof out);
    assert(romfs_image_src_pread(m, 40, out, 8) == 8);
    assert(memcmp(out, "89abcdef", 8) == 0);
    memset(out, 0, sizeof out);
    /* A window that straddles two files is served by two preads (image 38..42 = container 6..10). */
    assert(romfs_image_src_pread(m, 38, out, 4) == 4);
    assert(memcmp(out, "6789", 4) == 0);
    romfs_image_close(m);

    /* A DMROMFS2 image whose sidecar is gone must be refused, never read as zeros. */
    char src[512];
    snprintf(src, sizeof src, "%s.src", img);
    unlink(src);
    assert(romfs_image_open(img) == NULL);

    unlink(img);
    unlink(container);
    printf("romfs source: OK (mapped reads, refusal of an absolute container path, refusal without sidecar)\n");
    return 0;
}
