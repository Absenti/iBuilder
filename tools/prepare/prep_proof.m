// prep_proof.m -- « Préparer les shaders » proved on this Mac with the host's own code (docs/SHADERS-PREPARE.md). One executable, because Metal's compile cache belongs to the executable (the app's
// preparation and its game share it; two programs here would not):
//
//   prep_proof prepare <docs> <shaders root> <title id> <chain> <cap> <workers> <qos 0|1|2> <s-rows out>
//        the app's preparation: the Rust core (libibuilder_ffi: plan, workers, state file) driving the APP'S Swift compile (ios-app/.../ShaderPrepCompile.swift, compiled in as it is). Prints the
//        plan, the state each second and the end. Writes the S rows of the libraries it covered (what a game asks for first) to <s-rows out>.
//   prep_proof play <pack dir: shader_map.tsv + b-<chain>.img> <list: S rows> <threads>
//        the play-time path: the HOST's own prepare step (warm_start -> warm_prepare -> warm_task -> shader_load -> paches/0007 src_compile, from the host's own nvn_mtl.m, NVN_MTL_M) on those
//        rows, `threads` workers. Prints how many libraries it compiled from source and how long they took: a cache hit is a few ms, a miss hundreds.
//   prep_proof oracle <pack dir> <n>
//        the options oracle: n libraries compiled with the ENGINE's dm_prep_compile (engine-patches-next/0548) and then with the APP's Swift compile: the second must be a cache hit.
//   prep_proof oracle-rev <pack dir> <n>      the other way round (the app's first, the engine's second)
//   prep_proof pso <pack dir> <list: R/C/M rows> <threads> <archive dir|off>
//        the host's prepare step on pipeline rows (the pipelines through the MTLDevice as on iOS), with 0414's MTLBinaryArchive in <archive dir>: pipelines built, taken from the archive, time.
#include NVN_MTL_M
#include <stdlib.h>
#include <unistd.h>
#include "ibuilder.h"

void *front_metal_layer(void) { return NULL; }
module_t *module_of(const void *p) { (void)p; return NULL; }
module_t *g_mod; int g_nmod;
void svc_thread_dump(void) {}
uint64_t now_ns(void) { return bp_now(); }

extern void proof_register_swift_compiler(void);
extern uint32_t proof_swift_flags(void);
extern int32_t proof_swift_compile(const void *bytes, long length, int32_t sizeLevel, double *ms);

static double wall(void) { return bp_now() / 1e9; }

