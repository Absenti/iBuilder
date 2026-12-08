/* t_direct_wp -- DirectArchive's guest copy (contracts/hyper_abi.h seam 1, engine-patches/0550) against the
 * engine's REAL write tracker (dm/gfx/nvn/nvn_dirty.c, #included below as t_dirty_race.c does) and its REAL
 * fault handler (dm/host/crash.c: crash_install, on_crash -> the page-fault hooks).
 *
 * Build + run: scripts/test-direct-wp.sh (needs target/host-work/engine after scripts/build-host.sh and
 * target/release/libibuilder_ffi.a).
 *
 *   t_direct_wp <container> <image> <prod.keys> <oracle RomFS.full.img or -> <duration ms> [seed]
 *
 * with IBUILDER_DOCS_ROOT the Documents root the container path is relative to.
 *
 * The question (an external review): a guest ReadFile served by DirectArchive copies into guest memory that the
 * graphics layer may re-protect PROT_READ at any moment to track the CPU's writes to NVN pools.  So:
 *   * thread R (the game thread in hle_fs.c's ReadFile): dm_guest_write_prepare(dst, n), then
 *     romfs_image_src_pread(...) -- 0550's seam branch -> ibuilder_hyper_fs_ops()->romfs_read_safe_bounce, whose
 *     copy into dst is the one under test -- into a 256 KiB, 16 KiB-aligned buffer registered with
 *     nvn_dirty_add_range (a memory pool).  Passes of random chunking (1 B .. 256 KiB requests, unaligned,
 *     shuffled) of a random 256 KiB window of the largest file; each pass's buffer is compared with the source;
 *     the last pass is a known window.
 *   * thread G (the GPU-side uploader, as nvn_mtl.m pkg_upload / ix_range / hle_nvn.c ft_written do it): over and
 *     over, for groups of 1, 4 or 16 pages, if a page was never read or nvn_dirty_since(page, its stamp): take the
 *     stamp (nvn_dirty_now), nvn_dirty_protect (PROT_READ), read the pages into its shadow copy.  After each look it
 *     checks the tracker's invariants on every page it looked at: a page in state NONE (writable) must have a write
 *     recorded since the stamp; a page the kernel has writable is never in state PROT.
 *   * thread O (another game thread on the same mount): 64 KiB reads into plain host memory, checked.  With
 *     T_DIRECT_WP_PROBE=1, at each of R's first PROBES faults the handler (R, stopped inside the seam's copy)
 *     asks O for one more read and waits for it, up to 1 s: a lock of the mount (the handle table, the decoded
 *     block cache, the job queue) that R held across its guest copy would block O's read, and the wait would time
 *     out.  Every probe must complete while R is still in the handler.
 * After R ends, G makes a final pass.  Required: no crash; every pass's buffer and the final buffer exactly the
 * source bytes; G's shadow after the final pass exactly the source bytes (a write the tracker lost is a page G
 * never reads again); no page writable with no write recorded, during the run and at the end; every fault on the
 * buffer claimed by the tracker (the faults' PCs are host code: libsystem's memmove called by the seam).
 *
 * Mutations (each must FAIL; scripts/test-direct-wp.sh MUTANTS=1 runs them):
 *   T_DIRECT_WP_MUTATE=stamp-after-protect  G protects, then takes its stamp: the order the review feared
 *                                            ("mprotect, then dirty = 0") -- a write that faults in between is
 *                                            stamped before G's stamp, the page stays writable and clean.
 *   T_DIRECT_WP_MUTATE=guest-pc-only         the fault hook declines a fault whose PC is not guest code (all of
 *                                            them here): what a handler that only knew guest stores would do.
 *   T_DIRECT_WP_MUTATE=copy-under-lock       (with T_DIRECT_WP_PROBE=1) the seam's read is wrapped in one mutex every
 *                                            reader takes: a seam that kept a shared lock across its guest copy.
 *   T_DIRECT_WP_GAP_US=<us>                  a pause between G's two ordering steps (a preemption), both modes.
 */
#include "dm/host/dm.h"   /* first: the macro below must not rewrite dm.h's own declaration */
#include <sys/ucontext.h>

