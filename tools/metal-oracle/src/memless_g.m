// memless_g.m — tests G and H, for engine-patches/0543 (the memoryless promotion of depth / depth-stencil targets) and 0544 (its A/B capture).
// #included by main.m (it uses main.m's statics: gDev, newCB, inspect, inspect4, readback, P, fnv1a, distinctColors, compareBytes, gQ4, initMetal4, newCB4).
//
// What 0543 encodes, and what was never measured before it:
//   G   the engine's own form, Metal 4 (MTL4CommandQueue, MTL4RenderPassDescriptor, an argument table, a residency set, the engine's DEFERRED store: storeAction Unknown at
//       creation, then setDepthStoreAction: / setStencilStoreAction: / setColorStoreAction: at the end of the pass, which is sd_finish), with a memoryless target in place of the
//       private one:
//         G_d32   Depth32Float, Clear, Unknown -> DontCare                                 vs private Clear, Unknown -> Store
//         G_ds    Depth32Float_Stencil8 on BOTH slots (one texture, as rp_begin_ex_ attaches it), draws that write the stencil and draws that test it, in the pass
//         G_ms    4x colour + 4x depth, both memoryless, the colour resolved in the pass (0542's fused form): Unknown -> MultisampleResolve, depth Unknown -> DontCare
//         G_d32_res  G_d32 with the memoryless texture added to the residency set, as the engine's res_add does for every texture it makes: refused by the
//                    validation layer ("residency sets do not support memoryless resources"), so 0543 makes its memoryless twins outside res_add
//       Each compares the colour output with memcmp; each memoryless command buffer must give no error and no log line.
//   G_usage  memoryless Depth32Float_Stencil8 with usage RenderTarget | ShaderRead | PixelFormatView (tex_desc's usage for that format): made or refused? (0543 makes the twin with
//            RenderTarget alone either way)
//   H   the private twin's memory, since a promoted target keeps its private texture registered (every other path of the engine still resolves to it):
//         H_tex / H_heap   phys_footprint and currentAllocatedSize of a 64 MB private Depth32Float texture (own allocation / alone in a placement heap, rh_place's form): made, written,
//                          setPurgeableState:Empty, setPurgeableState:NonVolatile, written again and read back (is it usable after?)
//         H_read           a blit and a sample of a texture whose state is Empty: what the GPU does (the case of a read 0543 failed to intercept)
//
// Run alone: ./build/metal-oracle --test G_d32 (etc.), or the whole oracle.
#include <mach/mach.h>