static int do_prepare(int argc, char **argv) {
    if (argc < 10) { fprintf(stderr, "prepare <docs> <shaders root> <title id> <chain> <cap> <workers> <qos> <s-rows out>\n"); return 2; }
    const char *docs = argv[2], *root = argv[3], *tid = argv[4], *chain = argv[5]; int cap = atoi(argv[6]), workers = atoi(argv[7]), qos = atoi(argv[8]); const char *out = argv[9];
    proof_register_swift_compiler();
    char buf[16384];
    ibuilder_prepare_plan(docs, root, tid, chain, "proof", proof_swift_flags() & 1, buf, sizeof buf);
    printf("plan: %s\n", buf);
    double t0 = wall();
    int rc = ibuilder_prepare_start(docs, root, tid, chain, "proof", cap, 0x7fffffff, workers, qos, proof_swift_flags());
    if (rc) { printf("start: %d\n", rc); return 1; }
    for (;;) {
        ibuilder_prepare_state(buf, sizeof buf);
        NSDictionary *s = [NSJSONSerialization JSONObjectWithData:[NSData dataWithBytes:buf length:strlen(buf)] options:0 error:nil];
        printf("  [%5.0f s] %s\n", wall() - t0, [NSString stringWithFormat:@"%@ %@/%@ compiled %@ hit %@ skipped %@ failed %@ workers %@", s[@"state"], s[@"done"], s[@"total"], s[@"compiled"], s[@"hit"], s[@"skipped"], s[@"failed"], s[@"workers"]].UTF8String);
        if (![s[@"state"] isEqual:@"running"] && ![s[@"state"] isEqual:@"paused"]) {
            printf("end: %s\n  %s (%.0f s wall; the compile times add up to %.0f s; %s compiles took a cache hit's time)\n", [s[@"state"] UTF8String], [s[@"message"] UTF8String], wall() - t0, [s[@"ms"] doubleValue] / 1000, [[s[@"hit"] description] UTF8String]);
            for (NSString *l in s[@"log"]) printf("  log: %s\n", l.UTF8String);
            break;
        }
        usleep(5000000);
    }
    ibuilder_prepare_clear();
    // the S rows of what it covered, from its state file
    NSString *st = [NSString stringWithContentsOfFile:[NSString stringWithFormat:@"%s/games/%s/prepare.tsv", docs, tid] encoding:NSUTF8StringEncoding error:nil];
    NSMutableString *rows = [NSMutableString string]; long n = 0;
    for (NSString *l in [st componentsSeparatedByString:@"\n"]) {
        NSArray *c = [l componentsSeparatedByString:@"\t"];
        if (c.count < 3 || [l hasPrefix:@"#"] || ![c[0] hasSuffix:@"_b.metal"] || [c[2] intValue] < 0) continue;
        [rows appendFormat:@"S\t%@\t0\n", [c[0] substringToIndex:[c[0] length] - 6]]; n++;
    }
    [rows writeToFile:@(out) atomically:YES encoding:NSUTF8StringEncoding error:nil];
    printf("%ld S rows written to %s\n", n, out);
    return 0;
}

static void reset_warm(void) {
    nvn_hm_clear(&g_pso, hm_rel); g_warm_items = [NSMutableArray array]; g_warm_dict = nil; g_warm_loads = nil;
    g_warm_started = 0; atomic_store(&g_warm_bg, 0); atomic_store(&g_warm_stop, 0); atomic_store(&g_warm_ready, 0); atomic_store(&g_warm_running, 0); atomic_store(&g_warm_done, 0);
    atomic_store(&g_sweep_warm, 0); atomic_store(&g_sweep_pairs, 0);
    g_warm_shaders = g_warm_rps = g_warm_mps = g_warm_cps = g_warm_skip_fz = g_warm_skip_stale = 0;
}

static int do_play(int argc, char **argv, int pso) {
    if (argc < 5) { fprintf(stderr, "play|pso <pack dir> <list> <threads> [archive dir|off]\n"); return 2; }
    NSString *pack = @(argv[2]);
    setenv("DM_NVN_SHMAP", [pack stringByAppendingPathComponent:@"shader_map.tsv"].UTF8String, 1); setenv("DM_MSL_DIR", argv[2], 1);
    setenv("DM_PSO_PREPARE", "1", 1); setenv("DM_PSO_PREPARE_THREADS", argv[4], 1); setenv("DM_NVN_PREDICT", "0", 1);
    setenv("DM_PSO_MTL4", "0", 1); setenv("DM_PSO_PREBUILD", "0", 1); setenv("DM_PSO_MANIFEST", argv[3], 1); setenv("DM_PSO_SEEN_FIRST", "0", 1);
    unsetenv("DM_PSO_USER"); unsetenv("DM_PSO_RECORD");
    const char *arch = pso && argc > 5 ? argv[5] : "off";
    if (strcmp(arch, "off")) { setenv("DM_SAVE", [NSString stringWithFormat:@"%s/save", arch].UTF8String, 1); setenv("DM_PSO_BINARY_DIR", arch, 1); setenv("DM_PSO_BINARY_ARCHIVE", "1", 1); setenv("DM_PSO_ARCHIVE", arch, 1); }
    else { unsetenv("DM_SAVE"); setenv("DM_PSO_ARCHIVE", "off", 1); setenv("DM_PSO_BINARY_ARCHIVE", "0", 1); }
    mtl_init(); shmap_read_once();
    printf("shader map: %lu keys; library %s.img; MTLDevice %s; %s workers\n", (unsigned long)g_shmap.count, g_msl_dir.UTF8String, g_dev.name.UTF8String, argv[4]);
    pso4_init();
    reset_warm();
    long c0 = atomic_load(&g_src_compiled); uint64_t ns0 = atomic_load(&g_src_ns);
    double t0 = wall(); warm_start(); double s = wall() - t0;
    long comp = atomic_load(&g_src_compiled) - c0; double cns = (atomic_load(&g_src_ns) - ns0) / 1e6;
    printf("%s: %.2f s wall; shaders %llu, render pipelines %llu, compute pipelines %llu, mesh %llu; libraries compiled from source %ld (%.0f ms summed over the workers, %.1f ms each), failed %llu\n",
           pso ? "pso" : "play", s, (unsigned long long)g_warm_shaders, (unsigned long long)g_warm_rps, (unsigned long long)g_warm_cps, (unsigned long long)g_warm_mps, comp, cns, comp ? cns / comp : 0.0,
           (unsigned long long)g_pre_warm_failed);
    if (pso && strcmp(arch, "off")) { mtl_arch_save(20000, 1); }
    return 0;
}