/* Every write fault the handler dispatches goes through t_spy first, then the tracker's own on_fault. */
static int on_fault(void *addr, int is_write, void *uc);
static int t_spy(void *addr, int is_write, void *uc);
#define dm_fault_hook_register(fn) dm_fault_hook_register(t_spy)
#include "dm/gfx/nvn/nvn_dirty.c"
#undef dm_fault_hook_register

#include "dm/host/romfs_image.h"
#include "ibuilder.h"
#include <dlfcn.h>
#include <mach-o/dyld.h>
#include <time.h>

module_t *g_mod;
int g_nmod;
module_t *module_of(const void *p) { (void)p; return NULL; }
void crash_install(void);
void crash_thread_init(void);

enum { BUF = 256 << 10, CHUNK_MAX = 96 << 10, SPY_N = 4096 };

static uint8_t *g_buf, *g_shadow, *g_ref;
static size_t g_pg, g_np;
static uint64_t g_flen, g_fimg;           /* the source file: length, image offset */
static romfs_img *g_m;
static range_t *g_r;                      /* the buffer's range in the tracker */
static int g_mut_b, g_mut_a, g_mut_c;
static unsigned g_gap_us; static int g_probe;
enum { PROBES = 64 };
static _Atomic int g_reader_done, g_final_sync, g_stop_other;

static uint64_t ns(void) { struct timespec t; clock_gettime(CLOCK_MONOTONIC, &t); return (uint64_t)t.tv_sec * 1000000000ull + (uint64_t)t.tv_nsec; }
static uint64_t xs(uint64_t *s) { uint64_t x = *s; x ^= x << 13; x ^= x >> 7; x ^= x << 17; return *s = x; }
static void spin_us(unsigned us) { if (!us) return; uint64_t t = ns() + us * 1000ull; while (ns() < t) {} }

/* ---- the fault spy: runs in the signal handler (atomics, nanosleep, no allocation) ---- */
static struct { _Atomic uint64_t pc, lr; } g_spy[SPY_N];
static _Atomic uint64_t g_spy_n, g_spy_other, g_spy_ok, g_spy_no;
static _Atomic uint64_t g_probe_req, g_probe_done, g_probe_n, g_probe_ok, g_probe_blocked, g_probe_wait_max_ns;
static uint64_t mono_ns(void) { struct timespec t; clock_gettime(CLOCK_MONOTONIC, &t); return (uint64_t)t.tv_sec * 1000000000ull + (uint64_t)t.tv_nsec; }   /* async-signal-safe */
/* In the handler, R stopped inside the seam's copy: O must serve one read through the same mount before R goes on */
static void probe(void) {
    uint64_t k = atomic_fetch_add(&g_probe_n, 1);
    if (k >= PROBES) return;
    atomic_store(&g_probe_done, 0); atomic_store(&g_probe_req, k + 1);
    uint64_t t0 = mono_ns(), dt; struct timespec nap = {0, 20000};
    while (!atomic_load(&g_probe_done) && mono_ns() - t0 < 1000000000ull) nanosleep(&nap, NULL);
    dt = mono_ns() - t0;
    if (atomic_load(&g_probe_done)) atomic_fetch_add(&g_probe_ok, 1);
    else { atomic_fetch_add(&g_probe_blocked, 1); atomic_store(&g_probe_n, PROBES); }   /* one is enough: no more 1 s waits */
    uint64_t m = atomic_load(&g_probe_wait_max_ns); while (dt > m && !atomic_compare_exchange_weak(&g_probe_wait_max_ns, &m, dt)) {}
    atomic_store(&g_probe_req, 0);
}
static int t_spy(void *addr, int is_write, void *uc_) {
    ucontext_t *uc = uc_;
    uintptr_t a = (uintptr_t)addr;
    int ours = g_buf && is_write && a >= (uintptr_t)g_buf && a < (uintptr_t)g_buf + BUF;
    if (!ours) { atomic_fetch_add(&g_spy_other, 1); return on_fault(addr, is_write, uc_); }
    uint64_t k = atomic_fetch_add(&g_spy_n, 1);
    if (k < SPY_N) { atomic_store(&g_spy[k].pc, uc->uc_mcontext->__ss.__pc); atomic_store(&g_spy[k].lr, uc->uc_mcontext->__ss.__lr); }
    if (g_mut_a) { atomic_fetch_add(&g_spy_no, 1); return 0; }   /* mutation: "only guest code's stores are ours" */
    if (g_probe) probe();
    int r = on_fault(addr, is_write, uc_);
    atomic_fetch_add(r ? &g_spy_ok : &g_spy_no, 1);
    return r;
}