static uint64_t gFootprint(void) {
    task_vm_info_data_t vi; mach_msg_type_number_t n = TASK_VM_INFO_COUNT;
    if (task_info(mach_task_self(), TASK_VM_INFO, (task_info_t)&vi, &n) != KERN_SUCCESS) return 0;
    return vi.phys_footprint;
}
static id<MTLLibrary> gLib(void) {
    static id<MTLLibrary> lib; if (lib) return lib;
    NSError *e = nil;
    lib = [gDev newLibraryWithSource:@"#include <metal_stdlib>\nusing namespace metal;\n"
        "struct V { float4 p [[position]]; };\n"
        "vertex V g_vs(uint vid [[vertex_id]], constant float4 *t [[buffer(0)]]) { V o; o.p = t[vid]; return o; }\n"
        "fragment float4 g_fs(V in [[stage_in]], constant float4 &c [[buffer(1)]]) { return c; }\n"
        "fragment float4 g_fs_tex(V in [[stage_in]], texture2d<float> t [[texture(0)]]) { return float4(t.read(uint2(in.p.xy) % uint2(t.get_width(), t.get_height())).r, 0, 0, 1); }\n"
        options:nil error:&e];
    if (!lib) P("  library failed: %s\n", e.localizedDescription.UTF8String);
    return lib;
}
static id<MTLRenderPipelineState> gPSO(MTLPixelFormat cf, NSUInteger samples, MTLPixelFormat df, MTLPixelFormat sf, NSString *fs) {
    MTLRenderPipelineDescriptor *pd = [MTLRenderPipelineDescriptor new];
    pd.vertexFunction = [gLib() newFunctionWithName:@"g_vs"]; pd.fragmentFunction = [gLib() newFunctionWithName:fs ?: @"g_fs"];
    pd.colorAttachments[0].pixelFormat = cf; pd.rasterSampleCount = samples;
    pd.depthAttachmentPixelFormat = df; pd.stencilAttachmentPixelFormat = sf;
    NSError *e = nil; id<MTLRenderPipelineState> p = [gDev newRenderPipelineStateWithDescriptor:pd error:&e];
    if (!p) P("  pipeline failed: %s\n", e.localizedDescription.UTF8String);
    return p;
}
static id<MTLTexture> gTex(MTLPixelFormat f, NSUInteger w, NSUInteger h, NSUInteger samples, MTLTextureUsage u, MTLStorageMode sm) {
    MTLTextureDescriptor *d = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:f width:w height:h mipmapped:NO];
    d.textureType = samples > 1 ? MTLTextureType2DMultisample : MTLTextureType2D; d.sampleCount = samples; d.mipmapLevelCount = 1;
    d.usage = u; d.storageMode = sm;
    return [gDev newTextureWithDescriptor:d];
}
typedef struct { BOOL ok; CBCheck cb; NSData *px; } GResult;
// kind 0 G_d32, 1 G_ds, 2 G_ms. memless: the depth (and for G_ms the colour) target memoryless; res: the memoryless textures in the residency set
static GResult gRun(int kind, int scene, BOOL memless, BOOL res) API_AVAILABLE(macos(26.0)) {
    GResult r = {0};
    MTLStorageMode sm = memless ? MTLStorageModeMemoryless : MTLStorageModePrivate;
    NSUInteger ns = kind == 2 ? 4 : 1;
    MTLPixelFormat df = kind == 1 ? MTLPixelFormatDepth32Float_Stencil8 : MTLPixelFormatDepth32Float;
    id<MTLTexture> ds = gTex(df, W, H, ns, MTLTextureUsageRenderTarget, sm);
    id<MTLTexture> out = gTex(MTLPixelFormatRGBA8Unorm, W, H, 1, MTLTextureUsageRenderTarget | MTLTextureUsageShaderRead, MTLStorageModePrivate);
    id<MTLTexture> ms = kind == 2 ? gTex(MTLPixelFormatRGBA8Unorm, W, H, 4, MTLTextureUsageRenderTarget, sm) : nil;
    id<MTLRenderPipelineState> pso = gPSO(MTLPixelFormatRGBA8Unorm, ns, df, kind == 1 ? df : MTLPixelFormatInvalid, nil);
    if (!ds || !out || (kind == 2 && !ms) || !pso) { P("  creation failed (depth %p out %p ms %p pso %p)\n", (__bridge void *)ds, (__bridge void *)out, (__bridge void *)ms, (__bridge void *)pso); return r; }
    MTLDepthStencilDescriptor *dd = [MTLDepthStencilDescriptor new]; dd.depthCompareFunction = MTLCompareFunctionLess; dd.depthWriteEnabled = YES;
    if (kind == 1) { MTLStencilDescriptor *s = [MTLStencilDescriptor new]; s.stencilCompareFunction = MTLCompareFunctionAlways; s.depthStencilPassOperation = MTLStencilOperationReplace; s.readMask = s.writeMask = 0xff; dd.frontFaceStencil = dd.backFaceStencil = s; }
    id<MTLDepthStencilState> dss_write = [gDev newDepthStencilStateWithDescriptor:dd];
    if (kind == 1) { MTLStencilDescriptor *s = [MTLStencilDescriptor new]; s.stencilCompareFunction = MTLCompareFunctionEqual; s.depthStencilPassOperation = MTLStencilOperationKeep; s.readMask = s.writeMask = 0xff; dd.frontFaceStencil = dd.backFaceStencil = s; dd.depthCompareFunction = MTLCompareFunctionAlways; dd.depthWriteEnabled = NO; }
    id<MTLDepthStencilState> dss_test = [gDev newDepthStencilStateWithDescriptor:dd];
    float tri[F_MAXTRI][3][4], col[F_MAXTRI][4]; int n = fScene(scene, tri, col);
    id<MTLBuffer> args = [gDev newBufferWithLength:(NSUInteger)(n + 1) * 64 options:MTLResourceStorageModeShared];
    for (int i = 0; i < n; i++) { memcpy((uint8_t *)args.contents + i * 64, tri[i], 48); memcpy((uint8_t *)args.contents + i * 64 + 48, col[i], 16); }
    { float big[3][4] = {{-1, -1, 0.5f, 1}, {3, -1, 0.5f, 1}, {-1, 3, 0.5f, 1}}, c[4] = {0.2f, 0.9f, 0.4f, 1}; memcpy((uint8_t *)args.contents + n * 64, big, 48); memcpy((uint8_t *)args.contents + n * 64 + 48, c, 16); }
    MTL4ArgumentTableDescriptor *ad = [MTL4ArgumentTableDescriptor new]; ad.maxBufferBindCount = 2;
    NSError *e = nil;
    id<MTL4ArgumentTable> vt = [gDev newArgumentTableWithDescriptor:ad error:&e], ft = [gDev newArgumentTableWithDescriptor:ad error:&e];
    MTLResidencySetDescriptor *rd = [MTLResidencySetDescriptor new]; rd.initialCapacity = 8;
    id<MTLResidencySet> rs = [gDev newResidencySetWithDescriptor:rd error:&e];
    if (!vt || !ft || !rs) { P("  MTL4 setup failed: %s\n", e.localizedDescription.UTF8String); return r; }
    [rs addAllocation:out]; [rs addAllocation:args];
    if (!memless || res) { [rs addAllocation:ds]; if (ms) [rs addAllocation:ms]; }
    [rs commit];
    r.ok = YES;
    id<MTL4CommandBuffer> cb = newCB4();
    MTL4RenderPassDescriptor *rp = [MTL4RenderPassDescriptor new];
    MTLRenderPassColorAttachmentDescriptor *c = rp.colorAttachments[0];
    c.texture = kind == 2 ? ms : out; c.loadAction = MTLLoadActionClear; c.clearColor = MTLClearColorMake(0, 0, 0, 1);
    c.storeAction = MTLStoreActionUnknown; if (kind == 2) c.resolveTexture = out;
    rp.depthAttachment.texture = ds; rp.depthAttachment.loadAction = MTLLoadActionClear; rp.depthAttachment.clearDepth = 1.0; rp.depthAttachment.storeAction = MTLStoreActionUnknown;
    if (kind == 1) { rp.stencilAttachment.texture = ds; rp.stencilAttachment.loadAction = MTLLoadActionClear; rp.stencilAttachment.clearStencil = 0; rp.stencilAttachment.storeAction = MTLStoreActionUnknown; }
    id<MTL4RenderCommandEncoder> enc = [cb renderCommandEncoderWithDescriptor:rp];
    [enc barrierAfterQueueStages:MTLStageAll beforeStages:MTLStageAll visibilityOptions:MTL4VisibilityOptionDevice];
    [enc setRenderPipelineState:pso]; [enc setCullMode:MTLCullModeNone];
    [enc setArgumentTable:vt atStages:MTLRenderStageVertex]; [enc setArgumentTable:ft atStages:MTLRenderStageFragment];
    [enc setDepthStencilState:dss_write]; [enc setStencilReferenceValue:1];
    int first = kind == 1 ? n / 2 : n;   // G_ds: half the triangles write stencil 1 where they pass the depth test; then a full-screen triangle drawn where the stencil is 1; then the rest
    for (int i = 0; i < first; i++) { [vt setAddress:args.gpuAddress + (uint64_t)i * 64 atIndex:0]; [ft setAddress:args.gpuAddress + (uint64_t)i * 64 + 48 atIndex:1]; [enc drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3]; }
    if (kind == 1) {
        [enc setDepthStencilState:dss_test];
        [vt setAddress:args.gpuAddress + (uint64_t)n * 64 atIndex:0]; [ft setAddress:args.gpuAddress + (uint64_t)n * 64 + 48 atIndex:1]; [enc drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
        [enc setDepthStencilState:dss_write];
        for (int i = first; i < n; i++) { [vt setAddress:args.gpuAddress + (uint64_t)i * 64 atIndex:0]; [ft setAddress:args.gpuAddress + (uint64_t)i * 64 + 48 atIndex:1]; [enc drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3]; }
    }
    // sd_finish: the deferred stores
    if (kind == 2) [enc setColorStoreAction:memless ? MTLStoreActionMultisampleResolve : MTLStoreActionStoreAndMultisampleResolve atIndex:0];
    else [enc setColorStoreAction:MTLStoreActionStore atIndex:0];
    [enc setDepthStoreAction:memless ? MTLStoreActionDontCare : MTLStoreActionStore];
    if (kind == 1) [enc setStencilStoreAction:memless ? MTLStoreActionDontCare : MTLStoreActionStore];
    [enc barrierAfterStages:MTLStageAll beforeQueueStages:MTLStageAll visibilityOptions:MTL4VisibilityOptionDevice];
    [enc endEncoding];
    r.cb = inspect4(cb, rs);
    r.px = readback(out);
    return r;
}
static const char *kGName[3] = {"G_d32", "G_ds", "G_ms"};
static int testG(int kind, BOOL res) {
    if (!initMetal4()) { P("RESULT|%s|NOT_EXECUTABLE|no Metal 4 queue\n", kGName[kind]); return 1; }
    if (@available(macOS 26.0, *)) {
        int bad = 0;
        P("\n== TEST %s%s: %s, Metal 4 encoders, deferred stores (Unknown at creation, set at the pass end as sd_finish does)%s ==\n", kGName[kind], res ? "_res" : "",
          kind == 0 ? "Depth32Float memoryless (Clear / DontCare) vs private (Clear / Store)" : kind == 1 ? "Depth32Float_Stencil8 memoryless on the depth AND stencil slots, stencil written then tested in the pass" :
          "4x colour + 4x depth memoryless, colour resolved in the pass (MultisampleResolve) vs private (StoreAndMultisampleResolve + Store)",
          res ? ", memoryless textures in the residency set" : ", memoryless textures NOT in the residency set");
        for (int scene = 0; scene < 3; scene++) {
            P("  --- scene %d ---\n", scene);
            GResult a = gRun(kind, scene, NO, YES), b = gRun(kind, scene, YES, res);
            if (!a.ok || !b.ok) { P("RESULT|%s%s_s%d|NOT_EXECUTABLE|creation failed\n", kGName[kind], res ? "_res" : "", scene); return 1; }
            int d = compareBytes(a.px, b.px);
            NSUInteger dc = distinctColors(b.px.bytes);
            int clean = !a.cb.error && !b.cb.error && !a.cb.logStateCount && !b.cb.logStateCount;
            P("    private     sha=%016llx colours=%lu\n    memoryless  sha=%016llx colours=%lu\n", (unsigned long long)fnv1a(a.px.bytes, BYTES), (unsigned long)distinctColors(a.px.bytes),
              (unsigned long long)fnv1a(b.px.bytes, BYTES), (unsigned long)dc);
            int fail = d != 0 || !clean || dc < 2;
            bad |= fail;
            P("RESULT|%s%s_s%d|%s|diff=%d colours=%lu clean=%d\n", kGName[kind], res ? "_res" : "", scene, fail ? "FAIL" : "PASS", d, (unsigned long)dc, clean);
        }
        return bad;
    }
    return 1;
}
static int testGusage(void) {
    MTLTextureDescriptor *d = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatDepth32Float_Stencil8 width:W height:H mipmapped:NO];
    d.storageMode = MTLStorageModeMemoryless; d.usage = MTLTextureUsageRenderTarget | MTLTextureUsageShaderRead | MTLTextureUsagePixelFormatView;
    P("\n== TEST G_usage: memoryless Depth32Float_Stencil8 with tex_desc's usage (RenderTarget | ShaderRead | PixelFormatView) ==\n");
    id<MTLTexture> t = [gDev newTextureWithDescriptor:d];
    P("  created: %s (usage %#lx, allocatedSize %lu)\n", t ? "yes" : "no", (unsigned long)(t ? t.usage : 0), (unsigned long)(t ? t.allocatedSize : 0));
    d.usage = MTLTextureUsageRenderTarget; id<MTLTexture> t2 = [gDev newTextureWithDescriptor:d];
    P("  usage RenderTarget alone: created %s, allocatedSize %lu\n", t2 ? "yes" : "no", (unsigned long)(t2 ? t2.allocatedSize : 0));
    P("RESULT|G_usage|%s|rt_sr_pfv=%s rt=%s allocatedSize=%lu\n", t2 ? "MEASURED" : "FAIL", t ? "made" : "refused", t2 ? "made" : "refused", (unsigned long)(t2 ? t2.allocatedSize : 0));
    return t2 ? 0 : 1;
}
// A clear of a depth texture in a pass of its own, then (in a command buffer of its own: a placement heap's textures are untracked, so two encoders of one command
// buffer would need a fence) a blit of its last row into a buffer: the clear value back, or not
static int hClearAndCheck(id<MTLTexture> t, float v, const char *label) {
    id<MTLCommandBuffer> cc = newCB();
    MTLRenderPassDescriptor *rp = [MTLRenderPassDescriptor renderPassDescriptor];
    rp.depthAttachment.texture = t; rp.depthAttachment.loadAction = MTLLoadActionClear; rp.depthAttachment.clearDepth = v; rp.depthAttachment.storeAction = MTLStoreActionStore;
    [[cc renderCommandEncoderWithDescriptor:rp] endEncoding];
    CBCheck c0 = inspect(cc);
    id<MTLCommandBuffer> cb = newCB();
    id<MTLBuffer> buf = [gDev newBufferWithLength:t.width * 4 options:MTLResourceStorageModeShared];
    id<MTLBlitCommandEncoder> b = [cb blitCommandEncoder];
    [b copyFromTexture:t sourceSlice:0 sourceLevel:0 sourceOrigin:MTLOriginMake(0, t.height - 1, 0) sourceSize:MTLSizeMake(t.width, 1, 1) toBuffer:buf destinationOffset:0 destinationBytesPerRow:t.width * 4 destinationBytesPerImage:t.width * 4];
    [b endEncoding];
    CBCheck c = inspect(cb);
    const float *f = buf.contents; int ok = c.status == MTLCommandBufferStatusCompleted && !c.error && !c.logCount && c0.status == MTLCommandBufferStatusCompleted && !c0.error;
    for (NSUInteger i = 0; i < t.width && ok; i++) ok = f[i] == v;
    P("    %s: clear %.2f + blit back: %s\n", label, v, ok ? "the clear value" : "NOT the clear value / error");
    return ok;
}
static const char *kPName[5] = {"?", "KeepCurrent", "NonVolatile", "Volatile", "Empty"};
static int testH(int heap) {
    const NSUInteger S = 4096;   // 4096 x 4096 Depth32Float: 64 MB
    P("\n== TEST %s: purgeable state of a 64 MB private Depth32Float %s ==\n", heap ? "H_heap" : "H_tex", heap ? "alone in a placement heap (rh_place's form)" : "with its own allocation");
    MTLTextureDescriptor *d = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatDepth32Float width:S height:S mipmapped:NO];
    d.storageMode = MTLStorageModePrivate; d.usage = MTLTextureUsageRenderTarget | MTLTextureUsageShaderRead;
    id<MTLHeap> hp = nil; id<MTLTexture> t;
    uint64_t f0 = gFootprint(), a0 = gDev.currentAllocatedSize;
    if (heap) { MTLSizeAndAlign sa = [gDev heapTextureSizeAndAlignWithDescriptor:d]; MTLHeapDescriptor *hd = [MTLHeapDescriptor new]; hd.type = MTLHeapTypePlacement; hd.storageMode = MTLStorageModePrivate; hd.size = sa.size;
        hp = [gDev newHeapWithDescriptor:hd]; t = [hp newTextureWithDescriptor:d offset:0]; }
    else t = [gDev newTextureWithDescriptor:d];
    if (!t) { P("RESULT|%s|NOT_EXECUTABLE|creation failed\n", heap ? "H_heap" : "H_tex"); return 1; }
    uint64_t f1 = gFootprint(), a1 = gDev.currentAllocatedSize;
    int ok = hClearAndCheck(t, 0.25f, "made");
    uint64_t f2 = gFootprint(), a2 = gDev.currentAllocatedSize;
    MTLPurgeableState was = heap ? [hp setPurgeableState:MTLPurgeableStateEmpty] : [t setPurgeableState:MTLPurgeableStateEmpty];
    MTLPurgeableState now = heap ? [hp setPurgeableState:MTLPurgeableStateKeepCurrent] : [t setPurgeableState:MTLPurgeableStateKeepCurrent];
    usleep(100000);
    uint64_t f3 = gFootprint(), a3 = gDev.currentAllocatedSize;
    MTLPurgeableState was2 = heap ? [hp setPurgeableState:MTLPurgeableStateNonVolatile] : [t setPurgeableState:MTLPurgeableStateNonVolatile];
    uint64_t f4 = gFootprint(), a4 = gDev.currentAllocatedSize;
    ok &= hClearAndCheck(t, 0.75f, "after Empty then NonVolatile");
    uint64_t f5 = gFootprint(), a5 = gDev.currentAllocatedSize;