static int do_oracle(int argc, char **argv, int reverse) {
    if (argc < 4) { fprintf(stderr, "oracle <pack dir> <n>\n"); return 2; }
    NSString *img = [NSString stringWithFormat:@"%s/b-%s.img", argv[2], DMSH_CHAIN];
    romfs_img *ri = romfs_image_open(img.fileSystemRepresentation);
    if (!ri) { printf("FAIL: no image %s\n", img.UTF8String); return 1; }
    int n = atoi(argv[3]); int got = 0, hits_ok = 0; double sum_first = 0, sum_second = 0;
    NSString *map = [NSString stringWithContentsOfFile:[NSString stringWithFormat:@"%s/shader_map.tsv", argv[2]] encoding:NSUTF8StringEncoding error:nil];
    for (NSString *l in [map componentsSeparatedByString:@"\n"]) {
        if (got >= n) break;
        NSArray *c = [l componentsSeparatedByString:@"\t"];
        if (c.count < 4 || [l hasPrefix:@"#"] || [c[0] isEqual:@"package"]) continue;
        NSString *name = [c[3] stringByAppendingString:@"_b.metal"];
        const img_ent *x = msl_image_find(ri, name.UTF8String);
        if (!x) continue;
        NSMutableData *d = [NSMutableData dataWithLength:(NSUInteger)x->b];
        if (!romfs_image_read(ri->fd, d.mutableBytes, (size_t)x->b, (off_t)x->a)) continue;
        // a comment makes the source unique (the cache is keyed by the text): both sides compile THIS text
        NSMutableData *u = [NSMutableData dataWithData:[[NSString stringWithFormat:@"// oracle %u %u\n", arc4random(), arc4random()] dataUsingEncoding:NSUTF8StringEncoding]]; [u appendData:d];
        double m1 = 0, m2 = 0; int r1, r2;
        if (!reverse) { r1 = dm_prep_compile(u.bytes, u.length, 0, &m1); r2 = proof_swift_compile(u.bytes, (long)u.length, 1, &m2); }
        else { r1 = proof_swift_compile(u.bytes, (long)u.length, 1, &m1); r2 = dm_prep_compile(u.bytes, u.length, 0, &m2); }
        got++; sum_first += m1; sum_second += m2;
        if (!r1 && !r2 && (m1 < 25 || m2 < m1 * 0.5)) hits_ok++;
    }
    printf("oracle%s: %d libraries, first compile %s %.1f ms each on average, second compile %s %.1f ms each: %d of %d are cache hits\n", reverse ? "-rev" : "", got, reverse ? "(app)" : "(engine)", got ? sum_first / got : 0,
           reverse ? "(engine)" : "(app)", got ? sum_second / got : 0, hits_ok, got);
    return got > 0 && hits_ok == got ? 0 : 1;
}

