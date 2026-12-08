// mtlqos: compile real Metal sources of a shader library image (DMROMFS1) with the options of the engine's source compiles (paches/0007 + engine-patches/0535:
// Relaxed math, preserved invariance, optimizationLevel Size, MSL 4.0 for vertex_value<), from W worker threads at a given QoS, and say how long they took.
// Each source gets a unique trailing comment so that Metal's compile cache never serves it (a cold compile, as on a phone's first play).
//   mtlqos <image> <names file> <count> <workers> <qos: ui|ui-init|default|utility|background> [nonce] [hold-ms]
// names file: one library name per line (<key>_b), the order in which to compile them. Prints per-compile times and the wall time.
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <pthread.h>
#include <pthread/qos.h>
#include <sys/mman.h>
#include <fcntl.h>
#include <unistd.h>
#include <mach/mach_time.h>
#include <stdatomic.h>

static uint64_t now_ns(void) { static mach_timebase_info_data_t tb; if (!tb.denom) mach_timebase_info(&tb); return mach_absolute_time() * tb.numer / tb.denom; }
static uint64_t rd64(const uint8_t *p) { uint64_t v; memcpy(&v, p, 8); return v; }
static uint32_t rd32(const uint8_t *p) { uint32_t v; memcpy(&v, p, 4); return v; }

static id<MTLDevice> g_dev;
static NSArray<NSString *> *g_srcs;
static double *g_ms;
static _Atomic long g_next, g_bad, g_left;
static dispatch_semaphore_t g_done;
static NSArray<NSString *> *g_preset;

static void *worker(void *arg) {
    (void)arg;
    NSUInteger n = g_srcs.count;
    for (;;) {
        long i = atomic_fetch_add(&g_next, 1); if (i >= (long)n) break;
        @autoreleasepool {
            NSString *s = g_srcs[(NSUInteger)i];
            MTLCompileOptions *o = [MTLCompileOptions new];
            o.mathMode = MTLMathModeRelaxed; o.preserveInvariance = YES; o.optimizationLevel = MTLLibraryOptimizationLevelSize;
            if ([s rangeOfString:@"vertex_value<"].location != NSNotFound) o.languageVersion = MTLLanguageVersion4_0;
            NSError *e = nil; uint64_t c0 = now_ns();
            id<MTLLibrary> lib = [g_dev newLibraryWithSource:s options:o error:&e];
            g_ms[i] = (now_ns() - c0) / 1e6;
            if (!lib) { atomic_fetch_add(&g_bad, 1); if (atomic_load(&g_bad) < 3) fprintf(stderr, "compile failed: %s\n", e.localizedDescription.UTF8String); }
        }
    }
    if (atomic_fetch_sub(&g_left, 1) == 1) dispatch_semaphore_signal(g_done);
    return NULL;
}