/* the copy-under-lock mutation: the app's table, its read wrapped in one mutex every reader takes */
static const hyper_fs_ops_t *g_real;
static hyper_fs_ops_t g_locked;
static pthread_mutex_t g_seam_mu = PTHREAD_MUTEX_INITIALIZER;
static ssize_t locked_read(int h, uint64_t off, void *dst, size_t n) {
    pthread_mutex_lock(&g_seam_mu); ssize_t r = g_real->romfs_read_safe_bounce(h, off, dst, n); pthread_mutex_unlock(&g_seam_mu); return r;
}

/* ---- thread R: the game thread's ReadFile (hle_fs.c h_fs_ReadFile, the DirectArchive branch) ---- */
static _Atomic uint64_t g_calls, g_bytes, g_passes, g_pass_bad, g_read_err;
static uint64_t g_final_off;
static void read_file(uint8_t *dst, uint64_t foff, size_t n) {
    dm_guest_write_prepare(dst, n);   /* hle_fs.c: "the destination may be a texture pool page write-protected by the graphics layer" */
    size_t got = 0;
    while (got < n) {
        ssize_t r = romfs_image_src_pread(g_m, g_fimg + foff + got, dst + got, n - got);
        if (r <= 0) { atomic_fetch_add(&g_read_err, 1); fprintf(stderr, "FAIL: read %zd at file +%#llx\n", r, (unsigned long long)(foff + got)); return; }
        got += (size_t)r;
    }
    atomic_fetch_add(&g_calls, 1); atomic_fetch_add(&g_bytes, n);
}
static size_t pick_len(uint64_t *s, size_t left) {
    size_t n;
    switch (xs(s) % 8) {
    case 0: n = 1 + xs(s) % 64; break;                 /* a header */
    case 1: case 2: n = 1 + xs(s) % (16 << 10); break; /* inside a page or across one */
    case 3: n = BUF; break;                            /* the whole buffer: four 64 KiB bounces */
    default: n = (16 << 10) + xs(s) % (CHUNK_MAX - (16 << 10)); break;
    }
    return n < left ? n : left;
}
enum { MAXC = 4096 };
static size_t g_at[MAXC][2];   /* one pass's requests, [buffer offset, length]: only thread R uses it (static: off the measured stack) */
static void one_pass(uint64_t *s, uint64_t woff) {
    size_t (*at)[2] = g_at, k = 0;
    for (size_t d = 0; d < BUF;) { size_t n = k == MAXC - 1 ? BUF - d : pick_len(s, BUF - d); at[k][0] = d; at[k][1] = n; k++; d += n; }
    if (xs(s) & 1) for (size_t i = k; i > 1; i--) { size_t j = xs(s) % i, t0 = at[i - 1][0], t1 = at[i - 1][1]; at[i - 1][0] = at[j][0]; at[i - 1][1] = at[j][1]; at[j][0] = t0; at[j][1] = t1; }
    for (size_t i = 0; i < k; i++) read_file(g_buf + at[i][0], woff + at[i][0], at[i][1]);
    if (memcmp(g_buf, g_ref + woff, BUF)) { if (!atomic_fetch_add(&g_pass_bad, 1)) fprintf(stderr, "FAIL: after a pass the buffer is not the source window +%#llx\n", (unsigned long long)woff); }
    atomic_fetch_add(&g_passes, 1);
}
struct reader_arg { uint64_t seed, deadline; };
static void *reader(void *arg_) {
    struct reader_arg *arg = arg_;
    crash_thread_init();   /* as every guest thread: the handler runs on the alternate stack */
    uint64_t s = arg->seed | 1, span = g_flen - BUF + 1, last = UINT64_MAX;
    while (ns() < arg->deadline) { uint64_t w = xs(&s) % span; one_pass(&s, w); last = w; }
    g_final_off = (span - 1) / 3; if (g_final_off == last) g_final_off++;
    one_pass(&s, g_final_off);
    atomic_store(&g_reader_done, 1);
    return NULL;
}