// the host's own library compile (lib_from_source -> paches/0007 src_compile), one library at a time, each timed: the distribution a game's first session meets, library by library
static int cmpd(const void *a, const void *b) { double x = *(const double *)a, y = *(const double *)b; return x < y ? -1 : x > y; }
static int do_lib(int argc, char **argv) {
    if (argc < 5) { fprintf(stderr, "lib <pack dir> <list: S rows> <threads>\n"); return 2; }
    mtl_init();
    NSString *pack = @(argv[2]);
    g_msl_dir = [pack stringByAppendingFormat:@"/b-%s", DMSH_CHAIN];
    NSString *list = [NSString stringWithContentsOfFile:@(argv[3]) encoding:NSUTF8StringEncoding error:nil];
    NSMutableArray<NSString *> *names = [NSMutableArray array];
    for (NSString *l in [list componentsSeparatedByString:@"\n"]) { NSArray *c = [l componentsSeparatedByString:@"\t"]; if (c.count >= 2 && [c[0] isEqual:@"S"]) [names addObject:[c[1] stringByAppendingString:@".metal"]]; }
    NSUInteger n = names.count; double *ms = calloc(n, sizeof *ms); int threads = atoi(argv[4]); if (threads < 1) threads = 1;
    dispatch_semaphore_t sem = dispatch_semaphore_create(threads); dispatch_group_t g = dispatch_group_create();
    const char *qe = getenv("PROOF_QOS");   // utility (default), user-initiated, background
    dispatch_queue_t q = dispatch_get_global_queue(qe && !strcmp(qe, "user-initiated") ? QOS_CLASS_USER_INITIATED : qe && !strcmp(qe, "background") ? QOS_CLASS_BACKGROUND : QOS_CLASS_UTILITY, 0);
    double t0 = wall();
    for (NSUInteger i = 0; i < n; i++) {
        dispatch_semaphore_wait(sem, DISPATCH_TIME_FOREVER);
        dispatch_group_async(g, q, ^{ @autoreleasepool {
            NSData *d = msl_data([NSString stringWithFormat:@"%@/%@", g_msl_dir, names[i]]);
            uint64_t ns0 = atomic_load(&g_src_ns); NSError *err = nil; uint64_t t = bp_now();
            id<MTLLibrary> lib = d ? lib_from_source(names[i], d, &err) : nil;
            (void)ns0; ms[i] = lib ? (bp_now() - t) / 1e6 : -1;
        } dispatch_semaphore_signal(sem); });
    }
    dispatch_group_wait(g, DISPATCH_TIME_FOREVER);
    double wallt = wall() - t0, sum = 0; int hit = 0, miss = 0, bad = 0; NSUInteger k = 0; double *ok = calloc(n, sizeof *ok);
    for (NSUInteger i = 0; i < n; i++) { if (ms[i] < 0) { bad++; continue; } ok[k++] = ms[i]; sum += ms[i]; if (ms[i] <= 25) hit++; else miss++; }
    qsort(ok, k, sizeof *ok, cmpd);
    printf("lib: %lu libraries through the host's src_compile in %.1f s wall (%d threads): %d took a cache hit's time (<= 25 ms), %d compiled (> 25 ms), %d failed; %.1f ms each on average, median %.1f ms, 90th percentile %.1f ms\n",
           (unsigned long)n, wallt, threads, hit, miss, bad, k ? sum / k : 0, k ? ok[k / 2] : 0, k ? ok[k * 9 / 10] : 0);
    return 0;
}