#define MBF(x) ((double)(int64_t)(x) / 1048576.0)
    P("    phys_footprint MB: before %.1f, made %+.1f, written %+.1f, Empty %+.1f (state was %s, now %s), NonVolatile %+.1f (was %s), written again %+.1f\n",
      MBF(f0), MBF(f1 - f0), MBF(f2 - f1), MBF(f3 - f2), kPName[was], kPName[now], MBF(f4 - f3), kPName[was2], MBF(f5 - f4));
    P("    device currentAllocatedSize MB: before %.1f, made %+.1f, written %+.1f, Empty %+.1f, NonVolatile %+.1f, written again %+.1f\n",
      MBF(a0), MBF(a1 - a0), MBF(a2 - a1), MBF(a3 - a2), MBF(a4 - a3), MBF(a5 - a4));
    int64_t freed = (int64_t)f2 - (int64_t)f3;
    P("RESULT|%s|%s|footprint_freed_by_Empty=%.1fMB back_after_write=%.1fMB usable_after=%d alloc_delta_Empty=%.1fMB\n", heap ? "H_heap" : "H_tex", ok ? "MEASURED" : "FAIL",
      MBF(freed), MBF((int64_t)f5 - (int64_t)f3), ok, MBF((int64_t)a3 - (int64_t)a2));
