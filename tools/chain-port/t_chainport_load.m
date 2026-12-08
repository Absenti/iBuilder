// t_chainport_load.m -- a shader library made by the app's Rust stage 3, loaded by the NEW host's own code on this Mac (docs/SHADER-CHAIN-PORT.md).
// It #includes the host's nvn_mtl.m (NVN_MTL_M: the copy load/prebuild_loadable.sh patched and compiled into the host, with paches/0007's compile of Metal SOURCE libraries), as the
// engine's own tests do (dm/gfx/tests, linked with the rest of the NVN layer and t_host_stubs.c), and asks it for every shader of the game's map: shader_load(<key>_b, stage) is what
// a draw asks (the json's chain against DMSH_CHAIN, the reflection's conversion to the host's tables -- nvn_refl_from_json, the ABI of every binding --, the library compiled from its
// MSL source with the host's options, the entry points the reflection names, the argument buffer layout against the reflection's), and for a vertex shader with pulling
// libraries pull_load. Every shader whose reflection the image holds must load; the others (failed in the build) must have no reflection.
//   t_chainport_load <pack dir: b-<chain>.img and shader_map.tsv> [every Nth shader, default 1] [--tamper]
// --tamper: one shader's reflection is laid beside the image (a loose file wins over the image, msl_data) with another chain's id: the host must refuse it by name.
#include NVN_MTL_M
#include <stdlib.h>
#include <unistd.h>

void *front_metal_layer(void) { return NULL; }
module_t *module_of(const void *p) { (void)p; return NULL; }
module_t *g_mod; int g_nmod;
void svc_thread_dump(void) {}
uint64_t now_ns(void) { return bp_now(); }