/* ---- thread G: the uploader ---- */
static uint64_t *g_stamp; static uint8_t *g_seen;
static _Atomic uint64_t g_uploads, g_looks, g_bad_none, g_bad_prot;
static uint8_t pstate(size_t p) { return atomic_load(&g_r->state[(((uintptr_t)g_buf - rb(g_r)) >> g_shift) + p]); }
static void upload(size_t p0, size_t n) {
    uint8_t *a = g_buf + p0 * g_pg; size_t len = n * g_pg; uint64_t st;
    if (!g_mut_b) { st = nvn_dirty_now(); spin_us(g_gap_us); nvn_dirty_protect(a, len); }   /* the engine's order: stamp, protect, read */
    else { nvn_dirty_protect(a, len); spin_us(g_gap_us); st = nvn_dirty_now(); }           /* mutation: protect, then "dirty = 0" */
    memcpy(g_shadow + p0 * g_pg, a, len);
    for (size_t k = 0; k < n; k++) { g_stamp[p0 + k] = st; g_seen[p0 + k] = 1; }
    atomic_fetch_add(&g_uploads, 1);
}
static void check(size_t p) {
    const uint8_t *a = g_buf + p * g_pg;
    uint8_t s1 = pstate(p);
    int written = nvn_dirty_since(a, g_pg, g_stamp[p]);
    /* NONE is stored after the page's new generation (unprotect_page, release_pages): seen NONE, the generation is seen too */
    if (s1 == PG_NONE && !written) { if (!atomic_fetch_add(&g_bad_none, 1)) fprintf(stderr, "INVARIANT: page %zu writable (state none) with no write recorded since the uploader's stamp %llu (generation %llu)\n", p, (unsigned long long)g_stamp[p], (unsigned long long)atomic_load(&g_r->gen[(((uintptr_t)g_buf - rb(g_r)) >> g_shift) + p])); }
    int kw = page_writable((uintptr_t)a);
    uint8_t s2 = pstate(p);
    if (kw && s2 == PG_PROT) { if (!atomic_fetch_add(&g_bad_prot, 1)) fprintf(stderr, "INVARIANT: page %zu writable in the kernel, protected in the tracker\n", p); }
}
static void look(uint64_t *s, size_t g) {
    for (size_t p0 = 0; p0 < g_np; p0 += g) {
        size_t n = p0 + g <= g_np ? g : g_np - p0; int dirty = 0;
        for (size_t k = 0; k < n && !dirty; k++) dirty = !g_seen[p0 + k] || nvn_dirty_since(g_buf + (p0 + k) * g_pg, g_pg, g_stamp[p0 + k]);
        if (dirty) upload(p0, n);
        for (size_t k = 0; k < n; k++) check(p0 + k);
    }
    atomic_fetch_add(&g_looks, 1);
    (void)s;
}
static void *uploader(void *arg) {
    uint64_t s = (uint64_t)(uintptr_t)arg | 1;
    static const size_t G[3] = {1, 4, 16};
    while (!atomic_load(&g_final_sync)) look(&s, G[xs(&s) % 3]);
    look(&s, 1);   /* the final sync: after the reader is done */
    return NULL;
}

/* ---- thread O: another reader on the same mount, into host memory ---- */
static _Atomic uint64_t g_o_reads, g_o_max_ns;
static int other_read(uint64_t *s, uint8_t *h) {
    uint64_t off = xs(s) % (g_flen - 65536 + 1), t0 = ns();
    if (romfs_image_src_pread(g_m, g_fimg + off, h, 65536) != 65536 || memcmp(h, g_ref + off, 65536)) { atomic_fetch_add(&g_read_err, 1); fprintf(stderr, "FAIL: the other reader read wrong bytes at +%#llx\n", (unsigned long long)off); return 0; }
    uint64_t dt = ns() - t0, m = atomic_load(&g_o_max_ns);
    while (dt > m && !atomic_compare_exchange_weak(&g_o_max_ns, &m, dt)) {}
    atomic_fetch_add(&g_o_reads, 1);
    return 1;
}
static void *other(void *arg) {
    uint64_t s = (uint64_t)(uintptr_t)arg | 1, served = 0;
    uint8_t *h = malloc(65536);
    while (!atomic_load(&g_stop_other)) {
        uint64_t req = atomic_load(&g_probe_req);
        if (req && req != served) { if (!other_read(&s, h)) break; served = req; atomic_store(&g_probe_done, 1); continue; }   /* the probe: R is in the handler */
        if (!other_read(&s, h)) break;
    }
    free(h);
    return NULL;
}