#undef MBF
    return ok ? 0 : 1;
}
// A read of an Empty texture: a blit, and a sample in a fragment shader (both on the legacy queue, with execution status)
static int testHread(void) {
    P("\n== TEST H_read: a GPU read of a private texture whose purgeable state is Empty ==\n");
    id<MTLTexture> t = gTex(MTLPixelFormatR32Float, 256, 256, 1, MTLTextureUsageRenderTarget | MTLTextureUsageShaderRead, MTLStorageModePrivate);
    id<MTLTexture> out = gTex(MTLPixelFormatRGBA8Unorm, W, H, 1, MTLTextureUsageRenderTarget | MTLTextureUsageShaderRead, MTLStorageModePrivate);
    { id<MTLCommandBuffer> cb = newCB(); MTLRenderPassDescriptor *rp = [MTLRenderPassDescriptor renderPassDescriptor];
      rp.colorAttachments[0].texture = t; rp.colorAttachments[0].loadAction = MTLLoadActionClear; rp.colorAttachments[0].clearColor = MTLClearColorMake(0.5, 0, 0, 0); rp.colorAttachments[0].storeAction = MTLStoreActionStore;
      [[cb renderCommandEncoderWithDescriptor:rp] endEncoding]; inspect(cb); }
    [t setPurgeableState:MTLPurgeableStateEmpty];
    id<MTLBuffer> buf = [gDev newBufferWithLength:256 * 4 options:MTLResourceStorageModeShared];
    memset(buf.contents, 0xee, 256 * 4);
    id<MTLCommandBuffer> cb = newCB(); id<MTLBlitCommandEncoder> b = [cb blitCommandEncoder];
    [b copyFromTexture:t sourceSlice:0 sourceLevel:0 sourceOrigin:MTLOriginMake(0, 0, 0) sourceSize:MTLSizeMake(256, 1, 1) toBuffer:buf destinationOffset:0 destinationBytesPerRow:256 * 4 destinationBytesPerImage:256 * 4];
    [b endEncoding];
    CBCheck c1 = inspect(cb);
    const uint32_t *w = buf.contents; P("    blit of the Empty texture: status %s, first word %#x (0x3f000000 = the 0.5 written before, 0xeeeeeeee = untouched)\n", statusName(c1.status), w[0]);
    id<MTLRenderPipelineState> pso = gPSO(MTLPixelFormatRGBA8Unorm, 1, MTLPixelFormatInvalid, MTLPixelFormatInvalid, @"g_fs_tex");
    id<MTLCommandBuffer> cb2 = newCB(); MTLRenderPassDescriptor *rp = [MTLRenderPassDescriptor renderPassDescriptor];
    rp.colorAttachments[0].texture = out; rp.colorAttachments[0].loadAction = MTLLoadActionClear; rp.colorAttachments[0].storeAction = MTLStoreActionStore;
    id<MTLRenderCommandEncoder> e = [cb2 renderCommandEncoderWithDescriptor:rp];
    float tri[3][4] = {{-1, -1, 0, 1}, {3, -1, 0, 1}, {-1, 3, 0, 1}};
    [e setRenderPipelineState:pso]; [e setVertexBytes:tri length:sizeof tri atIndex:0]; [e setFragmentTexture:t atIndex:0];
    [e drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3]; [e endEncoding];
    CBCheck c2 = inspect(cb2);
    NSData *px = readback(out); const uint8_t *q = px.bytes;
    P("    sample of the Empty texture: status %s, first pixel %u,%u,%u,%u (128 = the 0.5 written before)\n", statusName(c2.status), q[0], q[1], q[2], q[3]);
    [t setPurgeableState:MTLPurgeableStateNonVolatile];
    P("RESULT|H_read|MEASURED|blit=%s word0=%#x sample=%s px0=%u logs=%lu/%lu\n", statusName(c1.status), w[0], statusName(c2.status), q[0], (unsigned long)c1.logCount, (unsigned long)c2.logCount);
    return 0;
}
// What 0543 does instead of a purge: the private texture released (its last reference goes; in a placement heap of its own, the heap too). Measured: does the process's
// footprint / the device's allocated size fall, and when
static int testHfree(int heap) {
    const NSUInteger S = 4096;
    P("\n== TEST %s: a 64 MB private Depth32Float %s, written, then released ==\n", heap ? "H_free_heap" : "H_free", heap ? "alone in a placement heap" : "with its own allocation");
    MTLTextureDescriptor *d = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatDepth32Float width:S height:S mipmapped:NO];
    d.storageMode = MTLStorageModePrivate; d.usage = MTLTextureUsageRenderTarget | MTLTextureUsageShaderRead;
    uint64_t f0 = gFootprint(), a0 = gDev.currentAllocatedSize, f1, a1, f2, a2, f3, a3;
    @autoreleasepool {
        id<MTLHeap> hp = nil; id<MTLTexture> t;
        if (heap) { MTLSizeAndAlign sa = [gDev heapTextureSizeAndAlignWithDescriptor:d]; MTLHeapDescriptor *hd = [MTLHeapDescriptor new]; hd.type = MTLHeapTypePlacement; hd.storageMode = MTLStorageModePrivate; hd.size = sa.size;
            hp = [gDev newHeapWithDescriptor:hd]; t = [hp newTextureWithDescriptor:d offset:0]; }
        else t = [gDev newTextureWithDescriptor:d];
        if (!t || !hClearAndCheck(t, 0.5f, "made")) { P("RESULT|%s|NOT_EXECUTABLE|creation failed\n", heap ? "H_free_heap" : "H_free"); return 1; }
        f1 = gFootprint(); a1 = gDev.currentAllocatedSize;
        t = nil; hp = nil;
    }
    f2 = gFootprint(); a2 = gDev.currentAllocatedSize;
    usleep(500000);
    f3 = gFootprint(); a3 = gDev.currentAllocatedSize;