int main(int argc, char **argv) { @autoreleasepool {
    if (argc < 2) { fprintf(stderr, "usage: t_chainport_load <pack dir> [every Nth] [--tamper]\n"); return 2; }
    NSString *pack = @(argv[1]);
    long every = argc > 2 && argv[2][0] != '-' ? atol(argv[2]) : 1; if (every < 1) every = 1;
    int tamper = !strcmp(argv[argc - 1], "--tamper");
    mtl_init();
    g_msl_dir = [pack stringByAppendingFormat:@"/b-%s", DMSH_CHAIN];
    NSString *img = [g_msl_dir stringByAppendingString:@".img"];
    if (![NSFileManager.defaultManager fileExistsAtPath:img]) { printf("FAIL: no library image %s (the host loads only b-%s)\n", img.UTF8String, DMSH_CHAIN); return 1; }
    romfs_img *ri = romfs_image_open(img.fileSystemRepresentation);
    if (!ri) { printf("FAIL: the host's image reader refuses %s\n", img.UTF8String); return 1; }
    NSString *map = [NSString stringWithContentsOfFile:[pack stringByAppendingPathComponent:@"shader_map.tsv"] encoding:NSUTF8StringEncoding error:nil];
    if (!map) { printf("FAIL: no shader_map.tsv in %s\n", pack.UTF8String); return 1; }
    NSMutableArray<NSString *> *keys = [NSMutableArray new]; NSMutableArray<NSNumber *> *stages = [NSMutableArray new]; NSMutableArray<NSString *> *names = [NSMutableArray new];
    long row = 0;
    for (NSString *l in [map componentsSeparatedByString:@"\n"]) {
        NSArray *c = [l componentsSeparatedByString:@"\t"];
        if (c.count < 4 || [l hasPrefix:@"#"] || [c[0] isEqual:@"package"]) continue;
        if (row++ % every) continue;
        int st = stage_of(c[2]); if (st < 0) continue;
        [keys addObject:[c[3] stringByAppendingString:@"_b"]]; [stages addObject:@(st)]; [names addObject:c[2]];
    }
    NSString *tampered = nil;
    if (tamper) {   // the first shader whose reflection is in the image, with another chain's id, as a loose file
        for (NSString *k in keys) {
            NSData *d = msl_data([NSString stringWithFormat:@"%@/%@.json", g_msl_dir, k]);
            if (!d) continue;
            NSMutableDictionary *j = [[NSJSONSerialization JSONObjectWithData:d options:0 error:nil] mutableCopy];
            j[@"chain"] = @"6c53446391cc";
            [NSFileManager.defaultManager createDirectoryAtPath:g_msl_dir withIntermediateDirectories:YES attributes:nil error:nil];
            [[NSJSONSerialization dataWithJSONObject:j options:0 error:nil] writeToFile:[NSString stringWithFormat:@"%@/%@.json", g_msl_dir, k] atomically:YES];
            tampered = k; break;
        }
    }
    __block _Atomic long ok = 0, absent = 0, refused = 0, pulled = 0, pull_failed = 0;
    NSMutableDictionary<NSString *, NSNumber *> *by_stage = [NSMutableDictionary new]; NSMutableArray *bad = [NSMutableArray new]; os_unfair_lock lock = OS_UNFAIR_LOCK_INIT;
    __block os_unfair_lock *lk = &lock;
    uint64_t t0 = bp_now();
    dispatch_apply(keys.count, DISPATCH_APPLY_AUTO, ^(size_t i) { @autoreleasepool {
        NSString *k = keys[i]; int st = stages[i].intValue;
        BOOL has_json = msl_data([NSString stringWithFormat:@"%@/%@.json", g_msl_dir, k]) != nil;
        NvShader *o = shader_load(k, st, 0);
        // a pulling library (<key>_bp, dmsh_pull.py) is in the image only for a build that makes them (pulling 1): pull_load is asked only where there is one
        NSString *bk = [k stringByAppendingString:@"p"];
        BOOL has_bp = msl_data([NSString stringWithFormat:@"%@/%@.metal", g_msl_dir, bk]) || msl_data([NSString stringWithFormat:@"%@/%@.metallib", g_msl_dir, bk]);
        if (o && st == 0 && o->has_pull && !o->layer_out && has_bp) { pull_load(o); if (o->pfn) atomic_fetch_add(&pulled, 1); else atomic_fetch_add(&pull_failed, 1); }
        os_unfair_lock_lock(lk);
        if (o) { atomic_fetch_add(&ok, 1); by_stage[names[i]] = @(by_stage[names[i]].longValue + 1); }
        else if (!has_json) atomic_fetch_add(&absent, 1);
        else { atomic_fetch_add(&refused, 1); if (bad.count < 20) [bad addObject:k]; }
        os_unfair_lock_unlock(lk);
    } });
    double s = (double)(bp_now() - t0) / 1e9;
    printf("host chain %s: %lu shaders asked (every %ld of the map), %ld loaded, %ld without a library in the image (failed in the build, or not in a partial build), %ld refused; vertex pulling libraries (where the image has them) %ld loaded, %ld failed; %.1f s\n",
           DMSH_CHAIN, (unsigned long)keys.count, every, (long)ok, (long)absent, (long)refused, (long)pulled, (long)pull_failed, s);
    for (NSString *st in [by_stage.allKeys sortedArrayUsingSelector:@selector(compare:)]) printf("  %s %ld\n", st.UTF8String, by_stage[st].longValue);
    printf("sources compiled by the host: %ld, failed %ld\n", (long)atomic_load(&g_src_compiled), (long)atomic_load(&g_src_failed));
    if (tampered) {
        int refused_ok = [bad containsObject:tampered];
        printf("tamper: %s with chain 6c53446391cc: %s\n", tampered.UTF8String, refused_ok ? "refused by the host (expected)" : "NOT refused");
        [NSFileManager.defaultManager removeItemAtPath:[NSString stringWithFormat:@"%@/%@.json", g_msl_dir, tampered] error:nil];
        return refused_ok && refused == 1 && pull_failed == 0 && atomic_load(&g_src_failed) == 0 ? 0 : 1;
    }
    for (NSString *k in bad) printf("  refused: %s\n", k.UTF8String);
    return refused == 0 && pull_failed == 0 && atomic_load(&g_src_failed) == 0 && ok > 0 ? 0 : 1;
} }