int main(int argc, char **argv) { @autoreleasepool {
    if (argc < 6) { fprintf(stderr, "usage: mtlqos <image> <names> <count> <workers> <qos> [nonce] [hold-ms]\n"); return 2; }
    BOOL isdir = NO; [NSFileManager.defaultManager fileExistsAtPath:@(argv[1]) isDirectory:&isdir];
    if (isdir) {   // a folder of <name>.metal files instead of an image
        NSArray<NSString *> *names = [[NSString stringWithContentsOfFile:@(argv[2]) encoding:NSUTF8StringEncoding error:nil] componentsSeparatedByString:@"\n"];
        int want = atoi(argv[3]); NSMutableArray *srcs = [NSMutableArray array]; const char *nonce = argc > 6 ? argv[6] : "x";
        for (NSString *nm in names) { if ((int)srcs.count >= want) break; NSString *k = [nm stringByTrimmingCharactersInSet:NSCharacterSet.whitespaceCharacterSet]; if (!k.length) continue;
            NSString *s = [NSString stringWithContentsOfFile:[@(argv[1]) stringByAppendingPathComponent:[k stringByAppendingString:@".metal"]] encoding:NSUTF8StringEncoding error:nil]; if (!s) continue;
            [srcs addObject:[s stringByAppendingFormat:@"\n// mtlqos nonce %s %lu\n", nonce, (unsigned long)srcs.count]]; }
        g_preset = srcs;
    }
    int fd = isdir ? -1 : open(argv[1], O_RDONLY); if (!isdir && fd < 0) { perror("image"); return 1; }
    NSMutableArray<NSString *> *srcs = [NSMutableArray array];
    int want = atoi(argv[3]), workers = atoi(argv[4]); const char *qs = argv[5];
    const char *nonce = argc > 6 ? argv[6] : "x";
    int hold_ms = argc > 7 ? atoi(argv[7]) : 0;
    qos_class_t q = !strcmp(qs, "ui") ? QOS_CLASS_USER_INTERACTIVE : !strcmp(qs, "ui-init") ? QOS_CLASS_USER_INITIATED : !strcmp(qs, "default") ? QOS_CLASS_DEFAULT
                  : !strcmp(qs, "utility") ? QOS_CLASS_UTILITY : QOS_CLASS_BACKGROUND;
    if (g_preset) [srcs addObjectsFromArray:g_preset];
    else {
    off_t sz = lseek(fd, 0, SEEK_END);
    const uint8_t *img = mmap(NULL, (size_t)sz, PROT_READ, MAP_PRIVATE, fd, 0);
    if (img == MAP_FAILED || memcmp(img, "DMROMFS1", 8)) { fprintf(stderr, "not a DMROMFS1 image\n"); return 1; }
    uint64_t ioff = rd64(img + 8), count = rd64(img + 24);
    const uint8_t *idx = img + ioff, *pool = idx + count * 24;
    NSMutableDictionary<NSString *, NSValue *> *files = [NSMutableDictionary dictionaryWithCapacity:(NSUInteger)count];
    for (uint64_t k = 1; k < count; k++) {
        const uint8_t *e = idx + k * 24; uint64_t a = rd64(e), b = rd64(e + 8); uint32_t no = rd32(e + 16); uint16_t nl; memcpy(&nl, e + 20, 2);
        NSString *nm = [[NSString alloc] initWithBytes:pool + no length:nl encoding:NSUTF8StringEncoding];
        files[nm] = [NSValue valueWithRange:NSMakeRange((NSUInteger)a, (NSUInteger)b)];
    }
    NSArray<NSString *> *names = [[NSString stringWithContentsOfFile:@(argv[2]) encoding:NSUTF8StringEncoding error:nil] componentsSeparatedByString:@"\n"];
    for (NSString *nm in names) {
        if ((int)srcs.count >= want) break;
        NSString *k = [nm stringByTrimmingCharactersInSet:NSCharacterSet.whitespaceCharacterSet]; if (!k.length) continue;
        NSValue *v = files[[k stringByAppendingString:@".metal"]]; if (!v) continue;
        NSRange r = v.rangeValue;
        NSString *s = [[NSString alloc] initWithBytes:img + r.location length:r.length encoding:NSUTF8StringEncoding]; if (!s) continue;
        [srcs addObject:[s stringByAppendingFormat:@"\n// mtlqos nonce %s %lu\n", nonce, (unsigned long)srcs.count]];
    }
    }
    g_dev = MTLCreateSystemDefaultDevice(); g_srcs = srcs;
    printf("device %s, maximumConcurrentCompilationTaskCount %lu, sources %lu, workers %d, qos %s (0x%x), pid %d\n", g_dev.name.UTF8String,
           (unsigned long)g_dev.maximumConcurrentCompilationTaskCount, (unsigned long)srcs.count, workers, qs, q, getpid());
    fflush(stdout);
    { MTLCompileOptions *o = [MTLCompileOptions new]; NSError *e = nil; (void)[g_dev newLibraryWithSource:@"kernel void k(device float *a [[buffer(0)]]) { a[0] = 1; }" options:o error:&e]; }
    if (hold_ms) usleep((useconds_t)hold_ms * 1000);
    NSUInteger n = srcs.count; g_ms = calloc(n ? n : 1, sizeof *g_ms); g_done = dispatch_semaphore_create(0); atomic_store(&g_left, workers);
    uint64_t t0 = now_ns();
    for (int w = 0; w < workers; w++) {
        pthread_attr_t at; pthread_attr_init(&at); pthread_attr_set_qos_class_np(&at, q, 0);
        pthread_t th; pthread_create(&th, &at, worker, NULL); pthread_detach(th);
    }
    dispatch_semaphore_wait(g_done, DISPATCH_TIME_FOREVER);
    double wall = (now_ns() - t0) / 1e6;
    double sum = 0; for (NSUInteger i = 0; i < n; i++) sum += g_ms[i];
    double *sorted = malloc(n * sizeof *sorted); memcpy(sorted, g_ms, n * sizeof *sorted);
    qsort_b(sorted, n, sizeof *sorted, ^int(const void *a, const void *b) { double x = *(const double *)a, y = *(const double *)b; return x < y ? -1 : x > y; });
    printf("compiled %lu (failed %ld) in %.0f ms wall: %.2f compiles/s; per compile mean %.1f ms, p50 %.1f, p90 %.1f, max %.1f; summed %.0f ms\n", (unsigned long)n, (long)atomic_load(&g_bad), wall,
           n / (wall / 1e3), sum / n, sorted[n / 2], sorted[n * 9 / 10], sorted[n - 1], sum);
    return 0;
} }