#define MBF(x) ((double)(int64_t)(x) / 1048576.0)
    P("    phys_footprint MB: before %.1f, made and written %+.1f, released %+.1f, 0.5 s later %+.1f\n", MBF(f0), MBF(f1 - f0), MBF(f2 - f1), MBF(f3 - f2));
    P("    device currentAllocatedSize MB: before %.1f, made and written %+.1f, released %+.1f, 0.5 s later %+.1f\n", MBF(a0), MBF(a1 - a0), MBF(a2 - a1), MBF(a3 - a2));
    P("RESULT|%s|MEASURED|footprint_freed=%.1fMB alloc_freed=%.1fMB (0.5 s after: %.1fMB / %.1fMB)\n", heap ? "H_free_heap" : "H_free", MBF((int64_t)f1 - (int64_t)f2), MBF((int64_t)a1 - (int64_t)a2),
      MBF((int64_t)f1 - (int64_t)f3), MBF((int64_t)a1 - (int64_t)a3));
#undef MBF
    return 0;
}
// The memoryless twin itself: what making one, and drawing with it, costs the device's allocation and the process's footprint on this machine
static int testHmemless(void) {
    const NSUInteger S = 4096;
    P("\n== TEST H_memless: a 4096x4096 Depth32Float memoryless twin (64 MB if it were private): made, attached Clear / DontCare, released ==\n");
    MTLTextureDescriptor *d = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatDepth32Float width:S height:S mipmapped:NO];
    d.storageMode = MTLStorageModeMemoryless; d.usage = MTLTextureUsageRenderTarget;
    uint64_t f0 = gFootprint(), a0 = gDev.currentAllocatedSize, f1, a1, f2, a2, f3, a3; NSUInteger as = 0;
    @autoreleasepool {
        id<MTLTexture> t = [gDev newTextureWithDescriptor:d];
        if (!t) { P("RESULT|H_memless|NOT_EXECUTABLE|creation failed\n"); return 1; }
        as = t.allocatedSize;
        f1 = gFootprint(); a1 = gDev.currentAllocatedSize;
        id<MTLCommandBuffer> cb = newCB(); MTLRenderPassDescriptor *rp = [MTLRenderPassDescriptor renderPassDescriptor];
        rp.depthAttachment.texture = t; rp.depthAttachment.loadAction = MTLLoadActionClear; rp.depthAttachment.clearDepth = 1.0; rp.depthAttachment.storeAction = MTLStoreActionDontCare;
        [[cb renderCommandEncoderWithDescriptor:rp] endEncoding]; inspect(cb);
        f2 = gFootprint(); a2 = gDev.currentAllocatedSize;
        t = nil;
    }
    usleep(500000); f3 = gFootprint(); a3 = gDev.currentAllocatedSize;
#define MBF(x) ((double)(int64_t)(x) / 1048576.0)
    P("    allocatedSize %lu; phys_footprint MB: before %.1f, made %+.1f, drawn %+.1f, released %+.1f; device currentAllocatedSize MB: before %.1f, made %+.1f, drawn %+.1f, released %+.1f\n",
      (unsigned long)as, MBF(f0), MBF(f1 - f0), MBF(f2 - f1), MBF(f3 - f2), MBF(a0), MBF(a1 - a0), MBF(a2 - a1), MBF(a3 - a2));
    P("RESULT|H_memless|MEASURED|allocatedSize=%lu footprint_made_drawn=%.1fMB alloc_made=%.1fMB\n", (unsigned long)as, MBF((int64_t)f2 - (int64_t)f0), MBF((int64_t)a1 - (int64_t)a0));
#undef MBF
    return 0;
}
