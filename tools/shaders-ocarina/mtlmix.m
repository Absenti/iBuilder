// mtlmix: one MTLDevice, two pools of compiling threads, as in the engine: the "draws" (fg: user-initiated, the compiles a draw waits for) and the "tail" (bg: the prewarm tail at
// its QoS, compiling all the time). Says how fast the fg compiles go with the tail beside them, and how many the tail made meanwhile. Sources: a DMROMFS1 image and a names file;
// every source gets a unique trailing comment (cold compiles: Metal's compile cache never serves them).
//   mtlmix <image> <names> <fg count> <fg workers> <bg workers> <bg qos: none|utility|background> <nonce>
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <pthread.h>
#include <pthread/qos.h>
#include <sys/mman.h>
#include <fcntl.h>
#include <mach/mach_time.h>
#include <stdatomic.h>
static uint64_t now_ns(void) { static mach_timebase_info_data_t tb; if (!tb.denom) mach_timebase_info(&tb); return mach_absolute_time() * tb.numer / tb.denom; }
static uint64_t rd64(const uint8_t *p) { uint64_t v; memcpy(&v, p, 8); return v; }
static uint32_t rd32(const uint8_t *p) { uint32_t v; memcpy(&v, p, 4); return v; }
static id<MTLDevice> g_dev; static NSArray<NSString *> *g_fg, *g_bg; static double *g_ms;
static _Atomic long g_fnext, g_bnext, g_fleft, g_bdone; static _Atomic int g_stop; static dispatch_semaphore_t g_fdone;
static id<MTLLibrary> compile(NSString *s) {
    MTLCompileOptions *o = [MTLCompileOptions new];
    o.mathMode = MTLMathModeRelaxed; o.preserveInvariance = YES; o.optimizationLevel = MTLLibraryOptimizationLevelSize;
    if ([s rangeOfString:@"vertex_value<"].location != NSNotFound) o.languageVersion = MTLLanguageVersion4_0;
    NSError *e = nil; return [g_dev newLibraryWithSource:s options:o error:&e];
}
static void *fg(void *a) { (void)a;
    for (;;) { long i = atomic_fetch_add(&g_fnext, 1); if (i >= (long)g_fg.count) break; @autoreleasepool { uint64_t t = now_ns(); (void)compile(g_fg[(NSUInteger)i]); g_ms[i] = (now_ns() - t) / 1e6; } }
    if (atomic_fetch_sub(&g_fleft, 1) == 1) dispatch_semaphore_signal(g_fdone);
    return NULL; }
static void *bg(void *a) { (void)a;
    while (!atomic_load(&g_stop)) { long i = atomic_fetch_add(&g_bnext, 1); if (i >= (long)g_bg.count) break; @autoreleasepool { (void)compile(g_bg[(NSUInteger)i]); } if (!atomic_load(&g_stop)) atomic_fetch_add(&g_bdone, 1); }
    return NULL; }
int main(int argc, char **argv) { @autoreleasepool {
    if (argc < 8) { fprintf(stderr, "usage: mtlmix <image> <names> <fg count> <fg workers> <bg workers> <bg qos> <nonce>\n"); return 2; }
    int fd = open(argv[1], O_RDONLY); off_t sz = lseek(fd, 0, SEEK_END);
    const uint8_t *img = mmap(NULL, (size_t)sz, PROT_READ, MAP_PRIVATE, fd, 0);
    uint64_t ioff = rd64(img + 8), count = rd64(img + 24); const uint8_t *idx = img + ioff, *pool = idx + count * 24;
    NSMutableDictionary *files = [NSMutableDictionary dictionary];
    for (uint64_t k = 1; k < count; k++) { const uint8_t *e = idx + k * 24; uint16_t nl; memcpy(&nl, e + 20, 2);
        files[[[NSString alloc] initWithBytes:pool + rd32(e + 16) length:nl encoding:NSUTF8StringEncoding]] = [NSValue valueWithRange:NSMakeRange((NSUInteger)rd64(e), (NSUInteger)rd64(e + 8))]; }
    NSArray *names = [[NSString stringWithContentsOfFile:@(argv[2]) encoding:NSUTF8StringEncoding error:nil] componentsSeparatedByString:@"\n"];
    int fc = atoi(argv[3]), fw = atoi(argv[4]), bw = atoi(argv[5]); const char *bq = argv[6], *nonce = argv[7];
    NSMutableArray *f = [NSMutableArray array], *b = [NSMutableArray array]; long k = 0;
    for (NSString *n in names) { if (!n.length) continue; NSValue *v = files[[n stringByAppendingString:@".metal"]]; if (!v) continue; NSRange r = v.rangeValue;
        NSString *s = [[NSString alloc] initWithBytes:img + r.location length:r.length encoding:NSUTF8StringEncoding]; if (!s) continue;
        s = [s stringByAppendingFormat:@"\n// mtlmix %s %ld\n", nonce, k++];
        if ((int)f.count < fc) [f addObject:s]; else [b addObject:s]; if (b.count >= 400) break; }
    g_fg = f; g_bg = b; g_dev = MTLCreateSystemDefaultDevice(); g_ms = calloc(f.count, sizeof *g_ms);
    { (void)compile(@"kernel void k(device float *a [[buffer(0)]]) { a[0] = 1; }"); }
    qos_class_t q = !strcmp(bq, "background") ? QOS_CLASS_BACKGROUND : QOS_CLASS_UTILITY;
    if (strcmp(bq, "none")) for (int w = 0; w < bw; w++) { pthread_attr_t at; pthread_attr_init(&at); pthread_attr_set_qos_class_np(&at, q, 0); pthread_t t; pthread_create(&t, &at, bg, NULL); pthread_detach(t); }
    if (strcmp(bq, "none")) usleep(1500000);   // the tail is busy before the draws come
    long b0 = atomic_load(&g_bdone);
    g_fdone = dispatch_semaphore_create(0); atomic_store(&g_fleft, fw); uint64_t t0 = now_ns();
    for (int w = 0; w < fw; w++) { pthread_attr_t at; pthread_attr_init(&at); pthread_attr_set_qos_class_np(&at, QOS_CLASS_USER_INITIATED, 0); pthread_t t; pthread_create(&t, &at, fg, NULL); pthread_detach(t); }
    dispatch_semaphore_wait(g_fdone, DISPATCH_TIME_FOREVER);
    double wall = (now_ns() - t0) / 1e6; long bd = atomic_load(&g_bdone) - b0; atomic_store(&g_stop, 1);
    NSUInteger n = f.count; double *s = malloc(n * sizeof *s); memcpy(s, g_ms, n * sizeof *s); double sum = 0; for (NSUInteger i = 0; i < n; i++) sum += s[i];
    qsort_b(s, n, sizeof *s, ^int(const void *x, const void *y) { double a = *(const double *)x, c = *(const double *)y; return a < c ? -1 : a > c; });
    printf("fg %lu compiles (user-initiated, %d workers) in %.0f ms: %.2f/s, p50 %.0f ms, p90 %.0f ms, mean %.0f ms; tail %d x %s: %ld compiles meanwhile (%.2f/s)\n",
           (unsigned long)n, fw, wall, n / (wall / 1e3), s[n / 2], s[n * 9 / 10], sum / n, bw, bq, bd, bd / (wall / 1e3));
    return 0;
} }
