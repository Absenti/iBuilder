// t_oot_prepare: the engine's own prepare step (warm_start -> warm_prepare -> warm_task, the iOS host's code: 0401..0545 + paches/0007, libraries compiled from Metal SOURCE,
// pipelines through the MTLDevice as on iOS: DM_PSO_MTL4=0) on a real game's library and prewarm rows, on this Mac's GPU. Two passes in one process:
//   1. the S rows of OOT_LIST_S (libraries: newLibraryWithSource, cold unless Metal's cache has them),
//   2. the R / C / M rows of OOT_LIST_P (their libraries are compiled by pass 1 and served from paches/0007's in-process table, so this pass is the pipelines' time).
// Environment: OOT_PACK=<pack folder: shader_map.tsv, b-<chain>.img>, OOT_LIST_S, OOT_LIST_P, DM_PSO_PREPARE_THREADS=<n>.
#include "../nvn/nvn_mtl.m"
#include <unistd.h>
void *front_metal_layer(void) { return NULL; }
module_t *module_of(const void *p) { (void)p; return NULL; }
module_t *g_mod; int g_nmod;
void svc_thread_dump(void) {}
uint64_t now_ns(void) { return bp_now(); }
static void reset_warm(void) {
    nvn_hm_clear(&g_pso, hm_rel); g_warm_items = [NSMutableArray array]; g_warm_dict = nil; g_warm_loads = nil;
    g_warm_started = 0; atomic_store(&g_warm_bg, 0); atomic_store(&g_warm_stop, 0); atomic_store(&g_warm_ready, 0); atomic_store(&g_warm_running, 0); atomic_store(&g_warm_done, 0);
    atomic_store(&g_sweep_warm, 0); atomic_store(&g_sweep_pairs, 0);
    g_warm_shaders = g_warm_rps = g_warm_mps = g_warm_cps = g_warm_skip_fz = g_warm_skip_stale = 0;
}
static double pass(const char *list, const char *what) {
    reset_warm(); setenv("DM_PSO_MANIFEST", list, 1);
    long c0 = atomic_load(&g_src_compiled); uint64_t ns0 = atomic_load(&g_src_ns);
    uint64_t t0 = bp_now(); warm_start(); double s = (bp_now() - t0) / 1e9;
    long comp = atomic_load(&g_src_compiled) - c0; double cns = (atomic_load(&g_src_ns) - ns0) / 1e6;
    printf("%s: %.2f s wall; shaders %llu, render pipelines %llu, compute pipelines %llu, mesh %llu; libraries compiled from source %ld (%.0f ms summed over the workers, %.1f ms each), failed loads/pipelines %llu\n",
           what, s, (unsigned long long)g_warm_shaders, (unsigned long long)g_warm_rps, (unsigned long long)g_warm_cps, (unsigned long long)g_warm_mps, comp, cns, comp ? cns / comp : 0.0,
           (unsigned long long)g_pre_warm_failed);
    return s;
}
int main(void) { @autoreleasepool {
    setvbuf(stdout, NULL, _IOLBF, 0);
    const char *pack = getenv("OOT_PACK"), *ls = getenv("OOT_LIST_S"), *lp = getenv("OOT_LIST_P");
    if (!pack || !ls || !lp) { fprintf(stderr, "OOT_PACK, OOT_LIST_S, OOT_LIST_P\n"); return 2; }
    setenv("DM_NVN_SHMAP", [@(pack) stringByAppendingPathComponent:@"shader_map.tsv"].UTF8String, 1); setenv("DM_MSL_DIR", pack, 1);
    setenv("DM_PSO_PREPARE", "1", 1); setenv("DM_PSO_ARCHIVE", "off", 1); setenv("DM_PSO_BINARY_ARCHIVE", "0", 1); setenv("DM_NVN_PREDICT", "0", 1);
    setenv("DM_PSO_MTL4", "0", 1); setenv("DM_PSO_PREBUILD", "0", 1); unsetenv("DM_SAVE"); unsetenv("DM_PSO_USER"); unsetenv("DM_PSO_RECORD");
    mtl_init(); shmap_read_once();
    printf("shader map: %lu keys; library %s.img; MTLDevice %s; prepare workers %s\n", (unsigned long)g_shmap.count, g_msl_dir.UTF8String, g_dev.name.UTF8String, getenv("DM_PSO_PREPARE_THREADS") ?: "(the active cores)");
    pso4_init();
    pass(ls, "pass 1 (S rows: libraries)");
    pass(lp, "pass 2 (R / C / M rows: pipelines, libraries already compiled)");
    return 0;
} }