// the app's / the engine's dm_prep_compile first, then the HOST's own compile path (lib_from_source -> paches/0007 src_compile with 0535's options), as a draw's library load makes it
static int do_oracle3(int argc, char **argv, int app_first) {
    if (argc < 4) { fprintf(stderr, "oracle3 <pack dir> <n>\n"); return 2; }
    mtl_init();   // the host's compile uses its own device (g_dev)
    NSString *img = [NSString stringWithFormat:@"%s/b-%s.img", argv[2], DMSH_CHAIN];
    romfs_img *ri = romfs_image_open(img.fileSystemRepresentation);
    if (!ri) { printf("FAIL: no image %s\n", img.UTF8String); return 1; }
    int n = atoi(argv[3]); int got = 0, hits_ok = 0; double sum_first = 0, sum_host = 0;
    NSString *map = [NSString stringWithContentsOfFile:[NSString stringWithFormat:@"%s/shader_map.tsv", argv[2]] encoding:NSUTF8StringEncoding error:nil];
    for (NSString *l in [map componentsSeparatedByString:@"\n"]) {
        if (got >= n) break;
        NSArray *c = [l componentsSeparatedByString:@"\t"];
        if (c.count < 4 || [l hasPrefix:@"#"] || [c[0] isEqual:@"package"]) continue;
        NSString *name = [c[3] stringByAppendingString:@"_b.metal"];
        const img_ent *x = msl_image_find(ri, name.UTF8String);
        if (!x) continue;
        NSMutableData *d = [NSMutableData dataWithLength:(NSUInteger)x->b];
        if (!romfs_image_read(ri->fd, d.mutableBytes, (size_t)x->b, (off_t)x->a)) continue;
        NSMutableData *u = [NSMutableData dataWithData:[[NSString stringWithFormat:@"// oracle3 %u %u\n", arc4random(), arc4random()] dataUsingEncoding:NSUTF8StringEncoding]]; [u appendData:d];
        double m1 = 0; int r1 = app_first ? proof_swift_compile(u.bytes, (long)u.length, 1, &m1) : dm_prep_compile(u.bytes, u.length, 0, &m1);
        uint64_t ns0 = atomic_load(&g_src_ns); NSError *err = nil;
        id<MTLLibrary> lib = lib_from_source(name, u, &err);
        double m2 = (atomic_load(&g_src_ns) - ns0) / 1e6;
        got++; sum_first += m1; sum_host += m2;
        if (!r1 && lib && (m1 < 25 || m2 < m1 * 0.5)) hits_ok++;
    }
    printf("oracle3 (%s first, then the host's src_compile): %d libraries, first %.1f ms each, the host's compile %.1f ms each: %d of %d are cache hits for the host\n", app_first ? "app" : "engine dm_prep_compile", got, got ? sum_first / got : 0, got ? sum_host / got : 0, hits_ok, got);
    return got > 0 && hits_ok == got ? 0 : 1;
}

int main(int argc, char **argv) { @autoreleasepool {
    setvbuf(stdout, NULL, _IOLBF, 0);
    if (argc < 2) { fprintf(stderr, "prepare | play | pso | oracle | oracle-rev (see the head of this file)\n"); return 2; }
    if (!strcmp(argv[1], "prepare")) return do_prepare(argc, argv);
    if (!strcmp(argv[1], "play")) return do_play(argc, argv, 0);
    if (!strcmp(argv[1], "pso")) return do_play(argc, argv, 1);
    if (!strcmp(argv[1], "oracle")) return do_oracle(argc, argv, 0);
    if (!strcmp(argv[1], "oracle-rev")) return do_oracle(argc, argv, 1);
    if (!strcmp(argv[1], "lib")) return do_lib(argc, argv);
    if (!strcmp(argv[1], "oracle3")) return do_oracle3(argc, argv, 0);
    if (!strcmp(argv[1], "oracle3-app")) return do_oracle3(argc, argv, 1);
    return 2;
} }