static int g_fail;
#define REQUIRE(cond, ...) do { int ok_ = (cond); printf("%s ", ok_ ? "  ok  " : "  FAIL"); printf(__VA_ARGS__); putchar('\n'); if (!ok_) g_fail++; } while (0)

int main(int argc, char **argv) {
    if (argc < 6) { fprintf(stderr, "usage: %s <container> <image> <prod.keys> <oracle RomFS.full.img|-> <duration ms> [seed]\n", argv[0]); return 2; }
    const char *container = argv[1], *img = argv[2], *keys = argv[3], *oracle = argv[4];
    unsigned dur = (unsigned)atoi(argv[5]);
    uint64_t seed = argc > 6 ? strtoull(argv[6], NULL, 0) : (ns() ^ (uint64_t)getpid() << 32);
    const char *mut = getenv("T_DIRECT_WP_MUTATE");
    g_mut_b = mut && !strcmp(mut, "stamp-after-protect"); g_mut_a = mut && !strcmp(mut, "guest-pc-only"); g_mut_c = mut && !strcmp(mut, "copy-under-lock");
    if (mut && *mut && !g_mut_a && !g_mut_b && !g_mut_c) { fprintf(stderr, "T_DIRECT_WP_MUTATE=%s: unknown\n", mut); return 2; }
    g_gap_us = getenv("T_DIRECT_WP_GAP_US") ? (unsigned)atoi(getenv("T_DIRECT_WP_GAP_US")) : 0;
    g_probe = getenv("T_DIRECT_WP_PROBE") && atoi(getenv("T_DIRECT_WP_PROBE")) > 0;
    setvbuf(stdout, NULL, _IOLBF, 0);
    crash_install();   /* production's SIGSEGV / SIGBUS handling: the tracker's fault hook is dispatched from it */
    g_pg = (size_t)getpagesize(); g_np = BUF / g_pg;

    char msg[2048];
    if (ibuilder_direct_set_keys(keys) != 0) { ibuilder_last_error(msg, sizeof msg); fprintf(stderr, "set_keys: %s\n", msg); return 1; }
    if (ibuilder_direct_write(container, NULL, img, msg, sizeof msg) != 0) { fprintf(stderr, "direct_write: %s\n", msg); return 1; }
    dm_romfs_fs_ops = g_real = (const hyper_fs_ops_t *)ibuilder_hyper_fs_ops();   /* what dm_romfs_set_fs_ops stores */
    if (g_mut_c) { g_locked = *g_real; g_locked.romfs_read_safe_bounce = locked_read; dm_romfs_fs_ops = &g_locked; }
    if (!(g_m = romfs_image_open(img)) || !g_m->src_ops) { perror("romfs_image_open"); return 1; }
    for (uint64_t k = 0; k < g_m->n; k++) if (g_m->e[k].type && g_m->e[k].b > g_flen) { g_flen = g_m->e[k].b; g_fimg = g_m->e[k].a; }
    if (g_flen < BUF + 65536) { fprintf(stderr, "the largest file (%llu bytes) is smaller than the buffer\n", (unsigned long long)g_flen); return 1; }

    /* the source bytes: read once through the seam into plain memory, and checked against the full extraction */
    if (!(g_ref = malloc(g_flen)) || romfs_image_src_pread(g_m, g_fimg, g_ref, g_flen) != (ssize_t)g_flen) { fprintf(stderr, "reference read failed\n"); return 1; }
    if (strcmp(oracle, "-")) {
        FILE *f = fopen(oracle, "rb"); uint8_t *o = malloc(g_flen);
        int same = f && fseeko(f, (off_t)(g_fimg - 32), SEEK_SET) == 0 && fread(o, 1, g_flen, f) == g_flen && !memcmp(o, g_ref, g_flen);
        if (f) fclose(f);
        free(o);
        REQUIRE(same, "the source file through the seam (%llu bytes at image %#llx) = the full extraction's bytes (%s)", (unsigned long long)g_flen, (unsigned long long)g_fimg, oracle);
        if (!same) return 1;
    }

    /* the guest buffer: 16 KiB-aligned, a registered memory pool */
    g_buf = mmap(NULL, BUF, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANON, -1, 0);
    g_shadow = calloc(1, BUF); g_stamp = calloc(g_np, sizeof *g_stamp); g_seen = calloc(g_np, 1);
    if (g_buf == MAP_FAILED || !g_shadow || !g_stamp || !g_seen) { perror("buffers"); return 1; }
    nvn_dirty_add_range(g_buf, BUF);
    g_r = find_span((uintptr_t)g_buf, BUF);
    if (!g_r) { fprintf(stderr, "the buffer is not tracked\n"); return 1; }

    /* thread R on a painted stack, to measure what one ReadFile through the seam takes of a game thread's stack */
    size_t stk = 1 << 20; uint8_t *stack = mmap(NULL, stk, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANON, -1, 0);
    memset(stack, 0xA5, stk);
    pthread_attr_t at; pthread_attr_init(&at); pthread_attr_setstack(&at, stack, stk);
    struct reader_arg ra = {seed, 0};
    printf("t_direct_wp: %u ms, seed %#llx, page %zu, buffer %d KiB = %zu pages at %p, source %llu bytes, order %s, gap %u us%s%s\n", dur,
           (unsigned long long)seed, g_pg, BUF >> 10, g_np, (void *)g_buf, (unsigned long long)g_flen,
           g_mut_b ? "MUTATED protect -> stamp -> read" : "stamp -> protect -> read (the engine's)", g_gap_us,
           g_mut_a ? ", MUTATED fault hook: host PCs declined" : g_mut_c ? ", MUTATED seam: every read under one shared mutex" : "", g_probe ? ", probes: another read through the mount from inside the handler" : "");
    pthread_t tg, tr, to;
    pthread_create(&tg, NULL, uploader, (void *)(uintptr_t)(seed * 3));
    pthread_create(&to, NULL, other, (void *)(uintptr_t)(seed * 5));
    uint64_t t0 = ns(); ra.deadline = t0 + dur * 1000000ull;
    pthread_create(&tr, &at, reader, &ra);
    pthread_join(tr, NULL);
    double el = (double)(ns() - t0) / 1e9;
    atomic_store(&g_final_sync, 1); pthread_join(tg, NULL);
    atomic_store(&g_stop_other, 1); pthread_join(to, NULL);
    size_t used = 0; for (size_t i = 0; i < stk; i++) if (stack[i] != 0xA5) { used = stk - i; break; }

    uint64_t faults, preps; nvn_dirty_stats(&faults, &preps);
    uint64_t sn = atomic_load(&g_spy_n);
    printf("  reader: %llu passes, %llu ReadFile calls, %.1f MB in %.2f s; uploader: %llu looks, %llu uploads; other reader: %llu reads, max %.2f ms\n",
           (unsigned long long)g_passes, (unsigned long long)g_calls, (double)g_bytes / 1e6, el, (unsigned long long)g_looks,
           (unsigned long long)g_uploads, (unsigned long long)g_o_reads, (double)g_o_max_ns / 1e6);
    printf("  tracker: %llu write faults claimed, %llu pages unprotected before host writes (dm_guest_write_prepare)\n", (unsigned long long)faults, (unsigned long long)preps);
    /* where the faults came from: PC (dladdr) and the caller's return address (the script names it with atos) */
    const struct mach_header *mh = _dyld_get_image_header(0);
    uint64_t seam = (uint64_t)(uintptr_t)((const hyper_fs_ops_t *)ibuilder_hyper_fs_ops())->romfs_read_safe_bounce;
    { const char *last = ""; unsigned shown = 0;
      for (uint64_t k = 0; k < sn && k < SPY_N; k++) {
          Dl_info d; uint64_t pc = atomic_load(&g_spy[k].pc); const char *nm = dladdr((void *)pc, &d) && d.dli_sname ? d.dli_sname : "?";
          if (!strcmp(nm, last) || shown >= 4) continue;
          last = nm; shown++;
          printf("  fault pc %s+%#lx (%s) lr %#llx\n", nm, d.dli_saddr ? (unsigned long)(pc - (uint64_t)(uintptr_t)d.dli_saddr) : 0ul, d.dli_fname ? (strrchr(d.dli_fname, '/') ? strrchr(d.dli_fname, '/') + 1 : d.dli_fname) : "?",
                 (unsigned long long)atomic_load(&g_spy[k].lr));
      }
      unsigned host = 0; for (uint64_t k = 0; k < sn && k < SPY_N; k++) { Dl_info d; if (dladdr((void *)atomic_load(&g_spy[k].pc), &d) && d.dli_fbase != (void *)mh) host++; }
      printf("  ATOS load %#llx seam %#llx lrs", (unsigned long long)(uintptr_t)mh, (unsigned long long)seam);
      uint64_t seen_lr[8]; unsigned nl = 0;
      for (uint64_t k = 0; k < sn && k < SPY_N && nl < 8; k++) { uint64_t lr = atomic_load(&g_spy[k].lr); int dup = 0; for (unsigned i = 0; i < nl; i++) dup |= seen_lr[i] == lr; if (!dup) { seen_lr[nl++] = lr; printf(" %#llx", (unsigned long long)lr); } }
      printf("\n  faults on the buffer: %llu (%u of the first %llu at a PC in a system library), claimed %llu, declined %llu; other faults %llu\n", (unsigned long long)sn, host,
             (unsigned long long)(sn < SPY_N ? sn : SPY_N), (unsigned long long)g_spy_ok, (unsigned long long)g_spy_no, (unsigned long long)g_spy_other); }
    printf("  reading thread's stack, peak: %zu bytes (the test's frames included; the handler runs on the alternate stack)\n", used);

    /* the verdicts */
    REQUIRE(!g_read_err, "every read through the seam returned its bytes (%llu errors)", (unsigned long long)g_read_err);
    REQUIRE(!g_pass_bad, "after every pass the buffer is exactly the source window (%llu passes, %llu wrong)", (unsigned long long)g_passes, (unsigned long long)g_pass_bad);
    REQUIRE(!memcmp(g_buf, g_ref + g_final_off, BUF), "final buffer = source bytes at +%#llx", (unsigned long long)g_final_off);
    size_t stale = 0, first_stale = SIZE_MAX;
    for (size_t p = 0; p < g_np; p++) if (memcmp(g_shadow + p * g_pg, g_ref + g_final_off + p * g_pg, g_pg)) { stale++; if (first_stale == SIZE_MAX) first_stale = p; }
    REQUIRE(!stale, "after the final sync the uploader's copy = source bytes (%zu of %zu pages stale%s)", stale, g_np, stale ? ": a write the tracker never reported" : "");
    size_t wr = 0, none_clean = 0;
    for (size_t p = 0; p < g_np; p++) {
        const uint8_t *a = g_buf + p * g_pg; int w = nvn_dirty_since(a, g_pg, g_stamp[p]);
        if (page_writable((uintptr_t)a) && !w) wr++;
        if (pstate(p) == PG_NONE && !w) none_clean++;
    }
    REQUIRE(!wr && !none_clean, "at the end no page is writable with no write recorded (%zu writable in the kernel, %zu in state none)", wr, none_clean);
    REQUIRE(!g_bad_none && !g_bad_prot, "during the run no page was writable with no write recorded (%llu looks: %llu none-and-clean, %llu kernel-writable-but-protected)",
            (unsigned long long)g_looks, (unsigned long long)g_bad_none, (unsigned long long)g_bad_prot);
    REQUIRE(sn > 0, "the guest copy did fault on re-protected pages (%llu faults): the handler path was exercised", (unsigned long long)sn);
    REQUIRE(!g_spy_no, "every fault on the buffer was claimed by the tracker (%llu declined)", (unsigned long long)g_spy_no);
    if (g_probe)
        REQUIRE(g_probe_ok > 0 && !g_probe_blocked, "while the faulting copy was stopped in the handler, another read through the same mount completed: %llu of %llu probes (longest wait %.2f ms, %llu timed out at 1 s): the copy holds no lock of the mount",
                (unsigned long long)g_probe_ok, (unsigned long long)(g_probe_ok + g_probe_blocked), (double)g_probe_wait_max_ns / 1e6, (unsigned long long)g_probe_blocked);
    printf("t_direct_wp: %s\n", g_fail ? "FAILED" : "all passed");
    romfs_image_close(g_m);
    return g_fail != 0;
}
